use super::types::{CreditEntry, ModelConfigEntry, SessionRow, WorkbuddyTelemetry};
use super::{
    is_wb_route_tier, normalize_routed_model_id, normalize_thought_level,
    parse_credit_multiplier, wb_route_tier_info,
};
use chrono::{Local, TimeZone};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
pub(super) fn parse_credit_value(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x >= 0.0),
        Value::String(s) => parse_credit_multiplier(s),
        _ => None,
    }
}

pub(super) fn file_stamp(path: &Path) -> (u64, u128) {
    fs::metadata(path)
        .ok()
        .map(|md| {
            let mt = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            (md.len(), mt)
        })
        .unwrap_or((0, 0))
}

pub(super) fn strip_common_model_prefix(lower: &str) -> Option<&str> {
    for prefix in [
        "models/",
        "workbuddy/",
        "wb/",
        "tencent/",
        "hunyuan/",
        "deepseek/",
        "anthropic/",
        "openai/",
        "google/",
        "qwen/",
        "zhipu/",
        "moonshot/",
        "minimax/",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let r = rest.trim();
            if !r.is_empty() {
                return Some(r);
            }
        }
    }
    if let Some((_, rest)) = lower.rsplit_once('/') {
        let r = rest.trim();
        if !r.is_empty() {
            return Some(r);
        }
    }
    None
}

pub(super) fn model_key_variants(raw: &str) -> Vec<String> {
    let low = raw.trim().to_ascii_lowercase();
    if low.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(4);
    let mut push_unique = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    push_unique(low.clone());
    if let Some(stripped) = strip_common_model_prefix(&low) {
        let s = stripped.to_string();
        let hyphen = s.split_whitespace().collect::<Vec<_>>().join("-");
        let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        push_unique(s);
        push_unique(hyphen);
        push_unique(compact);
    }
    let hyphen = low.split_whitespace().collect::<Vec<_>>().join("-");
    let compact: String = low.chars().filter(|c| !c.is_whitespace()).collect();
    push_unique(hyphen);
    push_unique(compact);
    out
}

pub(super) fn is_skipped_project_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "backup" | "backups" | "archive" | "tmp" | "temp" | "node_modules"
    )
}

pub(super) fn collect_project_jsonl_files(
    dir: &Path,
    depth: usize,
    top_dir_name: Option<&str>,
    out: &mut Vec<(PathBuf, Option<String>, u128)>,
) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if p.is_dir() {
            if is_skipped_project_dir(name) {
                continue;
            }
            let next_top = if depth == 0 {
                Some(name)
            } else {
                top_dir_name
            };
            collect_project_jsonl_files(&p, depth + 1, next_top, out);
        } else if p
            .extension()
            .and_then(|x| x.to_str())
            .map(|x| x.eq_ignore_ascii_case("jsonl"))
            .unwrap_or(false)
        {
            let (_, mt) = file_stamp(&p);
            out.push((p, top_dir_name.map(|s| s.to_string()), mt));
        }
    }
}

pub(super) fn collect_product_config_files(dir: &Path, depth: usize, out: &mut Vec<(u128, u64, PathBuf)>) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for ent in entries.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_product_config_files(&p, depth + 1, out);
        } else if p.is_file() {
            let is_cfg = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("wb-product-config.json"))
                .unwrap_or(false);
            if is_cfg {
                let (len, mt) = file_stamp(&p);
                out.push((mt, len, p));
            }
        }
    }
}

pub(super) fn ts_secs_to_ymd(ts: f64) -> String {
    if !ts.is_finite() || ts <= 0.0 {
        return String::new();
    }
    Local
        .timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

pub(super) fn clean_session_title(raw: &str) -> String {
    raw.replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn is_placeholder_project_dir(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.is_empty() || matches!(low.as_str(), "ws" | "tmp" | "temp" | "default" | "unknown")
}

pub(super) fn normalize_workspace_name(raw: &str) -> String {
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

pub(super) fn table_columns(con: &rusqlite::Connection, table: &str) -> Vec<String> {
    let mut cols: Vec<String> = Vec::new();
    let sql = format!("PRAGMA table_info({table})");
    if let Ok(mut stmt) = con.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) {
            for col in rows.flatten() {
                cols.push(col);
            }
        }
    }
    cols
}

pub(super) fn parse_db_ts_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<i64>() {
        if n <= 0 {
            return None;
        }
        return Some(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    if let Ok(f) = s.parse::<f64>() {
        if !f.is_finite() || f <= 0.0 {
            return None;
        }
        let n = f.round() as i64;
        return Some(if n < 1_000_000_000_000 { n * 1000 } else { n });
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp_millis());
    }
    if let Ok(ndt) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Local
            .from_local_datetime(&ndt)
            .single()
            .map(|d| d.timestamp_millis());
    }
    None
}

pub(super) fn find_col(cols: &[String], candidates: &[&str]) -> Option<String> {
    for cand in candidates {
        if let Some(found) = cols.iter().find(|c| c.eq_ignore_ascii_case(cand)) {
            return Some(found.clone());
        }
    }
    None
}


impl WorkbuddyTelemetry {
    pub(super) fn load_product_config(&mut self, root: &Path) -> bool {
        let storage = root.join("storage");
        if !storage.is_dir() {
            return false;
        }
        let mut files: Vec<(u128, u64, PathBuf)> = Vec::new();
        collect_product_config_files(&storage, 0, &mut files);
        if files.is_empty() {
            return false;
        }
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

        let new_stamps: HashMap<PathBuf, (u64, u128)> = files
            .iter()
            .map(|(mt, len, p)| (p.clone(), (*len, *mt)))
            .collect();
        if self.has_scanned && new_stamps == self.config_stamps && !self.model_cfg.is_empty() {
            return false;
        }
        self.config_stamps = new_stamps;

        let mut next: HashMap<String, ModelConfigEntry> = HashMap::new();
        let mut primary_aliases: Vec<(String, ModelConfigEntry)> = Vec::new();
        let mut secondary_aliases: Vec<(String, ModelConfigEntry)> = Vec::new();

        for (_, _, path) in &files {
            let Ok(text) = fs::read_to_string(path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(models) = v
                .get("product-config-snapshot")
                .and_then(|s| s.get("data"))
                .and_then(|d| d.get("models"))
                .and_then(|m| m.as_array())
                .or_else(|| {
                    v.get("data")
                        .and_then(|d| d.get("models"))
                        .and_then(|m| m.as_array())
                })
                .or_else(|| v.get("models").and_then(|m| m.as_array()))
            else {
                continue;
            };

            for m in models {
                let id_str = m
                    .get("id")
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let model_id_str = m
                    .get("model_id")
                    .or_else(|| m.get("modelId"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let name_str = m
                    .get("name")
                    .or_else(|| m.get("displayName"))
                    .or_else(|| m.get("display_name"))
                    .and_then(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(primary_id) = id_str.or(model_id_str).or(name_str) else {
                    continue;
                };
                let display_name = name_str.unwrap_or(primary_id).to_string();
                let vendor = m
                    .get("vendor")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let nominal_multiplier = m.get("credits").and_then(parse_credit_value);
                let entry = ModelConfigEntry {
                    display_name,
                    vendor,
                    nominal_multiplier,
                };
                next.insert(primary_id.to_string(), entry.clone());

                for k in [id_str, model_id_str].into_iter().flatten() {
                    primary_aliases.push((k.to_string(), entry.clone()));
                }
                if let Some(n) = name_str {
                    secondary_aliases.push((n.to_string(), entry.clone()));
                }
                for field in ["alias", "aliases"] {
                    if let Some(av) = m.get(field) {
                        if let Some(s) = av.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            secondary_aliases.push((s.to_string(), entry.clone()));
                        } else if let Some(arr) = av.as_array() {
                            for item in arr {
                                if let Some(s) =
                                    item.as_str().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    secondary_aliases.push((s.to_string(), entry.clone()));
                                }
                            }
                        }
                    }
                }
            }
        }

        if next.is_empty() {
            return false;
        }
        let mut next_aliases: HashMap<String, ModelConfigEntry> = HashMap::new();
        // 按从旧到新顺序写入主字段，确保新配置文件覆盖旧配置文件同键；别名字段仅补缺不覆盖主键
        for (raw_key, entry) in primary_aliases {
            for variant in model_key_variants(&raw_key) {
                next_aliases.insert(variant, entry.clone());
            }
        }
        for (raw_key, entry) in secondary_aliases {
            for variant in model_key_variants(&raw_key) {
                next_aliases.entry(variant).or_insert_with(|| entry.clone());
            }
        }

        let changed = next != self.model_cfg || next_aliases != self.model_cfg_aliases;
        self.model_cfg = next;
        self.model_cfg_aliases = next_aliases;
        changed
    }

    pub(super) fn scan_jsonl_files(&mut self, root: &Path) -> bool {
        let projects = root.join("projects");
        if !projects.is_dir() {
            return false;
        }
        let mut raw_files: Vec<(PathBuf, Option<String>, u128)> = Vec::new();
        collect_project_jsonl_files(&projects, 0, None, &mut raw_files);
        let mut dedup: HashMap<String, (PathBuf, Option<String>, u128)> = HashMap::new();
        for (fp, top_dir, mtime) in raw_files {
            let key = fp
                .file_name()
                .and_then(|x| x.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            match dedup.get(&key) {
                Some((_, _, prev_mtime)) if *prev_mtime > mtime => {}
                Some((prev_fp, _, prev_mtime)) if *prev_mtime == mtime && prev_fp <= &fp => {}
                _ => {
                    dedup.insert(key, (fp, top_dir, mtime));
                }
            }
        }
        let mut files: Vec<(PathBuf, Option<String>)> = dedup
            .into_values()
            .map(|(fp, top_dir, _)| (fp, top_dir))
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let mut any_changed = false;
        for (fp, project_dir) in files {
            any_changed |= self.scan_one_jsonl(&fp, project_dir.as_deref());
        }
        any_changed
    }

    pub(super) fn scan_one_jsonl(&mut self, path: &Path, project_dir: Option<&str>) -> bool {
        let Ok(md) = fs::metadata(path) else {
            return false;
        };
        let len = md.len();
        let mut off = *self.file_offsets.get(path).unwrap_or(&0);
        let mut reset_occurred = false;
        if len < off {
            off = 0;
            reset_occurred = true;
        }
        if len == off {
            return false;
        }
        let Ok(mut f) = File::open(path) else {
            return false;
        };
        if f.seek(SeekFrom::Start(off)).is_err() {
            return false;
        }
        let mut buf = Vec::new();
        if f.read_to_end(&mut buf).is_err() {
            return false;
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
        consumed > 0 || reset_occurred
    }

    pub(super) fn process_event_value(&mut self, v: &Value, project_dir: Option<&str>) {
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
        let req_model_id = pd
            .and_then(|p| p.get("requestModelId"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let req_model_name = pd
            .and_then(|p| p.get("requestModelName"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let raw_pd_model = pd
            .and_then(|p| p.get("model"))
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let tier_hit = wb_route_tier_info(req_model_id, req_model_name);
        let model = if let Some((tier_id, _, _)) = tier_hit {
            tier_id
        } else {
            pd.and_then(|p| {
                p.get("model")
                    .or_else(|| p.get("requestModelName"))
                    .or_else(|| p.get("requestModelId"))
            })
            .and_then(|x| x.as_str())
            .unwrap_or("")
        };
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

        let req_tl = v
            .get("thoughtLevel")
            .or_else(|| v.get("thought_level"))
            .or_else(|| v.get("thinkingLevel"))
            .or_else(|| v.get("thinking_level"))
            .or_else(|| {
                pd.and_then(|p| {
                    p.get("thoughtLevel")
                        .or_else(|| p.get("thought_level"))
                        .or_else(|| p.get("thinkingLevel"))
                        .or_else(|| p.get("thinking_level"))
                })
            })
            .and_then(|x| x.as_str())
            .and_then(normalize_thought_level)
            .unwrap_or_default();

        let entry = self.requests.entry(req_id.to_string()).or_default();
        if entry.first_ts_ms == 0 || ts_ms < entry.first_ts_ms {
            entry.first_ts_ms = ts_ms;
        }
        if ts_ms > entry.last_ts_ms {
            entry.last_ts_ms = ts_ms;
        }
        if tier_hit.is_some() {
            entry.model = model.to_string();
            if let Some(rm) = normalize_routed_model_id(raw_pd_model) {
                entry.routed_model = Some(rm);
            }
        } else if is_wb_route_tier(&entry.model) {
            if entry.routed_model.is_none() {
                if let Some(rm) = normalize_routed_model_id(raw_pd_model) {
                    entry.routed_model = Some(rm);
                }
            }
        } else if !model.is_empty() {
            entry.model = model.to_string();
            entry.routed_model = None;
        }
        if !req_tl.is_empty() {
            entry.thought_level = req_tl.clone();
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
            if sm.thought_level.is_empty() && !req_tl.is_empty() {
                sm.thought_level = req_tl;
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

    pub(super) fn load_db(&mut self, root: &Path) -> bool {
        let db = root.join("workbuddy.db");
        if !db.is_file() {
            return false;
        }
        let wal = root.join("workbuddy.db-wal");
        let db_stamp = file_stamp(&db);
        let wal_stamp = file_stamp(&wal);
        if self.has_scanned && db_stamp == self.last_db_stamp && wal_stamp == self.last_wal_stamp {
            return false;
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(con) = rusqlite::Connection::open_with_flags(&db, flags) else {
            return false;
        };
        let _ = con.busy_timeout(std::time::Duration::from_millis(200));

        let prev_sessions = self.sessions.clone();
        let prev_credits = self.credits.clone();
        let prev_session_meta = self.session_meta.clone();
        let prev_interrupted = self.interrupted_sessions.clone();

        let sess_cols = table_columns(&con, "sessions");
        if !sess_cols.is_empty() {
            let id_col = find_col(&sess_cols, &["id", "session_id"]);
            let status_col = find_col(&sess_cols, &["status"]);
            let last_act_col = find_col(&sess_cols, &["last_activity_at"]);
            let updated_col = find_col(&sess_cols, &["updated_at"]);
            let deleted_col = find_col(&sess_cols, &["deleted_at"]);
            let model_col = find_col(&sess_cols, &["model"]);
            let title_col = find_col(&sess_cols, &["title", "name", "session_title", "summary"]);
            let custom_title_col = find_col(&sess_cols, &["custom_title"]);
            let ws_col = find_col(
                &sess_cols,
                &[
                    "cwd",
                    "workspace_path",
                    "project_path",
                    "working_dir",
                    "workspace",
                    "project_dir",
                    "folder_path",
                ],
            );
            let ctx_win_col = find_col(&sess_cols, &["context_window"]);
            let thought_col = find_col(&sess_cols, &["thought_level"]);
            let auto_col = find_col(&sess_cols, &["is_background_automation"]);

            let text_expr = |col: &Option<String>| -> String {
                col.as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
                    .unwrap_or_else(|| "''".to_string())
            };
            let int_expr = |col: &Option<String>| -> String {
                col.as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS INTEGER), 0)"))
                    .unwrap_or_else(|| "0".to_string())
            };

            let sessions_sql = format!(
                "SELECT {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM sessions",
                text_expr(&id_col),
                text_expr(&status_col),
                int_expr(&last_act_col),
                int_expr(&updated_col),
                int_expr(&deleted_col),
                text_expr(&model_col),
                text_expr(&title_col),
                text_expr(&custom_title_col),
                text_expr(&ws_col),
                int_expr(&ctx_win_col),
                text_expr(&thought_col),
                int_expr(&auto_col),
            );

            let mut sessions = Vec::new();
            if let Ok(mut stmt) = con.prepare(&sessions_sql) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((
                        SessionRow {
                            id: r.get::<_, String>(0)?,
                            status: r.get::<_, String>(1)?,
                            last_activity_ms: r.get::<_, i64>(2)?,
                            updated_ms: r.get::<_, i64>(3)?,
                            deleted_at: r.get::<_, i64>(4)?,
                            model: r.get::<_, String>(5)?,
                        },
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, String>(10)?,
                        r.get::<_, i64>(11)?,
                    ))
                }) {
                    for (row, raw_title, raw_custom_title, raw_ws, ctx_win, raw_tl, is_auto) in
                        rows.flatten()
                    {
                        let sid = row.id.trim().to_string();
                        if !sid.is_empty() {
                            let sm = self.session_meta.entry(sid).or_default();
                            let custom = clean_session_title(&raw_custom_title);
                            let base_title = clean_session_title(&raw_title);
                            let title = if !custom.is_empty() { custom } else { base_title };
                            if !title.is_empty() {
                                sm.title = title;
                            }
                            let ws = normalize_workspace_name(&raw_ws);
                            if !ws.is_empty() {
                                sm.workspace_name = ws;
                            }
                            if ctx_win > 0 {
                                sm.context_window = ctx_win as u64;
                            }
                            if let Some(tl) = normalize_thought_level(&raw_tl) {
                                sm.thought_level = tl;
                            } else if thought_col.is_some() {
                                sm.thought_level.clear();
                            }
                            if auto_col.is_some() {
                                sm.is_automation = is_auto != 0;
                            }
                            sm.status = row.status.trim().to_ascii_lowercase();
                            sm.last_ts_ms = sm
                                .last_ts_ms
                                .max(row.last_activity_ms.max(row.updated_ms));
                        }
                        sessions.push(row);
                    }
                }
            }
            if !sessions.is_empty() || self.sessions.is_empty() {
                self.sessions = sessions;
            }
        }

        let mut credits = HashMap::new();
        let usage_cols = table_columns(&con, "session_usage");
        if !usage_cols.is_empty() {
            let sid_col = find_col(&usage_cols, &["session_id", "sessionId"]);
            let credit_col = find_col(&usage_cols, &["credit_json"]);
            let upd_col = find_col(&usage_cols, &["updated_at"]);
            let used_col = find_col(&usage_cols, &["used"]);
            let size_col = find_col(&usage_cols, &["size"]);
            if let Some(sid_c) = sid_col {
                let credit_expr = credit_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
                    .unwrap_or_else(|| "''".to_string());
                let upd_expr = upd_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS INTEGER), 0)"))
                    .unwrap_or_else(|| "0".to_string());
                let used_expr = used_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS INTEGER), 0)"))
                    .unwrap_or_else(|| "0".to_string());
                let size_expr = size_col
                    .as_ref()
                    .map(|c| format!("COALESCE(CAST({c} AS INTEGER), 0)"))
                    .unwrap_or_else(|| "0".to_string());
                let usage_sql = format!(
                    "SELECT COALESCE(CAST({sid_c} AS TEXT), ''), {credit_expr}, {upd_expr}, {used_expr}, {size_expr} FROM session_usage"
                );
                if let Ok(mut stmt) = con.prepare(&usage_sql) {
                    if let Ok(rows) = stmt.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                        ))
                    }) {
                        for (sid, cj, upd, used_v, size_v) in rows.flatten() {
                            let sid_trim = sid.trim().to_string();
                            if !sid_trim.is_empty() && (used_col.is_some() || size_col.is_some()) {
                                let sm = self.session_meta.entry(sid_trim.clone()).or_default();
                                if used_col.is_some() {
                                    sm.context_used = used_v.max(0) as u64;
                                }
                                if size_col.is_some() {
                                    sm.context_size = size_v.max(0) as u64;
                                }
                            }
                            if cj.trim().is_empty() {
                                continue;
                            }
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
            }
        }
        self.credits = credits;

        self.interrupted_sessions.clear();
        let intr_cols = table_columns(&con, "session_turn_interruptions");
        if let Some(sid_c) = find_col(&intr_cols, &["session_id", "sessionId"]) {
            let ts_col = find_col(
                &intr_cols,
                &["created_at", "updated_at", "timestamp", "createdAt", "updatedAt"],
            );
            let ts_expr = ts_col
                .as_ref()
                .map(|c| format!("COALESCE(CAST({c} AS TEXT), '')"))
                .unwrap_or_else(|| "''".to_string());
            let intr_sql = format!(
                "SELECT COALESCE(CAST({sid_c} AS TEXT), ''), {ts_expr} FROM session_turn_interruptions"
            );
            if let Ok(mut stmt) = con.prepare(&intr_sql) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                }) {
                    for (sid, raw_ts) in rows.flatten() {
                        let s = sid.trim().to_string();
                        if s.is_empty() {
                            continue;
                        }
                        let ts_ms = parse_db_ts_ms(&raw_ts);
                        self.interrupted_sessions
                            .entry(s)
                            .and_modify(|cur| {
                                if let Some(t) = ts_ms {
                                    *cur = Some(cur.map_or(t, |prev| prev.max(t)));
                                }
                            })
                            .or_insert(ts_ms);
                    }
                }
            }
        }
        self.last_db_stamp = db_stamp;
        self.last_wal_stamp = wal_stamp;
        prev_sessions != self.sessions
            || prev_credits != self.credits
            || prev_session_meta != self.session_meta
            || prev_interrupted != self.interrupted_sessions
    }

}
