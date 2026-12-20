//! WorkBuddy 桌面端本机只读遥测。
//!
//! 读取 `%USERPROFILE%\.workbuddy` 下的：
//! - `projects/*/*.jsonl`：会话事件（模型、请求 ID、事件时间、终态标记）；
//! - `workbuddy.db`（只读）：`sessions`（会话状态）与 `session_usage.credit_json`（按请求记录积分消耗）；
//! - `storage/.../wb-product-config.json`：模型名称与标称积分倍率（`x0.11` 等）。
//!
//! 全部只读、不写回、不读取消息正文；仅汇总请求级积分与模型统计。

use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::analytics::{
    compute_wb_empirical_multipliers, fit_three_rates, RawCalibObs, ThreeRateFit,
    COMPOSITE_CACHE_WEIGHT, COMPOSITE_IN_WEIGHT, COMPOSITE_OUT_WEIGHT,
};
use crate::models::UnifiedTurn;
use crate::pricing::{lookup_model_rates, PricingCache};
use crate::turn_log::{self, WbTurnRecord};
use chrono::{Local, TimeZone};

#[derive(Clone, Debug, Default)]
struct ReqMeta {
    model: String,
    session_id: String,
    workspace_fallback: String,
    first_ts_ms: i64,
    last_ts_ms: i64,
    last_type: String,
    terminal: bool,
    prompt_tokens: u64,
    cache_hit_tokens: u64,
    completion_tokens: u64,
    steps: u32,
}

#[derive(Clone, Debug, Default)]
struct SessionMeta {
    title: String,
    workspace_name: String,
}

#[derive(Clone, Debug, Default)]
struct CreditEntry {
    credits: f64,
    updated_ms: i64,
    session_id: String,
}

#[derive(Clone, Debug, Default)]
struct ModelConfigEntry {
    display_name: String,
    vendor: String,
    nominal_multiplier: Option<f64>,
}

#[derive(Clone, Debug, Default)]
struct SessionRow {
    id: String,
    status: String,
    last_activity_ms: i64,
    updated_ms: i64,
    deleted_at: i64,
    model: String,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbModelStat {
    pub model: String,
    pub display_name: String,
    pub vendor: String,
    pub nominal_multiplier: Option<f64>,
    pub requests: u32,
    pub credits: f64,
    pub avg_credits: f64,
    pub share_pct: f64,
    pub prompt_tokens: u64,
    pub cache_hit_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub steps: u32,
    pub api_equiv_usd: f64,
    pub usd_per_credit: Option<f64>,
    pub in_per_m: Option<f64>,
    pub cache_per_m: Option<f64>,
    pub out_per_m: Option<f64>,
    pub composite_per_m: Option<f64>,
    pub est_multiplier: Option<f64>,
    pub multiplier_dev_pct: Option<f64>,
    pub r_squared: Option<f64>,
    pub fit_confidence: String,
    pub fit_samples: u32,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbRequestStat {
    pub request_id: String,
    pub session_id: String,
    pub title: String,
    pub workspace_name: String,
    pub ts: f64,
    pub model: String,
    pub display_name: String,
    pub nominal_multiplier: Option<f64>,
    pub credits: f64,
    pub prompt_tokens: u64,
    pub cache_hit_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub steps: u32,
    pub api_equiv_usd: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbDailyPoint {
    pub date_ymd: String,
    pub credits: f64,
    pub requests: u32,
    /// 当日按模型拆分的积分消耗（模型 ID → 积分）。
    pub by_model: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbRecentRequest {
    pub ts: f64,
    pub model: String,
    pub display_name: String,
    pub credits: f64,
    pub nominal_multiplier: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbDailyModelRate {
    pub date_ymd: String,
    pub model: String,
    pub display_name: String,
    pub composite_per_m: f64,
    pub r_squared: f64,
    pub sample_count: u32,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbTierPreset {
    pub name: String,
    pub credits: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WorkbuddySummary {
    pub available: bool,
    pub updated_at: f64,
    pub total_credits: f64,
    pub total_requests: u32,
    pub today_credits: f64,
    pub today_requests: u32,
    pub working_sessions: u32,
    pub active_session_ids: Vec<String>,
    pub session_states: HashMap<String, String>,
    pub latest_status: String,
    pub latest_model: String,
    pub latest_model_name: String,
    pub models: Vec<WbModelStat>,
    pub daily: Vec<WbDailyPoint>,
    pub recent: Vec<WbRecentRequest>,
    pub requests: Vec<WbRequestStat>,
    pub total_prompt_tokens: u64,
    pub cache_hit_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub active_secs: u64,
    pub daily_model_rates: Vec<WbDailyModelRate>,
    pub tier_presets: Vec<WbTierPreset>,
    pub empirical_base_credits_per_m: Option<f64>,
}

pub struct WorkbuddyTelemetry {
    root: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    requests: HashMap<String, ReqMeta>,
    file_offsets: HashMap<PathBuf, u64>,
    credits: HashMap<String, CreditEntry>,
    sessions: Vec<SessionRow>,
    session_meta: HashMap<String, SessionMeta>,
    model_cfg: HashMap<String, ModelConfigEntry>,
    persisted_wb_sigs: HashMap<String, String>,
    updated_at: f64,
}

fn wb_record_sig(ts: f64, sid: &str, credits: f64, pi: u64, ch: u64, po: u64, st: u32) -> String {
    format!(
        "{}|{}|{:.4}|{}|{}|{}|{}",
        (ts * 1000.0).round() as i64,
        sid,
        credits,
        pi,
        ch,
        po,
        st
    )
}

fn load_persisted_sigs(data_dir: &Path) -> HashMap<String, String> {
    turn_log::load_wb_latest(data_dir)
        .into_iter()
        .map(|(rid, r)| (rid, wb_record_sig(r.ts, &r.sid, r.cr, r.pi, r.ch, r.po, r.st)))
        .collect()
}

fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

fn unix_now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn parse_credit_multiplier(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let t = s.trim_start_matches(['x', 'X', '*']).trim();
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn ts_secs_to_ymd(ts: f64) -> String {
    if !ts.is_finite() || ts <= 0.0 {
        return String::new();
    }
    Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn clean_session_title(raw: &str) -> String {
    raw.replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_placeholder_project_dir(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.is_empty() || matches!(low.as_str(), "ws" | "tmp" | "temp" | "default" | "unknown")
}

fn normalize_workspace_name(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix("file:///") {
        s = rest;
    } else if let Some(rest) = s.strip_prefix("file://") {
        s = rest;
    }
    let s = s.trim_end_matches(['/', '\\']).trim();
    if s.is_empty() {
        return String::new();
    }
    if s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':' {
        return String::new();
    }
    if s.contains('/') || s.contains('\\') {
        let last = s
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty())
            .last()
            .unwrap_or("")
            .trim();
        if last.len() == 2 && last.as_bytes()[0].is_ascii_alphabetic() && last.as_bytes()[1] == b':' {
            return String::new();
        }
        return last.to_string();
    }
    let bytes = s.as_bytes();
    let has_drive_prefix = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b"--";
    if has_drive_prefix || s.starts_with('-') || s.contains("--") {
        let stripped = if has_drive_prefix {
            &s[3..]
        } else {
            s.trim_start_matches('-')
        };
        let last_double = stripped
            .split("--")
            .filter(|seg| !seg.is_empty())
            .last()
            .unwrap_or("");
        return last_double
            .split('-')
            .filter(|seg| !seg.is_empty())
            .last()
            .unwrap_or("")
            .trim()
            .to_string();
    }
    s.to_string()
}

fn probe_sessions_columns(con: &rusqlite::Connection) -> (Option<String>, Option<String>, Option<String>) {
    let mut cols: Vec<String> = Vec::new();
    if let Ok(mut stmt) = con.prepare("PRAGMA table_info(sessions)") {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) {
            for col in rows.flatten() {
                cols.push(col);
            }
        }
    }
    let find_col = |candidates: &[&str]| -> Option<String> {
        for cand in candidates {
            if let Some(found) = cols.iter().find(|c| c.eq_ignore_ascii_case(cand)) {
                return Some(found.clone());
            }
        }
        None
    };
    let id_col = find_col(&["id", "session_id"]);
    let title_col = find_col(&["title", "name", "session_title", "summary"]);
    let ws_col = find_col(&[
        "workspace_path",
        "project_path",
        "cwd",
        "working_dir",
        "workspace",
        "project_dir",
        "folder_path",
    ]);
    (id_col, title_col, ws_col)
}

impl WorkbuddyTelemetry {
    pub fn new(data_dir: &Path) -> Self {
        let root = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join(".workbuddy"))
            .filter(|p| p.is_dir());
        let persisted_wb_sigs = load_persisted_sigs(data_dir);
        Self {
            root,
            data_dir: Some(data_dir.to_path_buf()),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            model_cfg: HashMap::new(),
            persisted_wb_sigs,
            updated_at: 0.0,
        }
    }

    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        let exists = root.is_dir();
        let data_dir = root.join("_data");
        let persisted_wb_sigs = load_persisted_sigs(&data_dir);
        Self {
            root: if exists { Some(root) } else { None },
            data_dir: Some(data_dir),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            model_cfg: HashMap::new(),
            persisted_wb_sigs,
            updated_at: 0.0,
        }
    }

    /// 增量扫描本机文件与数据库。只读、不写回。
    pub fn scan(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        self.load_product_config(&root);
        self.scan_jsonl_files(&root);
        self.load_db(&root);
        self.persist_wb_records();
        self.updated_at = unix_now_secs();
    }

    /// 把已产生积分消耗的请求追加到月落盘日志（同请求内容变化时才追加，读取时按 requestId 去重）。
    fn persist_wb_records(&mut self) {
        let Some(data_dir) = self.data_dir.clone() else {
            return;
        };
        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            if ts_ms <= 0 {
                continue;
            }
            let ts = ts_ms as f64 / 1000.0;
            let sid = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let pi = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let ch = meta.map(|m| m.cache_hit_tokens).unwrap_or(0);
            let po = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let st = meta.map(|m| m.steps).unwrap_or(0);
            let sig = wb_record_sig(ts, &sid, ce.credits, pi, ch, po, st);
            if self.persisted_wb_sigs.get(rid).map(|old| old == &sig).unwrap_or(false) {
                continue;
            }
            let model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let k = self.model_cfg.get(&model).and_then(|c| c.nominal_multiplier);
            turn_log::append_wb_turn(
                &data_dir,
                &WbTurnRecord {
                    ts,
                    rid: rid.clone(),
                    sid,
                    m: model,
                    cr: ce.credits,
                    pi,
                    ch,
                    po,
                    st,
                    k,
                },
            );
            self.persisted_wb_sigs.insert(rid.clone(), sig);
        }
    }

    fn load_product_config(&mut self, root: &Path) {
        let storage = root.join("storage");
        let Ok(users) = fs::read_dir(&storage) else {
            return;
        };
        let mut best: Option<(u64, PathBuf)> = None;
        for u in users.flatten() {
            let scoped = u.path().join("scoped");
            let Ok(scopes) = fs::read_dir(&scoped) else {
                continue;
            };
            for sc in scopes.flatten() {
                let p = sc.path().join("wb-product-config.json");
                if let Ok(md) = fs::metadata(&p) {
                    let mt = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
                    if best.as_ref().map(|(t, _)| mt > *t).unwrap_or(true) {
                        best = Some((mt, p));
                    }
                }
            }
        }
        let Some((_, path)) = best else {
            return;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<Value>(&text) else {
            return;
        };
        let Some(models) = v
            .get("product-config-snapshot")
            .and_then(|s| s.get("data"))
            .and_then(|d| d.get("models"))
            .and_then(|m| m.as_array())
        else {
            return;
        };
        let mut next = HashMap::with_capacity(models.len());
        for m in models {
            let Some(id) = m.get("id").and_then(|x| x.as_str()) else {
                continue;
            };
            let display_name = m.get("name").and_then(|x| x.as_str()).unwrap_or(id).to_string();
            let vendor = m.get("vendor").and_then(|x| x.as_str()).unwrap_or("").to_string();
            let nominal_multiplier = m
                .get("credits")
                .and_then(|x| x.as_str())
                .and_then(parse_credit_multiplier);
            next.insert(
                id.to_string(),
                ModelConfigEntry {
                    display_name,
                    vendor,
                    nominal_multiplier,
                },
            );
        }
        if !next.is_empty() {
            self.model_cfg = next;
        }
    }

    fn scan_jsonl_files(&mut self, root: &Path) {
        let projects = root.join("projects");
        let Ok(dirs) = fs::read_dir(&projects) else {
            return;
        };
        let mut files: Vec<(PathBuf, Option<String>)> = Vec::new();
        for d in dirs.flatten() {
            let p = d.path();
            if p.is_dir() {
                let dir_name = p
                    .file_name()
                    .and_then(|x| x.to_str())
                    .map(|s| s.to_string());
                if let Ok(entries) = fs::read_dir(&p) {
                    for e in entries.flatten() {
                        let fp = e.path();
                        if fp.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("jsonl")).unwrap_or(false) {
                            files.push((fp, dir_name.clone()));
                        }
                    }
                }
            } else if p.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("jsonl")).unwrap_or(false) {
                files.push((p, None));
            }
        }
        for (fp, project_dir) in files {
            self.scan_one_jsonl(&fp, project_dir.as_deref());
        }
    }

    fn scan_one_jsonl(&mut self, path: &Path, project_dir: Option<&str>) {
        let Ok(md) = fs::metadata(path) else {
            return;
        };
        let len = md.len();
        let mut off = *self.file_offsets.get(path).unwrap_or(&0);
        if len < off {
            off = 0;
        }
        if len == off {
            return;
        }
        let Ok(mut f) = File::open(path) else {
            return;
        };
        if f.seek(SeekFrom::Start(off)).is_err() {
            return;
        }
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            return;
        }
        let mut consumed = 0usize;
        let mut start = 0usize;
        for (i, b) in buf.iter().enumerate() {
            if *b == b'\n' {
                let line = &buf[start..i];
                if !line.is_empty() {
                    if let Ok(v) = serde_json::from_slice::<Value>(line) {
                        self.process_event_value(&v, project_dir);
                    }
                }
                start = i + 1;
                consumed = start;
            }
        }
        if start < buf.len() {
            if let Ok(v) = serde_json::from_slice::<Value>(&buf[start..]) {
                self.process_event_value(&v, project_dir);
                consumed = buf.len();
            }
        }
        self.file_offsets.insert(path.to_path_buf(), off + consumed as u64);
    }

    fn process_event_value(&mut self, v: &Value, project_dir: Option<&str>) {
        let typ = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
        let ts_ms = v.get("timestamp").and_then(|x| x.as_i64()).unwrap_or(0);
        let pd = v.get("providerData");
        let req_id = pd
            .and_then(|p| p.get("conversationRequestId"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        if req_id.is_empty() || ts_ms <= 0 {
            return;
        }
        let model = pd
            .and_then(|p| {
                p.get("model")
                    .or_else(|| p.get("requestModelName"))
                    .or_else(|| p.get("requestModelId"))
            })
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let session_id = v.get("sessionId").and_then(|x| x.as_str()).unwrap_or("");
        let event_ws_raw = v
            .get("cwd")
            .or_else(|| v.get("workspacePath"))
            .or_else(|| v.get("workspace_path"))
            .or_else(|| v.get("projectPath"))
            .or_else(|| v.get("project_path"))
            .or_else(|| {
                pd.and_then(|p| {
                    p.get("cwd")
                        .or_else(|| p.get("workspacePath"))
                        .or_else(|| p.get("workspace_path"))
                        .or_else(|| p.get("projectPath"))
                        .or_else(|| p.get("project_path"))
                })
            })
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let event_ws = normalize_workspace_name(event_ws_raw);
        let fallback_ws = project_dir
            .filter(|d| !is_placeholder_project_dir(d))
            .map(normalize_workspace_name)
            .filter(|w| !is_placeholder_project_dir(w))
            .unwrap_or_default();

        let entry = self.requests.entry(req_id.to_string()).or_default();
        if entry.first_ts_ms == 0 || ts_ms < entry.first_ts_ms {
            entry.first_ts_ms = ts_ms;
        }
        if ts_ms > entry.last_ts_ms {
            entry.last_ts_ms = ts_ms;
        }
        if !model.is_empty() {
            entry.model = model.to_string();
        }
        if !session_id.is_empty() {
            entry.session_id = session_id.to_string();
        }
        if !event_ws.is_empty() {
            entry.workspace_fallback = event_ws.clone();
        } else if entry.workspace_fallback.is_empty() && !fallback_ws.is_empty() {
            entry.workspace_fallback = fallback_ws.clone();
        }
        if !session_id.is_empty() {
            let sm = self.session_meta.entry(session_id.to_string()).or_default();
            if sm.workspace_name.is_empty() {
                if !event_ws.is_empty() {
                    sm.workspace_name = event_ws;
                } else if !entry.workspace_fallback.is_empty() {
                    sm.workspace_name = entry.workspace_fallback.clone();
                } else if !fallback_ws.is_empty() {
                    sm.workspace_name = fallback_ws;
                }
            }
        }
        if !typ.is_empty() {
            entry.last_type = typ.to_string();
        }
        if typ == "acp-terminal-state" {
            entry.terminal = true;
        }
        if let Some(ru) = pd
            .and_then(|p| p.get("rawUsage"))
            .and_then(|x| x.as_object())
        {
            let prompt = ru.get("prompt_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            let hit = ru
                .get("prompt_cache_hit_tokens")
                .and_then(|x| x.as_u64())
                .or_else(|| ru.get("cached_tokens").and_then(|x| x.as_u64()))
                .or_else(|| ru.get("cache_read_input_tokens").and_then(|x| x.as_u64()))
                .unwrap_or(0)
                .min(prompt);
            let comp = ru.get("completion_tokens").and_then(|x| x.as_u64()).unwrap_or(0);
            if prompt > 0 || comp > 0 {
                entry.prompt_tokens = entry.prompt_tokens.saturating_add(prompt);
                entry.cache_hit_tokens = entry.cache_hit_tokens.saturating_add(hit);
                entry.completion_tokens = entry.completion_tokens.saturating_add(comp);
                entry.steps = entry.steps.saturating_add(1);
            }
        }
    }

    fn load_db(&mut self, root: &Path) {
        let db = root.join("workbuddy.db");
        if !db.is_file() {
            return;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(con) = rusqlite::Connection::open_with_flags(&db, flags) else {
            return;
        };
        let _ = con.busy_timeout(std::time::Duration::from_millis(200));

        let (id_col, title_col, ws_col) = probe_sessions_columns(&con);
        let id_expr = id_col
            .as_ref()
            .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
            .unwrap_or_else(|| "''".to_string());
        let sessions_sql = format!(
            "SELECT {id_expr}, COALESCE(CAST(status AS TEXT), ''), COALESCE(last_activity_at, 0), COALESCE(updated_at, 0), COALESCE(deleted_at, 0), COALESCE(model, '') FROM sessions"
        );
        let mut sessions = Vec::new();
        if let Ok(mut stmt) = con.prepare(&sessions_sql) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(SessionRow {
                    id: r.get::<_, String>(0)?,
                    status: r.get::<_, String>(1)?,
                    last_activity_ms: r.get::<_, i64>(2)?,
                    updated_ms: r.get::<_, i64>(3)?,
                    deleted_at: r.get::<_, i64>(4)?,
                    model: r.get::<_, String>(5)?,
                })
            }) {
                for row in rows.flatten() {
                    sessions.push(row);
                }
            }
        }
        if !sessions.is_empty() || self.sessions.is_empty() {
            self.sessions = sessions;
        }

        if let Some(id_c) = id_col {
            if title_col.is_some() || ws_col.is_some() {
                let title_expr = title_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
                    .unwrap_or_else(|| "''".to_string());
                let ws_expr = ws_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
                    .unwrap_or_else(|| "''".to_string());
                let sql = format!(
                    "SELECT COALESCE(CAST({id_c} AS TEXT), ''), {title_expr}, {ws_expr} FROM sessions"
                );
                if let Ok(mut stmt) = con.prepare(&sql) {
                    if let Ok(rows) = stmt.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    }) {
                        for (sid, raw_title, raw_ws) in rows.flatten() {
                            if sid.trim().is_empty() {
                                continue;
                            }
                            let title = clean_session_title(&raw_title);
                            let ws = normalize_workspace_name(&raw_ws);
                            let sm = self.session_meta.entry(sid).or_default();
                            if !title.is_empty() {
                                sm.title = title;
                            }
                            if !ws.is_empty() {
                                sm.workspace_name = ws;
                            }
                        }
                    }
                }
            }
        }

        let mut credits = HashMap::new();
        if let Ok(mut stmt) = con.prepare(
            "SELECT session_id, credit_json, COALESCE(updated_at, 0) FROM session_usage WHERE credit_json IS NOT NULL AND credit_json != ''",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            }) {
                for (sid, cj, upd) in rows.flatten() {
                    let Ok(map) = serde_json::from_str::<HashMap<String, f64>>(&cj) else {
                        continue;
                    };
                    for (rid, credits_v) in map {
                        if !credits_v.is_finite() || credits_v < 0.0 {
                            continue;
                        }
                        credits.insert(
                            rid,
                            CreditEntry {
                                credits: credits_v,
                                updated_ms: upd,
                                session_id: sid.clone(),
                            },
                        );
                    }
                }
            }
        }
        self.credits = credits;
    }

    pub fn summary(&self) -> WorkbuddySummary {
        let now_secs = unix_now_secs();
        let today_ymd = Local::now().format("%Y-%m-%d").to_string();
        // (credits, requests, prompt_tokens, cache_hit_tokens, completion_tokens, steps)
        let mut models_acc: HashMap<String, (f64, u32, u64, u64, u64, u32)> = HashMap::new();
        let mut model_obs_acc: HashMap<String, Vec<(f64, String, RawCalibObs)>> = HashMap::new();
        let mut daily_obs_acc: HashMap<(String, String), Vec<RawCalibObs>> = HashMap::new();
        let mut req_timestamps: Vec<f64> = Vec::new();
        let mut daily_acc: HashMap<String, (f64, u32)> = HashMap::new();
        let mut daily_model_acc: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
        let mut recent: Vec<WbRecentRequest> = Vec::new();
        let mut requests_out: Vec<WbRequestStat> = Vec::new();
        let mut total_credits = 0.0_f64;
        let mut total_requests = 0_u32;
        let mut today_credits = 0.0_f64;
        let mut today_requests = 0_u32;
        let mut total_prompt = 0_u64;
        let mut total_hit = 0_u64;
        let mut total_comp = 0_u64;

        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let cfg = self.model_cfg.get(&model);
            let display_name = cfg.map(|c| c.display_name.clone()).unwrap_or_else(|| model.clone());
            let nominal_multiplier = cfg.and_then(|c| c.nominal_multiplier);
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let completion_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let sm = self.session_meta.get(&session_id);
            let title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();

            total_credits += ce.credits;
            total_requests += 1;
            total_prompt = total_prompt.saturating_add(prompt_tokens);
            total_hit = total_hit.saturating_add(cache_hit_tokens);
            total_comp = total_comp.saturating_add(completion_tokens);

            let e = models_acc.entry(model.clone()).or_insert((0.0, 0, 0, 0, 0, 0));
            e.0 += ce.credits;
            e.1 += 1;
            e.2 = e.2.saturating_add(prompt_tokens);
            e.3 = e.3.saturating_add(cache_hit_tokens);
            e.4 = e.4.saturating_add(completion_tokens);
            e.5 = e.5.saturating_add(steps);

            let ymd = ts_secs_to_ymd(ts);
            if ts > 0.0 {
                req_timestamps.push(ts);
            }
            if ce.credits > 0.0 && prompt_tokens.saturating_add(completion_tokens) > 0 {
                let miss = prompt_tokens.saturating_sub(cache_hit_tokens);
                let obs = RawCalibObs {
                    d_in: miss as f64,
                    d_cr: cache_hit_tokens as f64,
                    d_out: completion_tokens as f64,
                    d_pct: ce.credits,
                };
                model_obs_acc
                    .entry(model.clone())
                    .or_default()
                    .push((ts, ymd.clone(), obs.clone()));
                if !ymd.is_empty() {
                    daily_obs_acc
                        .entry((ymd.clone(), model.clone()))
                        .or_default()
                        .push(obs);
                }
            }
            if !ymd.is_empty() {
                let d = daily_acc.entry(ymd.clone()).or_insert((0.0, 0));
                d.0 += ce.credits;
                d.1 += 1;
                let dm = daily_model_acc.entry(ymd.clone()).or_default();
                *dm.entry(model.clone()).or_insert(0.0) += ce.credits;
                if ymd == today_ymd {
                    today_credits += ce.credits;
                    today_requests += 1;
                }
            }
            recent.push(WbRecentRequest {
                ts,
                model: model.clone(),
                display_name: display_name.clone(),
                credits: round2(ce.credits),
                nominal_multiplier,
            });
            let hit_pct = if prompt_tokens > 0 {
                round2(cache_hit_tokens as f64 / prompt_tokens as f64 * 100.0)
            } else {
                0.0
            };
            requests_out.push(WbRequestStat {
                request_id: rid.clone(),
                session_id,
                title,
                workspace_name,
                ts,
                model,
                display_name,
                nominal_multiplier,
                credits: round2(ce.credits),
                prompt_tokens,
                cache_hit_tokens,
                completion_tokens,
                total_tokens: prompt_tokens.saturating_add(completion_tokens),
                cache_hit_pct: hit_pct,
                steps,
                api_equiv_usd: 0.0,
            });
        }

        let mut model_fits: HashMap<String, ThreeRateFit> = HashMap::new();
        for (model, mut rows) in model_obs_acc {
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let today_obs: Vec<RawCalibObs> = rows
                .iter()
                .filter(|(_, y, _)| y == &today_ymd)
                .take(120)
                .map(|(_, _, o)| o.clone())
                .collect();
            let chosen_obs: Vec<RawCalibObs> = if today_obs.len() >= 8 {
                today_obs
            } else {
                let w7 = rows
                    .iter()
                    .filter(|(t, _, _)| *t >= now_secs - 7.0 * 86_400.0)
                    .take(120)
                    .map(|(_, _, o)| o.clone())
                    .collect::<Vec<_>>();
                if w7.len() >= 8 {
                    w7
                } else {
                    let w30 = rows
                        .iter()
                        .filter(|(t, _, _)| *t >= now_secs - 30.0 * 86_400.0)
                        .take(120)
                        .map(|(_, _, o)| o.clone())
                        .collect::<Vec<_>>();
                    if w30.len() >= 8 {
                        w30
                    } else {
                        rows.into_iter().take(120).map(|(_, _, o)| o).collect()
                    }
                }
            };
            if let Some(fit) = fit_three_rates(&chosen_obs) {
                model_fits.insert(model, fit);
            }
        }

        let mult_items: Vec<(String, f64, Option<f64>, f64, u32)> = models_acc
            .keys()
            .filter_map(|model| {
                let fit = model_fits.get(model)?;
                let nom = self.model_cfg.get(model).and_then(|c| c.nominal_multiplier);
                Some((
                    model.clone(),
                    fit.composite_per_m,
                    nom,
                    fit.r_squared,
                    fit.sample_count,
                ))
            })
            .collect();
        let (empirical_base_credits_per_m, mult_map) = compute_wb_empirical_multipliers(&mult_items);

        let mut models: Vec<WbModelStat> = models_acc
            .into_iter()
            .map(|(model, (credits, requests, prompt, hit, comp, steps))| {
                let cfg = self.model_cfg.get(&model);
                let hit_pct = if prompt > 0 {
                    round2(hit as f64 / prompt as f64 * 100.0)
                } else {
                    0.0
                };
                let fit = model_fits.get(&model);
                let mult_entry = mult_map.get(&model);
                WbModelStat {
                    display_name: cfg.map(|c| c.display_name.clone()).unwrap_or_else(|| model.clone()),
                    vendor: cfg.map(|c| c.vendor.clone()).unwrap_or_default(),
                    nominal_multiplier: cfg.and_then(|c| c.nominal_multiplier),
                    model,
                    requests,
                    credits: round2(credits),
                    avg_credits: if requests > 0 { round2(credits / requests as f64) } else { 0.0 },
                    share_pct: if total_credits > 0.0 { round2(credits / total_credits * 100.0) } else { 0.0 },
                    prompt_tokens: prompt,
                    cache_hit_tokens: hit,
                    completion_tokens: comp,
                    total_tokens: prompt.saturating_add(comp),
                    cache_hit_pct: hit_pct,
                    steps,
                    api_equiv_usd: 0.0,
                    usd_per_credit: None,
                    in_per_m: fit.map(|f| round4(f.in_per_m)),
                    cache_per_m: fit.map(|f| round4(f.cache_per_m)),
                    out_per_m: fit.map(|f| round4(f.out_per_m)),
                    composite_per_m: fit.map(|f| round4(f.composite_per_m)),
                    est_multiplier: mult_entry.map(|(m, _)| round4(*m)),
                    multiplier_dev_pct: mult_entry.and_then(|(_, d)| d.map(round2)),
                    r_squared: fit.map(|f| round4(f.r_squared)),
                    fit_confidence: fit.map(|f| f.confidence.clone()).unwrap_or_default(),
                    fit_samples: fit.map(|f| f.sample_count).unwrap_or(0),
                }
            })
            .collect();
        models.sort_by(|a, b| b.credits.partial_cmp(&a.credits).unwrap_or(std::cmp::Ordering::Equal));

        let mut daily: Vec<WbDailyPoint> = daily_acc
            .into_iter()
            .map(|(date_ymd, (credits, requests))| {
                let by_model = daily_model_acc
                    .get(&date_ymd)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), round2(*v))).collect())
                    .unwrap_or_default();
                WbDailyPoint {
                    date_ymd,
                    credits: round2(credits),
                    requests,
                    by_model,
                }
            })
            .collect();
        daily.sort_by(|a, b| a.date_ymd.cmp(&b.date_ymd));
        if daily.len() > 60 {
            daily = daily.split_off(daily.len() - 60);
        }
        let min_daily_ymd = daily.first().map(|d| d.date_ymd.clone());

        let mut daily_model_rates: Vec<WbDailyModelRate> = daily_obs_acc
            .into_iter()
            .filter_map(|((date_ymd, model), obs_vec)| {
                if let Some(ref min_ymd) = min_daily_ymd {
                    if &date_ymd < min_ymd {
                        return None;
                    }
                }
                let sample_count = obs_vec.len() as u32;
                let (comp_opt, r2) = if obs_vec.len() >= 6 {
                    if let Some(f) = fit_three_rates(&obs_vec) {
                        (Some(f.composite_per_m), f.r_squared)
                    } else {
                        (None, 0.0)
                    }
                } else {
                    (None, 0.0)
                };
                let composite_per_m = match comp_opt {
                    Some(c) if c.is_finite() && c > 0.0 => c,
                    _ => {
                        let sum_cr: f64 = obs_vec.iter().map(|o| o.d_pct).sum();
                        let sum_in: f64 = obs_vec.iter().map(|o| o.d_in).sum();
                        let sum_hit: f64 = obs_vec.iter().map(|o| o.d_cr).sum();
                        let sum_out: f64 = obs_vec.iter().map(|o| o.d_out).sum();
                        if let Some(gf) = model_fits.get(&model).filter(|gf| gf.composite_per_m > 0.0)
                        {
                            let expected = (sum_in * gf.in_per_m
                                + sum_hit * gf.cache_per_m
                                + sum_out * gf.out_per_m)
                                / 1_000_000.0;
                            if expected > 0.0 {
                                gf.composite_per_m * (sum_cr / expected)
                            } else {
                                let w_tok = sum_in * COMPOSITE_IN_WEIGHT
                                    + sum_hit * COMPOSITE_CACHE_WEIGHT
                                    + sum_out * COMPOSITE_OUT_WEIGHT;
                                if w_tok > 0.0 {
                                    (sum_cr / w_tok) * 1_000_000.0
                                } else {
                                    return None;
                                }
                            }
                        } else {
                            let w_tok = sum_in * COMPOSITE_IN_WEIGHT
                                + sum_hit * COMPOSITE_CACHE_WEIGHT
                                + sum_out * COMPOSITE_OUT_WEIGHT;
                            if w_tok > 0.0 {
                                (sum_cr / w_tok) * 1_000_000.0
                            } else {
                                return None;
                            }
                        }
                    }
                };
                if !composite_per_m.is_finite() || composite_per_m <= 0.0 {
                    return None;
                }
                let display_name = self
                    .model_cfg
                    .get(&model)
                    .map(|c| c.display_name.clone())
                    .unwrap_or_else(|| model.clone());
                Some(WbDailyModelRate {
                    date_ymd,
                    model,
                    display_name,
                    composite_per_m: round4(composite_per_m),
                    r_squared: round4(r2),
                    sample_count,
                })
            })
            .collect();
        daily_model_rates.sort_by(|a, b| {
            a.date_ymd
                .cmp(&b.date_ymd)
                .then_with(|| a.model.cmp(&b.model))
        });

        let active_secs = {
            let mut active_f = 0.0_f64;
            if !req_timestamps.is_empty() {
                req_timestamps
                    .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mut cluster_span = 0.0_f64;
                let mut cluster_count = 1u32;
                for w in req_timestamps.windows(2) {
                    let dt = w[1] - w[0];
                    if dt <= 300.0 {
                        if dt > 0.0 {
                            cluster_span += dt;
                        }
                        cluster_count = cluster_count.saturating_add(1);
                    } else {
                        active_f += if cluster_count == 1 || cluster_span <= 0.0 {
                            30.0
                        } else {
                            cluster_span
                        };
                        cluster_span = 0.0;
                        cluster_count = 1;
                    }
                }
                active_f += if cluster_count == 1 || cluster_span <= 0.0 {
                    30.0
                } else {
                    cluster_span
                };
            }
            active_f.round() as u64
        };

        let tier_presets = vec![
            WbTierPreset {
                name: "免费额度".to_string(),
                credits: 100.0,
            },
            WbTierPreset {
                name: "青春版".to_string(),
                credits: 500.0,
            },
            WbTierPreset {
                name: "专业版月卡".to_string(),
                credits: 1000.0,
            },
            WbTierPreset {
                name: "高级版".to_string(),
                credits: 2500.0,
            },
            WbTierPreset {
                name: "旗舰版".to_string(),
                credits: 5000.0,
            },
        ];

        recent.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        recent.truncate(15);
        requests_out.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        requests_out.truncate(1000);

        let live_sessions: Vec<&SessionRow> = self.sessions.iter().filter(|s| s.deleted_at <= 0).collect();
        let working_sessions = live_sessions.iter().filter(|s| s.status.eq_ignore_ascii_case("working")).count() as u32;
        let latest_session = live_sessions
            .iter()
            .max_by_key(|s| s.last_activity_ms.max(s.updated_ms));
        let latest_request_entry = self
            .requests
            .iter()
            .filter(|(_, r)| r.last_ts_ms > 0)
            .max_by_key(|(_, r)| r.last_ts_ms);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        let mut db_session_status: HashMap<String, String> = HashMap::new();
        for s in &live_sessions {
            let sid = s.id.trim();
            if !sid.is_empty() {
                db_session_status.insert(sid.to_string(), s.status.trim().to_ascii_lowercase());
            }
        }
        let mut active_set: HashSet<String> = HashSet::new();
        for (sid, st) in &db_session_status {
            if st == "working" {
                active_set.insert(sid.clone());
            }
        }
        for (rid, req) in &self.requests {
            if req.terminal
                || self.credits.contains_key(rid)
                || req.last_ts_ms <= 0
                || now_ms - req.last_ts_ms >= 25_000
            {
                continue;
            }
            let sid = req.session_id.trim();
            if sid.is_empty() {
                continue;
            }
            if let Some(db_st) = db_session_status.get(sid) {
                if db_st != "working" {
                    continue;
                }
            }
            active_set.insert(sid.to_string());
        }
        let mut active_session_ids: Vec<String> = active_set.into_iter().collect();
        active_session_ids.sort();
        let session_states: HashMap<String, String> = active_session_ids
            .iter()
            .map(|id| (id.clone(), "working".to_string()))
            .collect();

        let (latest_status, latest_model) = if working_sessions > 0 {
            ("working".to_string(), latest_session.map(|s| s.model.clone()).unwrap_or_default())
        } else if let Some((rid, req)) = latest_request_entry {
            let db_allows = db_session_status
                .get(req.session_id.trim())
                .map(|st| st == "working")
                .unwrap_or(true);
            if !req.terminal
                && !self.credits.contains_key(rid)
                && now_ms - req.last_ts_ms < 25_000
                && db_allows
            {
                ("working".to_string(), req.model.clone())
            } else {
                ("completed".to_string(), if req.model.is_empty() { latest_session.map(|s| s.model.clone()).unwrap_or_default() } else { req.model.clone() })
            }
        } else if let Some(s) = latest_session {
            (s.status.to_lowercase(), s.model.clone())
        } else {
            (String::new(), String::new())
        };
        let latest_model_name = self
            .model_cfg
            .get(&latest_model)
            .map(|c| c.display_name.clone())
            .unwrap_or_else(|| latest_model.clone());

        let total_hit_pct = if total_prompt > 0 {
            round2(total_hit as f64 / total_prompt as f64 * 100.0)
        } else {
            0.0
        };

        WorkbuddySummary {
            available: self.root.is_some() && (!self.credits.is_empty() || !self.sessions.is_empty()),
            updated_at: self.updated_at,
            total_credits: round2(total_credits),
            total_requests,
            today_credits: round2(today_credits),
            today_requests,
            working_sessions,
            active_session_ids,
            session_states,
            latest_status,
            latest_model,
            latest_model_name,
            models,
            daily,
            recent,
            requests: requests_out,
            total_prompt_tokens: total_prompt,
            cache_hit_tokens: total_hit,
            completion_tokens: total_comp,
            total_tokens: total_prompt.saturating_add(total_comp),
            cache_hit_pct: total_hit_pct,
            active_secs,
            daily_model_rates,
            tier_presets,
            empirical_base_credits_per_m: empirical_base_credits_per_m.map(round4),
        }
    }

    pub fn signature(&self) -> String {
        let s = self.summary();
        format!(
            "{}:{}:{}:{}:{}:{:?}:{:?}",
            s.total_requests,
            s.total_credits,
            s.today_credits,
            s.working_sessions,
            s.latest_status,
            s.active_session_ids,
            s.models.iter().map(|m| (m.model.clone(), m.requests, m.credits)).collect::<Vec<_>>()
        )
    }

    #[allow(dead_code)]
    pub fn to_unified_turns(&self) -> Vec<UnifiedTurn> {
        let mut out = Vec::with_capacity(self.credits.len());
        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let cfg = self.model_cfg.get(&model);
            let display_name = cfg
                .map(|c| c.display_name.clone())
                .unwrap_or_else(|| model.clone());
            let nominal_multiplier = cfg.and_then(|c| c.nominal_multiplier);
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let input_tokens = prompt_tokens.saturating_sub(cache_hit_tokens);
            let output_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let sm = self.session_meta.get(&session_id);
            let session_title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();

            out.push(UnifiedTurn {
                ts,
                source: "workbuddy".to_string(),
                pool: "workbuddy".to_string(),
                session_id,
                session_title,
                workspace_name,
                model_id: model,
                display_name,
                input_tokens,
                cache_read_tokens: cache_hit_tokens,
                output_tokens,
                credits: Some(ce.credits),
                steps,
                nominal_multiplier,
            });
        }
        out.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
        out
    }
}

/// 用公开费率表为 WB 模型/请求补充 API 等值美元与“1 积分 ≈ $X”。
/// 未匹配到公开单价的模型保持 0 / None，由界面标注“待补全”。
pub fn apply_pricing(summary: &mut WorkbuddySummary, pricing: &PricingCache) {
    let mut rates_cache: HashMap<String, Option<(f64, f64, f64)>> = HashMap::new();
    for m in summary.models.iter_mut() {
        let rates = *rates_cache
            .entry(m.model.clone())
            .or_insert_with(|| lookup_model_rates(pricing, &m.model));
        if let Some((in_r, cr_r, out_r)) = rates {
            let miss = m.prompt_tokens.saturating_sub(m.cache_hit_tokens);
            let usd = (miss as f64 * in_r
                + m.cache_hit_tokens as f64 * cr_r
                + m.completion_tokens as f64 * out_r)
                / 1_000_000.0;
            m.api_equiv_usd = round4(usd);
            m.usd_per_credit = if m.credits > 0.0 {
                Some(round4(usd / m.credits))
            } else {
                None
            };
        }
    }
    for r in summary.requests.iter_mut() {
        let rates = *rates_cache
            .entry(r.model.clone())
            .or_insert_with(|| lookup_model_rates(pricing, &r.model));
        if let Some((in_r, cr_r, out_r)) = rates {
            let miss = r.prompt_tokens.saturating_sub(r.cache_hit_tokens);
            r.api_equiv_usd = round4(
                (miss as f64 * in_r
                    + r.cache_hit_tokens as f64 * cr_r
                    + r.completion_tokens as f64 * out_r)
                    / 1_000_000.0,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = File::create(path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    #[test]
    fn credit_multiplier_parse() {
        assert_eq!(parse_credit_multiplier("x0.11"), Some(0.11));
        assert_eq!(parse_credit_multiplier(" X1.00 "), Some(1.0));
        assert_eq!(parse_credit_multiplier("x0.00"), Some(0.0));
        assert_eq!(parse_credit_multiplier(""), None);
        assert_eq!(parse_credit_multiplier("abc"), None);
    }

    #[test]
    fn scans_local_fixture_readonly() {
        let root = std::env::temp_dir().join(format!("wb_tel_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 会话 JSONL：两个请求，其一已终态
        let line1 = format!(
            r#"{{"type":"message","timestamp":{},"providerData":{{"conversationRequestId":"req-a"}}}}"#,
            now_ms - 5000
        );
        let line2 = format!(
            r#"{{"type":"reasoning","timestamp":{},"providerData":{{"conversationRequestId":"req-a","model":"deepseek-v4.1-flash"}}}}"#,
            now_ms - 4500
        );
        let line3 = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-1","providerData":{{"conversationRequestId":"req-a","model":"deepseek-v4.1-flash","finishReason":"end_turn","rawUsage":{{"prompt_tokens":1000,"prompt_cache_hit_tokens":800,"completion_tokens":200,"credit":1.18}}}}}}"#,
            now_ms - 1000
        );
        let line4 = format!(
            r#"{{"type":"reasoning","timestamp":{},"providerData":{{"conversationRequestId":"req-b","model":"deepseek-v4.1-flash"}}}}"#,
            now_ms - 2000
        );
        let jsonl = format!("{}\n{}\n{}\n{}\n", line1, line2, line3, line4);
        write_file(&root.join("projects").join("ws").join("s.jsonl"), &jsonl);

        // 产品配置
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[{"id":"deepseek-v4.1-flash","name":"DeepSeek-V4.1-Flash","vendor":"f","credits":"x0.11"}]}}}"#,
        );

        // SQLite 数据库（测试自建临时库，不含真实数据）
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-1','working',?1,?1,0,'deepseek-v4.1-flash')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-1',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-a":1.18,"req-b":0.43}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(s.available);
        assert_eq!(s.total_requests, 2);
        assert!((s.total_credits - 1.61).abs() < 1e-6, "total {}", s.total_credits);
        assert_eq!(s.working_sessions, 1);
        assert_eq!(s.active_session_ids, vec!["sess-1".to_string()]);
        assert_eq!(
            s.session_states.get("sess-1").map(String::as_str),
            Some("working")
        );
        assert_eq!(s.latest_status, "working");
        assert_eq!(s.models.len(), 1);
        assert_eq!(s.models[0].model, "deepseek-v4.1-flash");
        assert_eq!(s.models[0].nominal_multiplier, Some(0.11));
        assert_eq!(s.models[0].display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(s.models[0].requests, 2);
        assert!((s.models[0].avg_credits - 0.81).abs() < 1e-6);
        assert_eq!(s.daily.len(), 1);
        assert!((s.daily[0].by_model.get("deepseek-v4.1-flash").copied().unwrap_or(0.0) - 1.61).abs() < 1e-6);
        assert_eq!(s.total_prompt_tokens, 1000);
        assert_eq!(s.cache_hit_tokens, 800);
        assert_eq!(s.completion_tokens, 200);
        assert_eq!(s.total_tokens, 1200);
        assert!((s.cache_hit_pct - 80.0).abs() < 1e-6);
        assert_eq!(s.requests.len(), 2);
        let req_a = s.requests.iter().find(|r| r.request_id == "req-a").unwrap();
        assert_eq!(req_a.session_id, "sess-1");
        assert_eq!(req_a.steps, 1);
        assert_eq!(req_a.cache_hit_tokens, 800);
        assert_eq!(s.models[0].steps, 1);
        assert_eq!(s.models[0].cache_hit_tokens, 800);

        // 公开单价换算：800 命中 / 200 未命中 / 200 输出
        let pricing = crate::pricing::PricingCache {
            prices: vec![crate::pricing::ModelPriceEntry {
                model_key: "deepseek-v4.1-flash".to_string(),
                display_name: "DeepSeek-V4.1-Flash".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 1.0,
                cache_read_per_m: 0.1,
                output_per_m: 4.0,
                max_input_tokens: None,
            }],
            ..Default::default()
        };
        let mut s_priced = s.clone();
        apply_pricing(&mut s_priced, &pricing);
        assert!(s_priced.models[0].usd_per_credit.unwrap() > 0.0);
        assert!(s_priced.models[0].api_equiv_usd > 0.0);

        let unified = tel.to_unified_turns();
        assert_eq!(unified.len(), 2);
        let u_a = unified.iter().find(|u| u.credits == Some(1.18)).unwrap();
        assert_eq!(u_a.source, "workbuddy");
        assert_eq!(u_a.pool, "workbuddy");
        assert_eq!(u_a.model_id, "deepseek-v4.1-flash");
        assert_eq!(u_a.display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(u_a.input_tokens, 200);
        assert_eq!(u_a.cache_read_tokens, 800);
        assert_eq!(u_a.output_tokens, 200);
        assert_eq!(u_a.steps, 1);
        assert_eq!(u_a.nominal_multiplier, Some(0.11));

        // 增量追加：只读取新增行
        let extra = format!(
            "{}\n",
            r#"{"type":"reasoning","timestamp":NOW,"providerData":{"conversationRequestId":"req-c","model":"deepseek-v4.1-flash"}}"#.replace("NOW", &(now_ms - 500).to_string())
        );
        {
            let mut f = fs::OpenOptions::new().append(true).open(root.join("projects").join("ws").join("s.jsonl")).unwrap();
            f.write_all(extra.as_bytes()).unwrap();
        }
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "UPDATE session_usage SET credit_json = ?1 WHERE session_id = 'sess-1'",
                [r#"{"req-a":1.18,"req-b":0.43,"req-c":2.00}"#],
            )
            .unwrap();
        }
        tel.scan();
        let s2 = tel.summary();
        assert_eq!(s2.total_requests, 3);
        assert!((s2.total_credits - 3.61).abs() < 1e-6, "total2 {}", s2.total_credits);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_session_title_and_workspace_name() {
        assert_eq!(normalize_workspace_name(r"D:\AI\plugin\gemini_quota"), "gemini_quota");
        assert_eq!(normalize_workspace_name("/Users/alice/dev/my-app/"), "my-app");
        assert_eq!(normalize_workspace_name("d--AI-plugin-gemini_quota"), "gemini_quota");
        assert_eq!(normalize_workspace_name("file:///d:/work/demo_repo"), "demo_repo");
        assert_eq!(clean_session_title("  修复\n登录\t会话  "), "修复 登录 会话");

        let root = std::env::temp_dir().join(format!("wb_tel_meta_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl_a = format!(
            "{}\n",
            r#"{"type":"acp-terminal-state","timestamp":NOW,"sessionId":"sess-db","providerData":{"conversationRequestId":"req-db","model":"claude-sonnet-4","rawUsage":{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}"#.replace("NOW", &(now_ms - 1000).to_string())
        );
        write_file(&root.join("projects").join("ws").join("a.jsonl"), &jsonl_a);

        // 另一条会话无 DB 元数据时回退到编码目录名 d--AI-plugin-gemini_quota
        let jsonl_b = format!(
            "{}\n",
            r#"{"type":"acp-terminal-state","timestamp":NOW,"sessionId":"sess-dir","providerData":{"conversationRequestId":"req-dir","model":"claude-sonnet-4","rawUsage":{"prompt_tokens":80,"prompt_cache_hit_tokens":20,"completion_tokens":10}}}"#.replace("NOW", &(now_ms - 500).to_string())
        );
        write_file(
            &root.join("projects").join("d--AI-plugin-gemini_quota").join("b.jsonl"),
            &jsonl_b,
        );

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT, title TEXT, workspace_path TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-db','completed',?1,?1,0,'claude-sonnet-4','修复登录\n与余额','D:\\AI\\plugin\\my_workspace')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-db',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-db":2.50}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-dir',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-dir":1.25}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();

        let s = tel.summary();
        let req_db = s.requests.iter().find(|r| r.request_id == "req-db").unwrap();
        assert_eq!(req_db.title, "修复登录 与余额");
        assert_eq!(req_db.workspace_name, "my_workspace");

        let req_dir = s.requests.iter().find(|r| r.request_id == "req-dir").unwrap();
        assert_eq!(req_dir.title, "");
        assert_eq!(req_dir.workspace_name, "gemini_quota");

        let turns = tel.to_unified_turns();
        let t_db = turns.iter().find(|t| t.session_id == "sess-db").unwrap();
        assert_eq!(t_db.session_title, "修复登录 与余额");
        assert_eq!(t_db.workspace_name, "my_workspace");
        let t_dir = turns.iter().find(|t| t.session_id == "sess-dir").unwrap();
        assert_eq!(t_dir.workspace_name, "gemini_quota");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fits_wb_three_rates_empirical_mult_daily_rates_and_active_secs() {
        let root = std::env::temp_dir().join(format!("wb_tel_fit_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 构造两个模型：flash (x0.11 准确) 与 mid (标称 x0.50 但实际消耗按 x0.65，偏高 +30%)
        // 时间戳：前 8 条集中在同一簇（每条间隔 30s -> 7*30 = 210s），最后 1 条隔离（+600s -> 30s），共 240s（或各模型）
        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for i in 0..8_i64 {
            let rid = format!("f-{i}");
            let ts = now_ms - 1_200_000 + i * 30_000;
            let miss = 20_000 + (i % 4) * 10_000;
            let hit = 200_000 + ((i * 3) % 5) * 80_000;
            let comp = 5_000 + (i % 3) * 3_000;
            let prompt = miss + hit;
            let cr = (miss as f64 * 0.22 + hit as f64 * 0.022 + comp as f64 * 0.88) / 1_000_000.0
                * 10.0; // wait: let's scale cleanly so composite ~ 0.22? Let's compute directly:
            // 让 in=0.22*10=2.2? 不如直接用 exact 率：in=2.2, hit=0.11, out=4.4 => composite = 2.2*0.0495 + 0.11*0.9405 + 4.4*0.01 = 0.256355
            // 更简单直观：in=0.22, hit=0.22, out=0.22 => composite 严格 = 0.22！
            let _ = cr;
            let cr_exact = (miss as f64 * 0.22 + hit as f64 * 0.22 + comp as f64 * 0.22) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-flash","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // mid 模型 8 条，率 = 1.30 (标称 x0.50，实测 1.30 / 2.0 = 0.65 -> +30%)，且集中在另一簇（间隔 20s -> 7*20=140s）
        for i in 0..8_i64 {
            let rid = format!("m-{i}");
            let ts = now_ms - 500_000 + i * 20_000;
            let miss = 30_000 + (i % 3) * 15_000;
            let hit = 150_000 + ((i * 2) % 4) * 60_000;
            let comp = 8_000 + (i % 2) * 4_000;
            let prompt = miss + hit;
            let cr_exact = (miss as f64 * 1.30 + hit as f64 * 1.30 + comp as f64 * 1.30) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-mid","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // pro 模型 8 条，率 = 2.00 (标称 x1.00 -> k_i = 2.00)，落在第三簇（间隔 20s -> 7*20=140s）
        for i in 0..8_i64 {
            let rid = format!("p-{i}");
            let ts = now_ms - 800_000 + i * 20_000;
            let miss = 25_000 + (i % 4) * 12_000;
            let hit = 180_000 + ((i * 2) % 5) * 70_000;
            let comp = 6_000 + (i % 2) * 4_000;
            let prompt = miss + hit;
            let cr_exact = (miss as f64 * 2.00 + hit as f64 * 2.00 + comp as f64 * 2.00) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-pro","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // 额外 1 条孤立请求（仅有 1 条的 model-solo，落在当前 +30s）
        let ts_solo = now_ms - 10_000;
        credit_map.insert("solo-1".to_string(), serde_json::json!(0.40));
        jsonl.push_str(&format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"solo-1","model":"model-solo","rawUsage":{{"prompt_tokens":100000,"prompt_cache_hit_tokens":90000,"completion_tokens":5000}}}}}}"#,
            ts_solo
        ));
        jsonl.push('\n');

        write_file(&root.join("projects").join("ws").join("fit.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"model-flash","name":"Model Flash","vendor":"ds","credits":"x0.11"},
                {"id":"model-mid","name":"Model Mid","vendor":"ant","credits":"x0.50"},
                {"id":"model-pro","name":"Model Pro","vendor":"ant","credits":"x1.00"},
                {"id":"model-solo","name":"Model Solo","vendor":"oai","credits":"x1.00"}
            ]}}}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-fit',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        let mf = s.models.iter().find(|m| m.model == "model-flash").unwrap();
        assert!((mf.composite_per_m.unwrap() - 0.22).abs() < 0.01, "mf={:?}", mf.composite_per_m);
        assert_eq!(mf.fit_samples, 8);
        assert!(mf.r_squared.unwrap() >= 0.99);

        let mm = s.models.iter().find(|m| m.model == "model-mid").unwrap();
        assert!((mm.composite_per_m.unwrap() - 1.30).abs() < 0.02, "mm={:?}", mm.composite_per_m);

        // k_i: flash=0.22/0.11=2.0, pro=2.00/1.00=2.0, mid=1.30/0.50=2.6 => median=2.0
        assert!((s.empirical_base_credits_per_m.unwrap() - 2.0).abs() < 0.02);
        assert!((mm.est_multiplier.unwrap() - 0.65).abs() < 0.02);
        assert!((mm.multiplier_dev_pct.unwrap() - 30.0).abs() < 2.0);

        // active_secs: flash (-1200s..-990s)、pro (-800s..-660s，间隔190s<=300s)、mid (-500s..-360s，间隔160s<=300s) 合并为 840s，solo (-10s，间隔350s>300s) 为 30s => 870s
        assert_eq!(s.active_secs, 870);
        // tier_presets
        assert_eq!(s.tier_presets.len(), 5);
        // daily_model_rates 包含 model-flash, model-mid, model-solo
        assert!(s.daily_model_rates.iter().any(|d| d.model == "model-flash" && d.sample_count == 8));
        assert!(s.daily_model_rates.iter().any(|d| d.model == "model-solo" && d.sample_count == 1 && d.composite_per_m > 0.0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_wb_empirical_multipliers_when_fewer_than_three_qualified_models() {
        let root = std::env::temp_dir().join(format!("wb_tel_two_mod_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for (prefix, mid, rate, base_ts) in [
            ("a", "model-a", 0.22_f64, now_ms - 900_000),
            ("b", "model-b", 1.80_f64, now_ms - 400_000),
        ] {
            for i in 0..8_i64 {
                let rid = format!("{prefix}-{i}");
                let ts = base_ts + i * 20_000;
                let miss = 20_000 + (i % 4) * 10_000;
                let hit = 150_000 + ((i * 3) % 4) * 60_000;
                let comp = 5_000 + (i % 3) * 3_000;
                let prompt = miss + hit;
                let cr = (miss as f64 + hit as f64 + comp as f64) * rate / 1_000_000.0;
                credit_map.insert(rid.clone(), serde_json::json!(cr));
                jsonl.push_str(&format!(
                    r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-two","providerData":{{"conversationRequestId":"{}","model":"{}","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                    ts, rid, mid, prompt, hit, comp
                ));
                jsonl.push('\n');
            }
        }
        // 非终态活跃请求应将对应 sessionId 标记为 working（即使 sessions 表无 id 列）
        jsonl.push_str(&format!(
            r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-live-req","providerData":{{"conversationRequestId":"req-live","model":"model-a"}}}}"#,
            now_ms - 5_000
        ));
        jsonl.push('\n');

        write_file(&root.join("projects").join("ws").join("two.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"model-a","name":"Model A","vendor":"ds","credits":"x0.11"},
                {"id":"model-b","name":"Model B","vendor":"ant","credits":"x0.50"}
            ]}}}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('completed',?1,?1,0,'model-a')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-two',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(s.empirical_base_credits_per_m.is_none());
        for m in &s.models {
            assert!(m.est_multiplier.is_none(), "model={} est={:?}", m.model, m.est_multiplier);
            assert!(m.multiplier_dev_pct.is_none(), "model={} dev={:?}", m.model, m.multiplier_dev_pct);
        }
        assert!(s.active_session_ids.contains(&"s-live-req".to_string()));
        assert_eq!(
            s.session_states.get("s-live-req").map(String::as_str),
            Some("working")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wb_working_state_respects_db_credits_and_25s_timeout() {
        let root = std::env::temp_dir().join(format!("wb_tel_work_gate_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl = format!(
            "{}\n{}\n{}\n{}\n",
            // 1) DB 已标记 completed，即使 2s 前有非终态 JSONL 也必须空闲
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-db-done","providerData":{{"conversationRequestId":"r-db-done","model":"m1"}}}}"#,
                now_ms - 2_000
            ),
            // 2) 无 DB 行但已在 session_usage.credit_json 扣费，必须空闲
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-billed","providerData":{{"conversationRequestId":"r-billed","model":"m1"}}}}"#,
                now_ms - 2_000
            ),
            // 3) 无 DB 行、未扣费，但已超过 25s（30s 前）-> 必须退出 working
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-stale","providerData":{{"conversationRequestId":"r-stale","model":"m1"}}}}"#,
                now_ms - 30_000
            ),
            // 4) 无 DB 行、未扣费，且在 25s 内（10s 前）-> working
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-fresh","providerData":{{"conversationRequestId":"r-fresh","model":"m1"}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("gate.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s-db-done','completed',?1,?1,0,'m1')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-billed',?1,?2)",
                rusqlite::params![now_ms, r#"{"r-billed":1.25}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(!s.active_session_ids.contains(&"s-db-done".to_string()));
        assert!(!s.active_session_ids.contains(&"s-billed".to_string()));
        assert!(!s.active_session_ids.contains(&"s-stale".to_string()));
        assert_eq!(s.active_session_ids, vec!["s-fresh".to_string()]);
        assert_eq!(
            s.session_states.get("s-fresh").map(String::as_str),
            Some("working")
        );

        let _ = fs::remove_dir_all(&root);
    }
}
