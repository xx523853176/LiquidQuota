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
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};

#[derive(Clone, Debug, Default)]
struct ReqMeta {
    model: String,
    first_ts_ms: i64,
    last_ts_ms: i64,
    last_type: String,
    terminal: bool,
}

#[derive(Clone, Debug, Default)]
struct CreditEntry {
    credits: f64,
    updated_ms: i64,
}

#[derive(Clone, Debug, Default)]
struct ModelConfigEntry {
    display_name: String,
    vendor: String,
    nominal_multiplier: Option<f64>,
}

#[derive(Clone, Debug, Default)]
struct SessionRow {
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
pub struct WorkbuddySummary {
    pub available: bool,
    pub updated_at: f64,
    pub total_credits: f64,
    pub total_requests: u32,
    pub today_credits: f64,
    pub today_requests: u32,
    pub working_sessions: u32,
    pub latest_status: String,
    pub latest_model: String,
    pub latest_model_name: String,
    pub models: Vec<WbModelStat>,
    pub daily: Vec<WbDailyPoint>,
    pub recent: Vec<WbRecentRequest>,
}

pub struct WorkbuddyTelemetry {
    root: Option<PathBuf>,
    requests: HashMap<String, ReqMeta>,
    file_offsets: HashMap<PathBuf, u64>,
    credits: HashMap<String, CreditEntry>,
    sessions: Vec<SessionRow>,
    model_cfg: HashMap<String, ModelConfigEntry>,
    updated_at: f64,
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

impl WorkbuddyTelemetry {
    pub fn new() -> Self {
        let root = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join(".workbuddy"))
            .filter(|p| p.is_dir());
        Self {
            root,
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            model_cfg: HashMap::new(),
            updated_at: 0.0,
        }
    }

    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        let exists = root.is_dir();
        Self {
            root: if exists { Some(root) } else { None },
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            model_cfg: HashMap::new(),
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
        self.updated_at = unix_now_secs();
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
        let mut files = Vec::new();
        for d in dirs.flatten() {
            let p = d.path();
            if p.is_dir() {
                if let Ok(entries) = fs::read_dir(&p) {
                    for e in entries.flatten() {
                        let fp = e.path();
                        if fp.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("jsonl")).unwrap_or(false) {
                            files.push(fp);
                        }
                    }
                }
            } else if p.extension().and_then(|x| x.to_str()).map(|x| x.eq_ignore_ascii_case("jsonl")).unwrap_or(false) {
                files.push(p);
            }
        }
        for fp in files {
            self.scan_one_jsonl(&fp);
        }
    }

    fn scan_one_jsonl(&mut self, path: &Path) {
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
                        self.process_event_value(&v);
                    }
                }
                start = i + 1;
                consumed = start;
            }
        }
        if start < buf.len() {
            if let Ok(v) = serde_json::from_slice::<Value>(&buf[start..]) {
                self.process_event_value(&v);
                consumed = buf.len();
            }
        }
        self.file_offsets.insert(path.to_path_buf(), off + consumed as u64);
    }

    fn process_event_value(&mut self, v: &Value) {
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
        if !typ.is_empty() {
            entry.last_type = typ.to_string();
        }
        if typ == "acp-terminal-state" {
            entry.terminal = true;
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

        let mut sessions = Vec::new();
        if let Ok(mut stmt) = con.prepare(
            "SELECT status, COALESCE(last_activity_at, 0), COALESCE(updated_at, 0), COALESCE(deleted_at, 0), COALESCE(model, '') FROM sessions",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(SessionRow {
                    status: r.get::<_, String>(0)?,
                    last_activity_ms: r.get::<_, i64>(1)?,
                    updated_ms: r.get::<_, i64>(2)?,
                    deleted_at: r.get::<_, i64>(3)?,
                    model: r.get::<_, String>(4)?,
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

        let mut credits = HashMap::new();
        if let Ok(mut stmt) = con.prepare(
            "SELECT session_id, credit_json, COALESCE(updated_at, 0) FROM session_usage WHERE credit_json IS NOT NULL AND credit_json != ''",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            }) {
                for (_sid, cj, upd) in rows.flatten() {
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
                            },
                        );
                    }
                }
            }
        }
        self.credits = credits;
    }

    pub fn summary(&self) -> WorkbuddySummary {
        let today_ymd = Local::now().format("%Y-%m-%d").to_string();
        let mut models_acc: HashMap<String, (f64, u32)> = HashMap::new();
        let mut daily_acc: HashMap<String, (f64, u32)> = HashMap::new();
        let mut daily_model_acc: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
        let mut recent: Vec<WbRecentRequest> = Vec::new();
        let mut total_credits = 0.0_f64;
        let mut total_requests = 0_u32;
        let mut today_credits = 0.0_f64;
        let mut today_requests = 0_u32;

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

            total_credits += ce.credits;
            total_requests += 1;
            let e = models_acc.entry(model.clone()).or_insert((0.0, 0));
            e.0 += ce.credits;
            e.1 += 1;

            let ymd = ts_secs_to_ymd(ts);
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
                model,
                display_name,
                credits: round2(ce.credits),
                nominal_multiplier,
            });
        }

        let mut models: Vec<WbModelStat> = models_acc
            .into_iter()
            .map(|(model, (credits, requests))| {
                let cfg = self.model_cfg.get(&model);
                WbModelStat {
                    display_name: cfg.map(|c| c.display_name.clone()).unwrap_or_else(|| model.clone()),
                    vendor: cfg.map(|c| c.vendor.clone()).unwrap_or_default(),
                    nominal_multiplier: cfg.and_then(|c| c.nominal_multiplier),
                    model,
                    requests,
                    credits: round2(credits),
                    avg_credits: if requests > 0 { round2(credits / requests as f64) } else { 0.0 },
                    share_pct: if total_credits > 0.0 { round2(credits / total_credits * 100.0) } else { 0.0 },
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

        recent.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        recent.truncate(15);

        let live_sessions: Vec<&SessionRow> = self.sessions.iter().filter(|s| s.deleted_at <= 0).collect();
        let working_sessions = live_sessions.iter().filter(|s| s.status.eq_ignore_ascii_case("working")).count() as u32;
        let latest_session = live_sessions
            .iter()
            .max_by_key(|s| s.last_activity_ms.max(s.updated_ms));
        let latest_request = self
            .requests
            .values()
            .filter(|r| r.last_ts_ms > 0)
            .max_by_key(|r| r.last_ts_ms);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let (latest_status, latest_model) = if working_sessions > 0 {
            ("working".to_string(), latest_session.map(|s| s.model.clone()).unwrap_or_default())
        } else if let Some(req) = latest_request {
            if !req.terminal && now_ms - req.last_ts_ms < 180_000 {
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

        WorkbuddySummary {
            available: self.root.is_some() && (!self.credits.is_empty() || !self.sessions.is_empty()),
            updated_at: self.updated_at,
            total_credits: round2(total_credits),
            total_requests,
            today_credits: round2(today_credits),
            today_requests,
            working_sessions,
            latest_status,
            latest_model,
            latest_model_name,
            models,
            daily,
            recent,
        }
    }

    pub fn signature(&self) -> String {
        let s = self.summary();
        format!(
            "{}:{}:{}:{}:{}:{:?}",
            s.total_requests,
            s.total_credits,
            s.today_credits,
            s.working_sessions,
            s.latest_status,
            s.models.iter().map(|m| (m.model.clone(), m.requests, m.credits)).collect::<Vec<_>>()
        )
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
            r#"{{"type":"acp-terminal-state","timestamp":{},"providerData":{{"conversationRequestId":"req-a","model":"deepseek-v4.1-flash","finishReason":"end_turn"}}}}"#,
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
        assert_eq!(s.latest_status, "working");
        assert_eq!(s.models.len(), 1);
        assert_eq!(s.models[0].model, "deepseek-v4.1-flash");
        assert_eq!(s.models[0].nominal_multiplier, Some(0.11));
        assert_eq!(s.models[0].display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(s.models[0].requests, 2);
        assert!((s.models[0].avg_credits - 0.81).abs() < 1e-6);
        assert_eq!(s.daily.len(), 1);
        assert!((s.daily[0].by_model.get("deepseek-v4.1-flash").copied().unwrap_or(0.0) - 1.61).abs() < 1e-6);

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
}
