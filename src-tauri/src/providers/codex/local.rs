//! Read-only, incremental index of local Codex rollouts. Never retain message bodies.
use crate::models::TokenUsage;
use crate::providers::antigravity::{PoolLiveState, WORK_DONE_SECS};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

pub(crate) const REVIEW_MODEL: &str = "codex-auto-review";

pub(crate) fn is_review(model: &str) -> bool {
    model.trim().strip_prefix("openai/").unwrap_or(model.trim()) == REVIEW_MODEL
}

const RUNNING_TIMEOUT: u64 = 300;

#[derive(Default, Clone, Serialize)]
struct Meta {
    title: String,
    workspace_name: String,
    parent: String,
    agent: String,
    model: String,
    last_ts: f64,
    running: bool,
    done_until: Option<f64>,
    interrupted: bool,
    review: bool,
}

#[derive(Default, Clone, Serialize)]
struct Request {
    session_id: String,
    model: String,
    ts: f64,
    prompt_tokens: u64,
    cache_hit_tokens: u64,
    completion_tokens: u64,
    api_equiv_usd: Option<f64>,
    // A subset of completion_tokens. None means the log did not report a valid count.
    reasoning_tokens: Option<u64>,
    effort: Option<String>,
    speed: Option<&'static str>,
    turn: String,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    root_turn: String,
}

#[derive(Default)]
struct TurnSettings {
    root_turn: String,
    model: String,
    effort: Option<String>,
    speed: Option<&'static str>,
}

fn effort(v: &Value) -> Option<String> {
    let level = v["effort"].as_str()
        .or_else(|| v["reasoning_effort"].as_str())
        .or_else(|| v.pointer("/reasoning/effort")?.as_str())
        .or_else(|| v.pointer("/collaboration_mode/settings/reasoning_effort")?.as_str())?;
    match level {
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" => Some(level.into()),
        _ => None,
    }
}

// Only use a tier recorded on this request or turn. Current preferences and
// elapsed time cannot tell us which speed a historical request used.
fn speed(tier: &str) -> Option<&'static str> {
    match tier {
        "fast" | "priority" => Some("fast"),
        "default" | "standard" => Some("standard"),
        "ultrafast" => Some("ultrafast"),
        _ => None,
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Summary {
    requests: Vec<Request>,
    session_meta_map: HashMap<String, Meta>,
    skipped: usize,
}

impl Summary {
    // Review rollouts have their own thread and turn. Match both parent
    // identifiers, never infer ownership from timestamps or workspace paths.
    fn link_reviews(&mut self, contexts: &HashSet<(String, String)>) {
        // Old token_count records may only carry root_turn_id in their
        // turn_context. A collision must never be resolved by scan order.
        let mut roots: HashMap<&str, Option<&str>> = HashMap::new();
        for (thread, turn) in contexts {
            roots.entry(turn).and_modify(|v| *v=None).or_insert(Some(thread));
        }
        for req in &mut self.requests {
            if req.root_turn.is_empty() { continue; }
            if req.owner.is_empty() && self.session_meta_map.get(&req.session_id).is_some_and(|m|m.review) {
                if let Some(Some(parent)) = roots.get(req.root_turn.as_str()) {
                    req.owner = (*parent).to_owned();
                }
            }
            if !is_review(&req.model) { continue; }
            if req.owner.is_empty() || req.root_turn.is_empty() ||
                !contexts.contains(&(req.owner.clone(), req.root_turn.clone())) { continue; }
            req.session_id.clone_from(&req.owner);
            req.turn.clone_from(&req.root_turn);
        }
    }

    fn forecast_rows(&self) -> Vec<crate::quota_log::forecast::engine::Call> {
        // A reviewer can only borrow its own turn's model and service tier.
        // Conflicting parents stay unpriced. Never use the latest session model.
        let mut parents = HashMap::new();
        for r in &self.requests {
            if is_review(&r.model) || r.model.is_empty() || r.turn.is_empty() { continue; }
            let choice = Some((r.model.as_str(), r.speed));
            parents.entry((r.session_id.as_str(), r.turn.as_str()))
                .and_modify(|v| if *v != choice { *v = None })
                .or_insert(choice);
        }
        self.requests.iter().map(|r| {
            let mut c = r.forecast_call();
            if is_review(&r.model) && !r.owner.is_empty() && r.owner == r.session_id
                && !r.root_turn.is_empty() && r.root_turn == r.turn {
                if let Some(Some((model, tier))) = parents.get(&(r.session_id.as_str(), r.turn.as_str())) {
                    c.review_parent = Some(((*model).to_owned(), tier.map(str::to_owned)));
                }
            }
            c
        }).collect()
    }

    pub(crate) fn price_requests(&mut self, prices:&crate::pricing::PricingCache) {
        for r in &mut self.requests {
            let cached = r.prompt_tokens.min(r.cache_hit_tokens);
            r.api_equiv_usd = super::valuation::usd(prices.at(r.ts),&r.model,r.speed,
                r.prompt_tokens-cached,cached,r.completion_tokens);
        }
    }
}

impl Request {
    fn forecast_call(&self) -> crate::quota_log::forecast::engine::Call {
        let cache = self.prompt_tokens.min(self.cache_hit_tokens);
        let mut call = crate::quota_log::forecast::engine::Call::new(
            self.ts, self.model.clone(), self.prompt_tokens - cache, cache, self.completion_tokens, None);
        call.effort = self.effort.clone();
        call.speed = self.speed.map(str::to_owned);
        call
    }
}

// Only quota fields from token_count. A repeated token counter may still
// carry a new quota snapshot (and vice versa).
#[derive(Clone)]
pub(crate) struct LimitReading {
    pub ts: f64,
    pub plan: String,
    pub windows: [Option<(f64, f64)>; 2], // used percent, reset timestamp
}
impl LimitReading {
    fn parse(ts: f64, v: &Value) -> Option<Self> {
        if v["limit_id"].as_str()? != "codex" { return None; }
        let plan = field(v,"plan_type");
        if plan.is_empty() { return None; }
        let mut windows = [None; 2];
        for key in ["primary","secondary"] {
            let w = &v[key];
            if w.is_null() { continue; }
            let i = match w["window_minutes"].as_u64()? {
                300 => 0, 10080 => 1, _ => return None
            };
            let pct = w["used_percent"].as_f64()?;
            let reset = w["resets_at"].as_f64()?;
            if windows[i].is_some() || !(0.0..=100.0).contains(&pct) || reset <= ts { return None; }
            windows[i] = Some((pct,reset));
        }
        windows.iter().any(Option::is_some).then_some(Self { ts, plan, windows })
    }
}

#[derive(Default)]
struct Rollout {
    limits: Vec<LimitReading>,
    offset: u64,
    modified: Option<SystemTime>,
    id: String,
    meta: Meta,
    turn: String,
    turns: HashMap<String, TurnSettings>,
    completed_at: Option<f64>,
    seen: HashSet<String>,
    detailed: bool,
    previous: Option<u64>,
    requests: Vec<Request>,
}

fn field(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().chars().take(128).collect()
}

impl Rollout {
    // The widget and the insights session map must use the same terminal event.
    fn activity(&self, now: f64) -> (bool, Option<f64>) {
        if self.meta.interrupted || self.meta.review || is_review(&self.meta.model) {
            return (false, None);
        }
        if self.meta.running {
            return ((0.0..RUNNING_TIMEOUT as f64).contains(&(now - self.meta.last_ts)), None);
        }
        let expiry = self.completed_at
            .filter(|t| (0.0..=WORK_DONE_SECS).contains(&(now - t)))
            .map(|t| t + WORK_DONE_SECS);
        (false, expiry)
    }

    fn ingest(&mut self, row: &Value) {
        let p = &row["payload"];
        let ts = row["timestamp"].as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis() as f64 / 1000.0).unwrap_or_default();
        let kind = row["type"].as_str().unwrap_or_default();
        if kind == "session_meta" {
            let id = field(p, "id");
            if id.is_empty() { return; }
            if !self.id.is_empty() && self.id != id {
                *self = Self::default();
            }
            self.id = id;
            self.meta.workspace_name = p["cwd"].as_str().unwrap_or_default()
                .rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or_default()
                .chars().take(80).collect();
            for source in [&p["source"], &p["thread_source"]] {
                if source.pointer("/subagent/other").and_then(Value::as_str) == Some("guardian") {
                    self.meta.review = true;
                }
                if let Some(spawn) = source.pointer("/subagent/thread_spawn") {
                    self.meta.parent = field(spawn, "parent_thread_id");
                    self.meta.agent = field(spawn, "agent_nickname");
                    if self.meta.agent.is_empty() { self.meta.agent = field(spawn, "agent_role"); }
                }
            }
            return;
        }
        if self.id.is_empty() || ts <= 0.0 { return; }
        match (kind, p["type"].as_str().unwrap_or_default()) {
            ("turn_context", _) => {
                self.meta.model = field(p, "model");
                if let Some(id) = p["turn_id"].as_str() { self.turn = id.to_owned(); }
                self.turns.insert(self.turn.clone(), TurnSettings {
                    root_turn: field(p,"root_turn_id"),
                    model: self.meta.model.clone(),
                    effort: effort(p),
                    speed: p["service_tier"].as_str().and_then(speed),
                });
            }
            ("event_msg", "task_started" | "turn_started") => {
                self.turn = field(p, "turn_id");
                if self.turn.is_empty() { self.turns.remove(""); }
                self.completed_at = None;
                self.detailed = false;
                self.meta.running = true;
                self.meta.interrupted = false;
            }
            ("event_msg", "turn_aborted" | "task_complete" | "turn_complete") => {
                if !self.turn.is_empty() && p["turn_id"].as_str()
                    .is_some_and(|id| !id.is_empty() && id != self.turn) {
                    return;
                }
                self.meta.running = false;
                self.meta.interrupted = p["type"] == "turn_aborted";
                self.completed_at = (!self.meta.interrupted).then_some(ts);
            }
            ("event_msg", "item_completed") if self.meta.running => {}
            ("token_usage_record", _) => {
                if p["thread_id"].as_str().is_some_and(|id| id != self.id) { return; }
                let key = field(p, "response_id");
                if !key.is_empty() && !self.seen.insert(key) {
                    self.detailed = true;
                    return;
                }
                if self.turn.is_empty() { self.turn = field(p, "turn_id"); }
                self.detailed = self.push(p, &p["usage"], ts);
            }
            ("event_msg", "token_count") => {
                if let Some(reading) = LimitReading::parse(ts, &p["rate_limits"]) {
                    self.limits.push(reading);
                }
                // New clients emit both formats per request. Never sum the cumulative counter.
                let info = &p["info"];
                if !info.is_object() { return; }
                let total = info["total_token_usage"]["total_tokens"].as_u64();
                let repeated = total.is_some() && total == self.previous;
                if total.is_some() { self.previous = total; }
                if !std::mem::take(&mut self.detailed) && !repeated {
                    self.push(p, &info["last_token_usage"], ts);
                }
            }
            _ => return,
        }
        self.meta.last_ts = self.meta.last_ts.max(ts);
    }

    fn push(&mut self, record: &Value, usage: &Value, ts: f64) -> bool {
        let prompt = usage["input_tokens"].as_u64().unwrap_or_default();
        let output = usage["output_tokens"].as_u64().unwrap_or_default();
        let tokens = TokenUsage::from_prompt(
            prompt, usage["cached_input_tokens"].as_u64().unwrap_or_default(), output,
        );
        if tokens.total() == 0 { return false; }
        let turn = record["turn_id"].as_str().or_else(|| record["info"]["turn_id"].as_str())
            .filter(|id| !id.is_empty())
            .unwrap_or(&self.turn).to_owned();
        let context = self.turns.get(&turn);
        let mut model = field(record, "model");
        if model.is_empty() {
            model = context.map(|c| c.model.clone()).unwrap_or_default();
            if model.is_empty() && turn == self.turn { model.clone_from(&self.meta.model); }
        }
        if !model.is_empty() && (turn == self.turn || self.turn.is_empty()) {
            self.meta.model.clone_from(&model);
        }
        let tier = record["service_tier"].as_str()
            .or_else(|| record["info"]["service_tier"].as_str())
            .or_else(|| usage["service_tier"].as_str());
        let reasoning_tokens = usage["reasoning_output_tokens"].as_u64()
            .or_else(|| usage["output_tokens_details"]["reasoning_tokens"].as_u64())
            .filter(|n| *n <= output);
        let (owner,root_turn) = if is_review(&model) {
            let root = field(record, "root_turn_id");
            let root = if root.is_empty() {
                context.map(|c|c.root_turn.clone()).unwrap_or_default()
            } else { root };
            (field(record, "session_id"),root)
        } else { (String::new(), String::new()) };
        self.requests.push(Request {
            owner, root_turn,
            session_id: self.id.clone(),
            model,
            ts,
            prompt_tokens: tokens.prompt(),
            cache_hit_tokens: tokens.cached,
            completion_tokens: tokens.output,
            api_equiv_usd: None,
            reasoning_tokens,
            effort: effort(record).or_else(|| effort(&record["info"]))
                .or_else(|| context.and_then(|c| c.effort.clone())),
            speed: match tier {
                Some(value) => speed(value),
                None => context.and_then(|c| c.speed),
            },
            turn,
        });
        true
    }

    fn update(&mut self, path: &Path) -> io::Result<()> {
        self.update_from_metadata(path, &fs::metadata(path)?)
    }

    fn update_from_metadata(&mut self, path: &Path, stat: &fs::Metadata) -> io::Result<()> {
        let modified = stat.modified().ok();
        if stat.len() == self.offset && modified == self.modified { return Ok(()); }
        if stat.len() <= self.offset { *self = Self::default(); }
        let mut reader = BufReader::new(File::open(path)?);
        reader.seek(SeekFrom::Start(self.offset))?;
        let mut buf = Vec::new();
        let mut offset = self.offset;
        loop {
            buf.clear();
            let n = reader.read_until(b'\n', &mut buf)?;
            // A writer may still be halfway through its final record.
            if n == 0 || buf.last() != Some(&b'\n') { break; }
            offset += n as u64;
            let prefix = &buf[..buf.len().min(160)];
            if [b"response_item".as_slice(), b"compacted", b"world_state"].iter()
                .any(|kind| prefix.windows(kind.len()).any(|s| s == *kind)) { continue; }
            if let Ok(row) = serde_json::from_slice(&buf) { self.ingest(&row); }
            self.offset = offset;
        }
        self.offset = offset;
        self.modified = modified;
        Ok(())
    }
}

// 与反重力共用 running / just_done 的展示。中断、超时和没有结束事件的会话不点完成灯。
fn work_state<'a>(logs: impl Iterator<Item = &'a Rollout>, now: f64) -> Option<PoolLiveState> {
    let mut state = PoolLiveState { pool: "codex".into(), ..Default::default() };
    let mut latest_run: f64 = 0.0;
    let mut latest_done: f64 = 0.0;
    let mut seen = HashSet::new();
    for log in logs {
        if log.id.is_empty() || !seen.insert(&log.id) {
            continue;
        }
        let (running, done_until) = log.activity(now);
        if running {
            state.running_count += 1;
            if log.meta.last_ts > latest_run {
                latest_run = log.meta.last_ts;
                state.active_model.clone_from(&log.meta.model);
            }
            for req in log.requests.iter().rev().take_while(|r| r.ts > now - 60.0) {
                if req.ts <= now && req.turn == log.turn {
                    state.burn_rate_tpm += req.prompt_tokens as f64 + req.completion_tokens as f64;
                }
            }
        } else if let Some(until) = done_until {
            state.just_done_count += 1;
            latest_done = latest_done.max(until - WORK_DONE_SECS);
        }
    }
    if state.running_count > 0 {
        state.top_state = "running".into();
        state.top_action = "处理中".into();
        state.top_state_secs = (now - latest_run) as u64;
    } else if state.just_done_count > 0 {
        state.top_state = "just_done".into();
        state.top_action = "已完成".into();
        state.top_state_secs = (now - latest_done) as u64;
    } else {
        return None;
    }
    Some(state)
}

#[derive(Default)]
pub(crate) struct Index {
    logs: HashMap<PathBuf, Rollout>,
    cold_sizes: HashMap<PathBuf, u64>,
    forecast: Vec<crate::quota_log::forecast::engine::Call>,
    pub(crate) limits: Vec<LimitReading>,
    scanned_at: Option<std::time::Instant>,
    pub(crate) live: Option<PoolLiveState>,
}

fn collect(dir: &Path, depth: usize, paths: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() && depth > 0 {
            collect(&path, depth - 1, paths);
        } else if kind.is_file() && path.extension().is_some_and(|s| s == "jsonl")
            && entry.file_name().to_string_lossy().starts_with("rollout-") {
            paths.push(path);
        }
    }
}

impl Index {
    fn home() -> Result<PathBuf, String> {
        std::env::var_os("CODEX_HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
                .map(|p| PathBuf::from(p).join(".codex")))
            .ok_or("未找到 Codex 工作目录".to_owned())
    }

    pub(crate) fn load(&mut self) -> Result<Summary, String> {
        Ok(self.scan(&Self::home()?))
    }

    // Forecast and model log share the same deduplicated, linked scan.
    // and skip cloning titles, session metadata and pre-epoch requests.
    pub(crate) fn forecast_calls(&mut self, since: f64) -> Result<Vec<crate::quota_log::forecast::engine::Call>,String> {
        if self.scanned_at.is_none_or(|at| at.elapsed().as_secs() >= 2) {
            self.load()?;
        }
        let first = self.forecast.partition_point(|c| c.ts < since);
        Ok(self.forecast[first..].to_vec())
    }

    // 工作灯只跟踪近期写入的本机会话，复用洞察索引，不加载归档、标题或复制全量用量。
    pub(crate) fn poll_live(&mut self) {
        let Ok(home) = Self::home() else { self.live = None; return };
        self.poll_live_at(&home, crate::providers::google_web::now_unix_secs());
    }

    fn poll_live_at(&mut self, home: &Path, now: f64) {
        let mut paths = Vec::new();
        collect(&home.join("sessions"), 4, &mut paths);
        // 和反重力一样，先检查长度与修改时间，再按已读偏移增量读取。
        // Windows 上持续打开的文件可能几小时不更新 mtime，只有事件时间能判断任务超时。
        let cold_before = SystemTime::now().checked_sub(Duration::from_secs(86_400));
        paths.retain(|path| {
            let Ok(stat) = fs::metadata(path) else { return false };
            if !self.logs.contains_key(path)
                && stat.modified().ok().zip(cold_before).is_some_and(|(t, cutoff)| t < cutoff)
            {
                // 历史目录首次只记长度。旧会话恢复写入时，即使 mtime 未变也立即转热。
                let size = self.cold_sizes.entry(path.clone()).or_insert(stat.len());
                if *size == stat.len() { return false; }
            }
            self.cold_sizes.remove(path);
            self.logs.entry(path.clone()).or_default().update_from_metadata(path, &stat).is_ok()
        });
        self.live = work_state(paths.iter().filter_map(|p| self.logs.get(p)), now);
    }

    fn scan(&mut self, home: &Path) -> Summary {
        let mut paths = Vec::new();
        self.limits.clear();
        let live_dir = home.join("sessions");
        for folder in ["sessions", "archived_sessions"] {
            collect(&home.join(folder), 4, &mut paths);
        }
        let mut out = Summary::default();
        let mut next = HashMap::new();
        let mut contexts = HashSet::new();
        let now = crate::providers::google_web::now_unix_secs();
        for path in paths {
            let mut log = self.logs.remove(&path).unwrap_or_default();
            if log.update(&path).is_err() {
                out.skipped += 1;
                continue;
            }
            if !log.id.is_empty() && !out.session_meta_map.contains_key(&log.id) {
                let mut meta = log.meta.clone();
                (meta.running, meta.done_until) = if path.starts_with(&live_dir) {
                    log.activity(now)
                } else {
                    (false, None)
                };
                meta.review |= is_review(&meta.model);
                if !meta.review {
                    for (turn,cfg) in &log.turns {
                        if !is_review(&cfg.model) { contexts.insert((log.id.clone(), turn.clone())); }
                    }
                    for r in &log.requests {
                        if !is_review(&r.model) { contexts.insert((log.id.clone(),r.turn.clone())); }
                    }
                }
                out.session_meta_map.insert(log.id.clone(), meta);
                out.requests.extend_from_slice(&log.requests);
                self.limits.extend_from_slice(&log.limits);
            }
            next.insert(path, log);
        }
        self.logs = next;
        self.scanned_at = Some(std::time::Instant::now());
        if let Ok(index) = File::open(home.join("session_index.jsonl")) {
            for line in BufReader::new(index).lines().map_while(Result::ok) {
                let Ok(row) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(meta) = out.session_meta_map.get_mut(&field(&row, "id")) {
                    meta.title = field(&row, "thread_name");
                }
            }
        }
        out.link_reviews(&contexts);
        out.requests.sort_by(|a,b| a.ts.total_cmp(&b.ts));
        self.limits.sort_by(|a,b| a.ts.total_cmp(&b.ts));
        self.forecast = out.forecast_rows();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn row(kind: &str, payload: Value) -> String {
        format!("{}\n", json!({"timestamp":"2026-01-02T00:00:00Z","type":kind,"payload":payload}))
    }

    #[test]
    fn quota_events_preserve_precision_and_do_not_duplicate_usage() {
        let mut log=Rollout {id:"a".into(), ..Default::default()};
        for (id, pct) in [("codex",3.125),("other",5.),("codex",4.)] {
            log.ingest(&json!({"timestamp":"2026-01-02T00:00:00Z","type":"event_msg",
                "payload":{"type":"token_count","rate_limits":{"limit_id":id,"plan_type":"pro",
                    "primary":{"window_minutes":10080,"used_percent":pct,"resets_at":1767600000}}}}));
        }
        assert_eq!(log.limits.len(),2);
        assert_eq!(log.limits[0].windows[1].unwrap().0,3.125);
        assert!(log.limits[0].windows[0].is_none());
        assert!(log.requests.is_empty());
    }

    #[test]
    fn codex_lamp_tracks_explicit_completion_and_prioritizes_running_work() {
        let mut first = Rollout { id: "a".into(), ..Default::default() };
        let mut second = Rollout { id: "b".into(), ..Default::default() };
        let event = |name: &str| json!({"timestamp":"2026-01-02T00:00:00Z",
            "type":"event_msg","payload":{"type":name,"turn_id":"t"}});
        first.ingest(&event("task_started"));
        let t = first.meta.last_ts;
        assert_eq!(work_state([&first].into_iter(), t).unwrap().top_state, "running");
        assert!(work_state([&first].into_iter(), t + RUNNING_TIMEOUT as f64).is_none());
        first.ingest(&event("task_complete"));
        assert_eq!(work_state([&first].into_iter(), t + 60.0).unwrap().top_state, "just_done");
        assert!(work_state([&first].into_iter(), t + 60.1).is_none());
        second.ingest(&event("turn_started"));
        let state = work_state([&first, &second].into_iter(), t + 1.0).unwrap();
        assert_eq!(state.top_state, "running");
        assert_eq!((state.running_count, state.just_done_count), (1, 1));
        second.ingest(&event("turn_aborted"));
        assert!(work_state([&second].into_iter(), t + 1.0).is_none());
        first.ingest(&event("task_started"));
        assert_eq!(work_state([&first].into_iter(), t + 2.0).unwrap().just_done_count, 0);
    }

    #[test]
    fn effort_and_speed_follow_the_request_and_do_not_inflate_usage() {
        let mut log = Rollout { id: "local".into(), ..Default::default() };
        let mut ingest = |kind: &str, payload| {
            log.ingest(&serde_json::from_str(&row(kind, payload)).unwrap());
        };
        ingest("turn_context", json!({"turn_id":"a","model":"model-a","effort":"xhigh","service_tier":"fast"}));
        ingest("turn_context", json!({"turn_id":"b","model":"model-b","effort":"low"}));
        let usage = json!({"input_tokens":100,"cached_input_tokens":60,"output_tokens":20,"reasoning_output_tokens":13});
        // An older turn may deliver its record after a newer context was set.
        ingest("token_usage_record", json!({"turn_id":"a","usage":usage}));
        ingest("token_usage_record", json!({"turn_id":"b","usage":usage}));
        ingest("token_usage_record", json!({"turn_id":"a","service_tier":"default","effort":"medium","usage":usage}));
        ingest("token_usage_record", json!({"turn_id":"c","service_tier":"priority",
            "usage":{"output_tokens":8,"reasoning_output_tokens":12}}));
        ingest("token_usage_record", json!({"turn_id":"a","service_tier":"auto","usage":{"output_tokens":10}}));
        ingest("event_msg", json!({"type":"task_started","turn_id":"d"}));
        ingest("event_msg", json!({"type":"token_count","info":{"last_token_usage":{
            "output_tokens":7,"output_tokens_details":{"reasoning_tokens":0}}}}));
        let calls = &log.requests;
        assert_eq!(calls.len(), 6);
        assert_eq!(calls[0].model, "model-a");
        assert_eq!(calls[0].reasoning_tokens, Some(13));
        assert_eq!(calls[0].prompt_tokens + calls[0].completion_tokens, 120);
        assert_eq!((calls[0].effort.as_deref(), calls[0].speed), (Some("xhigh"), Some("fast")));
        assert_eq!((calls[1].effort.as_deref(), calls[1].speed), (Some("low"), None));
        assert_eq!((calls[2].effort.as_deref(), calls[2].speed), (Some("medium"), Some("standard")));
        assert_eq!((calls[3].effort.as_deref(), calls[3].speed), (None, Some("fast")));
        assert_eq!(calls[3].reasoning_tokens, None);
        assert_eq!((calls[4].speed, calls[4].reasoning_tokens), (None, None));
        assert_eq!(calls[5].reasoning_tokens, Some(0));
        assert!(calls[5].effort.is_none() && calls[5].speed.is_none());
    }

    #[test]
    fn lamp_follows_an_open_rollout_when_windows_keeps_its_old_mtime() {
        let home = std::env::temp_dir().join(format!("lq-live-mtime-{}", std::process::id()));
        let dir = home.join("sessions/2026/01/02");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-live.jsonl");
        let now = SystemTime::now();
        let stamp = chrono::DateTime::<chrono::Utc>::from(now).to_rfc3339();
        let mut writer = File::create(&path).unwrap();
        writeln!(writer, "{}", json!({"timestamp":stamp,"type":"session_meta","payload":{"id":"live"}})).unwrap();
        let event = |name: &str, age: Duration| {
            let mut f = &writer;
            writeln!(f, "{}", json!({"timestamp":stamp,"type":"event_msg","payload":{"type":name,"turn_id":"t"}})).unwrap();
            f.set_modified(now - age).unwrap();
        };
        event("task_started", Duration::from_secs(4 * 3600));
        let mut index = Index::default();
        let ts = now.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs_f64();
        index.poll_live_at(&home, ts);
        let status = |idx: &Index| idx.live.as_ref().map(|s| s.top_state.clone()).unwrap_or_default();
        assert_eq!(status(&index), "running");
        let start = index.logs[&path].offset;
        index.poll_live_at(&home, ts + 1.0);
        assert_eq!(index.logs[&path].offset, start);
        event("task_complete", Duration::from_secs(4 * 3600));
        index.poll_live_at(&home, ts + 2.0);
        assert_eq!(status(&index), "just_done");
        let info = index.scan(&home).session_meta_map.remove("live").unwrap();
        assert!(!info.running && (info.done_until.unwrap() - ts - WORK_DONE_SECS).abs() < 0.01);
        assert!(index.logs[&path].offset > start);
        index.poll_live_at(&home, ts + 61.0);
        assert!(index.live.is_none());
        writer.set_modified(now - Duration::from_secs(48 * 3600)).unwrap();
        let mut index = Index::default();
        index.poll_live_at(&home, ts + 61.0);
        assert!(index.logs.is_empty());
        event("task_started", Duration::from_secs(48 * 3600));
        index.poll_live_at(&home, ts + 62.0);
        assert_eq!(status(&index), "running");
        event("turn_aborted", Duration::from_secs(48 * 3600));
        index.poll_live_at(&home, ts + 63.0);
        assert!(index.live.is_none());
        drop(writer);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    #[ignore = "manual read-only smoke test for a live local Codex turn"]
    fn local_lamp_smoke() {
        let mut index = Index::default();
        index.poll_live();
        let live = index.live.as_ref().expect("no live Codex turn");
        println!("Codex live state={} running={}", live.top_state, live.running_count);
        assert_eq!(live.top_state, "running");
    }

    #[test]
    fn review_links_only_matching_parent_and_never_drives_work_light() {
        let mut log = Rollout::default();
        let mut ingest = |kind:&str,p:Value| log.ingest(&json!({"timestamp":"2026-01-01T00:00:00Z","type":kind,"payload":p}));
        ingest("session_meta", json!({"id":"guardian","source":{"subagent":{"other":"guardian"}}}));
        ingest("event_msg",json!({"type":"turn_started","turn_id":"review"}));
        ingest("token_usage_record",json!({"response_id":"one","thread_id":"guardian","turn_id":"review",
            "model":REVIEW_MODEL,"usage":{"input_tokens":41},"session_id":"main","root_turn_id":"root"}));
        let now = log.meta.last_ts;
        assert!(work_state([&log].into_iter(),now).is_none());
        log.meta.running=false;
        log.completed_at=Some(now);
        assert!(work_state([&log].into_iter(),now).is_none());
        let mut s = Summary {requests:log.requests, ..Default::default()};
        s.link_reviews(&HashSet::from([("different".into(),"root".into())]));
        assert_eq!(s.requests[0].session_id,"guardian");
        s.link_reviews(&HashSet::from([("main".into(),"root".into())]));
        assert_eq!((s.requests[0].session_id.as_str(),s.requests[0].turn.as_str()),("main","root"));
        assert_eq!(s.requests.len(),1);
        assert_eq!(s.requests[0].prompt_tokens,41);
        assert!(s.forecast_rows()[0].review_parent.is_none());
        let mut primary = Request { session_id:"main".into(), turn:"root".into(),
            model:"gpt-6.3-astra".into(), speed:Some("fast"), ..Default::default() };
        s.requests.push(primary.clone());
        assert_eq!(s.forecast_rows()[0].review_parent,Some(("gpt-6.3-astra".into(),Some("fast".into()))));
        primary.speed = Some("standard");
        s.requests.push(primary);
        assert!(s.forecast_rows()[0].review_parent.is_none());
    }

    #[test]
    fn review_fallback_uses_only_unique_root_context() {
        let mut log=Rollout::default();
        let mut send = |kind:&str,p:Value| log.ingest(&json!({"timestamp":"2026-01-01T00:00:00Z","type":kind,"payload":p}));
        send("session_meta",json!({"id":"g","source":{"subagent":{"other":"guardian"}}}));
        send("turn_context",json!({"model":REVIEW_MODEL,"turn_id":"review","root_turn_id":"root"}));
        send("event_msg",json!({"type":"token_count","info":{"last_token_usage":{"input_tokens":7}}}));
        let mut s = Summary {requests:log.requests, ..Default::default()};
        s.session_meta_map.insert(log.id,log.meta);
        let a=("a".to_owned(),"root".to_owned());
        s.link_reviews(&HashSet::from([a.clone(),("b".into(),"root".into())]));
        assert_eq!(s.requests[0].session_id,"g");
        s.link_reviews(&HashSet::from([a]));
        assert_eq!(s.requests[0].session_id,"a");
        assert_eq!(s.requests[0].turn,"root");
    }

    #[test]
    fn incremental_rollouts_deduplicate_and_preserve_parent() {
        let home = std::env::temp_dir().join(format!("lq-rollout-{}-{}", std::process::id(),
            crate::providers::google_web::now_unix_secs()));
        let dir = home.join("sessions/2026/01/02");
        fs::create_dir_all(&dir).unwrap();
        fs::write(home.join("session_index.jsonl"), "{\"id\":\"sub\",\"thread_name\":\"Test\"}\n").unwrap();
        let path = dir.join("rollout-sub.jsonl");
        let usage = json!({"input_tokens":100,"cached_input_tokens":60,"output_tokens":20,
            "reasoning_output_tokens":10,"total_tokens":120});
        let detailed = row("token_usage_record",json!({"response_id":"r1","model":"gpt-test",
            "thread_id":"sub","turn_id":"turn1","usage":usage}));
        let fallback = row("event_msg",json!({"type":"token_count",
            "info":{"last_token_usage":usage,"total_token_usage":{"total_tokens":120}}}));
        let extra = row("event_msg",json!({"type":"token_count",
            "info":{"last_token_usage":usage,"total_token_usage":{"total_tokens":240}}}));
        let meta = row("session_meta",json!({"id":"sub","cwd":"D:/work/proj",
            "source":{"subagent":{"thread_spawn":{"parent_thread_id":"main","agent_nickname":"Ada"}}}}));
        fs::write(&path, format!("{meta}{detailed}{fallback}{fallback}{detailed}{fallback}{}", extra.trim_end())).unwrap();
        let mut index = Index::default();
        let one = index.scan(&home);
        assert_eq!(one.requests.len(), 1);
        let first = &one.requests[0];
        assert_eq!((first.prompt_tokens, first.cache_hit_tokens, first.completion_tokens), (100,60,20));
        assert_eq!(one.session_meta_map["sub"].parent, "main");
        assert_eq!(one.session_meta_map["sub"].title, "Test");
        assert_eq!(one.session_meta_map["sub"].workspace_name, "proj");
        assert_eq!(index.scan(&home).requests.len(), 1);
        let aborted = row("event_msg",json!({"type":"turn_aborted"}));
        write!(fs::OpenOptions::new().append(true).open(&path).unwrap(), "\n{aborted}").unwrap();
        let two = index.scan(&home);
        assert_eq!(two.requests.len(), 2);
        assert!(two.session_meta_map["sub"].interrupted);
        fs::write(&path, format!("{meta}{fallback}")).unwrap();
        assert_eq!(index.scan(&home).requests.len(), 1);
        fs::remove_dir_all(&home).unwrap();
        assert!(index.scan(&home).requests.is_empty());
    }

    #[test]
    #[ignore = "manual read-only smoke test against local Codex logs"]
    fn local_smoke() {
        let mut index = Index::default();
        let summary = index.load().unwrap();
        assert!(!summary.requests.is_empty());
        assert!(summary.requests.iter().all(|r| r.cache_hit_tokens <= r.prompt_tokens));
        let reviews: Vec<_> = summary.requests.iter().filter(|r|is_review(&r.model)).collect();
        let linked = reviews.iter().filter(|r|r.owner==r.session_id && !r.owner.is_empty() && r.root_turn==r.turn).count();
        println!("review_records={} linked={} unlinked={}",reviews.len(),linked,reviews.len()-linked);
        let count = summary.requests.len();
        let again = index.load().unwrap();
        assert!(again.requests.len() >= count);
        println!("sessions={} records={} skipped={} active={}", summary.session_meta_map.len(), count,
            summary.skipped, summary.session_meta_map.values().filter(|s| s.running).count());
    }
}
