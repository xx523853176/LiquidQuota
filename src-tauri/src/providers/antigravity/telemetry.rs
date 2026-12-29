use super::*;
use crate::config::atomic_write_json;
use crate::models::UnifiedTurn;
use crate::pricing::{
    classify_model_pool, estimate_event_usd_with_pricing, load_pricing, save_pricing,
    PRICING_REFRESH_SECS,
};
use crate::providers::google_web::parse_any_ts;
use crate::turn_log;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

pub struct PendingPersistence {
    pending_db_turns: Vec<UnifiedTurn>,
    fallback_sync_events: bool,
    history_dirty: bool,
}

impl PendingPersistence {
    pub fn needs_flush(&self) -> bool {
        !self.pending_db_turns.is_empty() || self.fallback_sync_events || self.history_dirty
    }
}

pub(crate) fn resolve_antigravity_root() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".gemini").join("antigravity"))
}

pub(super) fn resolve_brain_dir() -> Option<PathBuf> {
    resolve_antigravity_root().map(|r| r.join("brain"))
}

pub(super) fn file_mtime_nanos(path: &Path) -> u128 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

pub(super) fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// 从父会话 `PLANNER_RESPONSE` 的 `tool_calls` 中提取所有 `invoke_subagent` 的 `args.Role`。
#[cfg(test)]
pub(super) fn extract_invoke_subagent_roles(line_slice: &[u8]) -> Vec<String> {
    if !line_slice
        .windows(b"invoke_subagent".len())
        .any(|w| w == b"invoke_subagent")
    {
        return Vec::new();
    }
    let Ok(val) = serde_json::from_slice::<Value>(line_slice) else {
        return Vec::new();
    };
    let calls = val
        .get("tool_calls")
        .or_else(|| val.get("toolCalls"))
        .and_then(|v| v.as_array());
    let Some(arr) = calls else {
        return Vec::new();
    };
    let mut roles = Vec::new();
    for item in arr {
        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name != "invoke_subagent" {
            continue;
        }
        let role_opt = item
            .get("args")
            .and_then(|a| a.get("Role").or_else(|| a.get("role")))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().trim_matches('"').trim())
            .filter(|s| !s.is_empty());
        if let Some(role) = role_opt {
            roles.push(role.to_string());
        }
    }
    roles
}

/// 轻量错误行分类（仅在内存中做大小写不敏感子串分类并立即丢弃原文，绝不存储或透出错误全文）
pub(super) fn classify_error_kind(line_slice: &[u8], ev_type: &str, is_generic_exit_err: bool) -> ErrorKind {
    if let Ok(val) = serde_json::from_slice::<Value>(line_slice) {
        for key in ["error", "message", "text", "content"] {
            if let Some(s) = val.get(key).and_then(extract_text_from_value) {
                let lower = s.to_ascii_lowercase();
                if lower.contains("429")
                    || lower.contains("rate limit")
                    || lower.contains("rate_limit")
                    || lower.contains("ratelimit")
                    || lower.contains("quota")
                    || lower.contains("resource_exhausted")
                    || lower.contains("capacity")
                {
                    return ErrorKind::RateLimited;
                }
                if lower.contains("cancel")
                    || lower.contains("abort")
                    || lower.contains("interrupted")
                    || lower.contains("user stopped")
                {
                    return ErrorKind::Aborted;
                }
                if lower.contains("stream")
                    || lower.contains("eof")
                    || lower.contains("broken pipe")
                    || lower.contains("reset by peer")
                    || lower.contains("chunked")
                {
                    return ErrorKind::StreamRetry;
                }
                if lower.contains("timeout")
                    || lower.contains("timed out")
                    || lower.contains("deadline")
                    || lower.contains("network")
                    || lower.contains("fetch failed")
                    || lower.contains("econn")
                    || lower.contains("dns")
                    || lower.contains("socket")
                    || lower.contains("connection")
                {
                    return ErrorKind::NetworkRetry;
                }
                if lower.contains("500")
                    || lower.contains("502")
                    || lower.contains("503")
                    || lower.contains("504")
                    || lower.contains("overloaded")
                    || lower.contains("unavailable")
                    || lower.contains("internal error")
                    || lower.contains("bad gateway")
                {
                    return ErrorKind::ServiceRetry;
                }
            }
        }
    }
    if ev_type == "GENERIC" || is_generic_exit_err {
        ErrorKind::ToolError
    } else {
        ErrorKind::GenericError
    }
}

/// 从父会话 `GENERIC` 输出中提取新创建的子代理 `conversationId`。
pub(super) fn extract_created_subagent_cid(line_slice: &[u8]) -> Option<String> {
    if !line_slice
        .windows(b"Created the following subagent:".len())
        .any(|w| w == b"Created the following subagent:")
    {
        return None;
    }
    let line_str = std::str::from_utf8(line_slice).ok()?;
    let idx = line_str.find("conversationId")?;
    let rest = &line_str[idx + "conversationId".len()..];
    for chunk in rest.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')) {
        if chunk.len() == 36
            && chunk.bytes().filter(|&b| b == b'-').count() == 4
            && chunk.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Some(chunk.to_string());
        }
    }
    None
}

/// 保守判定某条 `transcript.jsonl` 记录是否为系统上下文压缩标记（`CHECKPOINT` 压缩恢复或 `<CONTEXT_SUMMARY>`）。
/// 绝不保留任何正文内容，仅检查事件类型与文本前缀，避免把普通对话/回复中提及的字样误计为压缩。
pub(super) fn is_context_summary_compact_line(line_slice: &[u8]) -> bool {
    let has_keyword = line_slice
        .windows(b"CONTEXT_SUMMARY".len())
        .any(|w| w == b"CONTEXT_SUMMARY")
        || line_slice
            .windows(b"CHECKPOINT".len())
            .any(|w| w == b"CHECKPOINT");
    if !has_keyword {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<Value>(line_slice) else {
        return false;
    };
    let ev_type = val
        .get("type")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if ev_type.eq_ignore_ascii_case("CONTEXT_SUMMARY") {
        return true;
    }
    if ev_type.eq_ignore_ascii_case("PLANNER_RESPONSE")
        || ev_type.eq_ignore_ascii_case("TOOL_RESPONSE")
        || ev_type.eq_ignore_ascii_case("GENERIC_TOOL_CALL")
        || ev_type.eq_ignore_ascii_case("USER_INPUT")
    {
        return false;
    }
    let is_checkpoint = ev_type.eq_ignore_ascii_case("CHECKPOINT");
    let source = val
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    for key in ["content", "text", "message", "summary"] {
        if let Some(s) = val.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim_start();
            if trimmed.starts_with("<CONTEXT_SUMMARY>") {
                return true;
            }
            if is_checkpoint
                && (source.is_empty() || source.eq_ignore_ascii_case("SYSTEM"))
                && trimmed.starts_with("# Resuming from a compaction")
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn parse_workspace_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" || trimmed.eq_ignore_ascii_case("null") {
        return None;
    }
    let first_uri = if trimmed.starts_with('[') || trimmed.starts_with('"') {
        serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| match v {
                Value::Array(arr) => arr
                    .into_iter()
                    .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                    .find(|s| !s.is_empty()),
                Value::String(s) => {
                    let t = s.trim().to_string();
                    if t.is_empty() { None } else { Some(t) }
                }
                _ => None,
            })
            .unwrap_or_default()
    } else {
        trimmed
            .split([',', '\n', ';'])
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_string()
    };
    if first_uri.is_empty() {
        return None;
    }
    let decoded = percent_decode_utf8(&first_uri);
    let no_scheme = decoded
        .strip_prefix("file:///")
        .or_else(|| decoded.strip_prefix("file://"))
        .unwrap_or(decoded.as_str());
    let no_query = no_scheme.split(['?', '#']).next().unwrap_or(no_scheme);
    let seg = no_query
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())?;
    if seg.is_empty() || (seg.len() == 2 && seg.ends_with(':')) {
        return None;
    }
    Some(seg.to_string())
}

impl super::SummaryMetaCache {
    pub(super) fn new(ag_root: Option<PathBuf>) -> Self {
        Self {
            db_path: ag_root.map(|r| r.join("conversation_summaries.db")),
            last_mtime: None,
            blocked_col: None,
            rows: HashMap::new(),
            parents: HashMap::new(),
        }
    }

    pub(super) fn refresh_if_needed(&mut self) -> bool {
        let Some(ref db_path) = self.db_path else {
            return false;
        };
        if !db_path.is_file() {
            return false;
        }
        let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
        let cur_mtime = (file_mtime_nanos(db_path), file_mtime_nanos(&wal_path));
        if self.last_mtime == Some(cur_mtime) {
            return false;
        }

        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let Ok(conn) = Connection::open_with_flags(db_path, flags) else {
            return false;
        };
        let _ = conn.busy_timeout(Duration::from_millis(200));

        if self.blocked_col.is_none() {
            let mut found: Option<String> = None;
            if let Ok(mut pragma_stmt) = conn.prepare("PRAGMA table_info(conversation_summaries)") {
                if let Ok(mut cols) = pragma_stmt.query([]) {
                    while let Ok(Some(col_row)) = cols.next() {
                        if let Ok(col_name) = col_row.get::<_, String>(1) {
                            let trimmed = col_name.trim();
                            let lower = trimmed.to_ascii_lowercase();
                            if (lower.contains("wait")
                                || lower.contains("block")
                                || lower.contains("approval"))
                                && !trimmed.is_empty()
                                && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                            {
                                found = Some(trimmed.to_string());
                                break;
                            }
                        }
                    }
                }
            }
            self.blocked_col = Some(found);
        }

        let mut next_rows: HashMap<String, SummaryDbRow> = HashMap::new();
        let mut next_parents: HashMap<String, String> = HashMap::new();
        let mut queried_ok = false;

        let blocked_col_name = self.blocked_col.as_ref().and_then(|o| o.as_deref());
        let query_sql = if let Some(col) = blocked_col_name {
            format!(
                "SELECT conversation_id, title, workspace_uris, parent_conversation_id, nesting_depth, agent_name, not_fully_idle, \"{col}\" FROM conversation_summaries"
            )
        } else {
            "SELECT conversation_id, title, workspace_uris, parent_conversation_id, nesting_depth, agent_name, not_fully_idle FROM conversation_summaries".to_string()
        };

        if let Ok(mut stmt) = conn.prepare(&query_sql) {
            if let Ok(mut q_rows) = stmt.query([]) {
                queried_ok = true;
                while let Ok(Some(row)) = q_rows.next() {
                    let Ok(cid) = row.get::<_, String>(0) else {
                        continue;
                    };
                    let cid = cid.trim().to_string();
                    if cid.is_empty() {
                        continue;
                    }
                    let title = row
                        .get::<_, Option<String>>(1)
                        .ok()
                        .flatten()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let workspace_name = row
                        .get::<_, Option<String>>(2)
                        .ok()
                        .flatten()
                        .and_then(|w| parse_workspace_name(&w));
                    let parent_id = row
                        .get::<_, Option<String>>(3)
                        .ok()
                        .flatten()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty() && s != &cid);
                    let nesting_depth = match row.get_ref(4) {
                        Ok(ValueRef::Integer(i)) => i,
                        Ok(ValueRef::Real(f)) => f as i64,
                        Ok(ValueRef::Text(b)) => std::str::from_utf8(b)
                            .ok()
                            .and_then(|s| s.trim().parse::<i64>().ok())
                            .unwrap_or(0),
                        _ => 0,
                    };
                    let agent_name = row
                        .get::<_, Option<String>>(5)
                        .ok()
                        .flatten()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let not_fully_idle = match row.get_ref(6) {
                        Ok(ValueRef::Integer(i)) => i != 0,
                        Ok(ValueRef::Real(f)) => f != 0.0,
                        Ok(ValueRef::Text(b)) => {
                            let s = std::str::from_utf8(b).unwrap_or("").trim();
                            s == "1" || s.eq_ignore_ascii_case("true")
                        }
                        _ => false,
                    };
                    let is_blocked_for_user = if blocked_col_name.is_some() {
                        match row.get_ref(7) {
                            Ok(ValueRef::Integer(i)) => i != 0,
                            Ok(ValueRef::Real(f)) => f != 0.0,
                            Ok(ValueRef::Text(b)) => {
                                let lower = std::str::from_utf8(b)
                                    .unwrap_or("")
                                    .trim()
                                    .to_ascii_lowercase();
                                matches!(lower.as_str(), "1" | "true" | "yes")
                                    || lower.contains("wait")
                                    || lower.contains("block")
                                    || lower.contains("approv")
                            }
                            _ => false,
                        }
                    } else {
                        false
                    };
                    if let Some(ref pid) = parent_id {
                        next_parents.insert(cid.clone(), pid.clone());
                    }
                    next_rows.insert(
                        cid,
                        SummaryDbRow {
                            title,
                            workspace_name,
                            parent_id,
                            nesting_depth,
                            agent_name,
                            not_fully_idle,
                            is_blocked_for_user,
                        },
                    );
                }
            }
        }

        if let Ok(mut stmt) =
            conn.prepare("SELECT conversation_id, parent_id FROM conversation_parents")
        {
            if let Ok(mut p_rows) = stmt.query([]) {
                queried_ok = true;
                while let Ok(Some(row)) = p_rows.next() {
                    let Ok(cid) = row.get::<_, String>(0) else {
                        continue;
                    };
                    let Ok(pid) = row.get::<_, String>(1) else {
                        continue;
                    };
                    let cid = cid.trim().to_string();
                    let pid = pid.trim().to_string();
                    if !cid.is_empty() && !pid.is_empty() && cid != pid {
                        next_parents.entry(cid).or_insert(pid);
                    }
                }
            }
        }

        if queried_ok {
            self.last_mtime = Some(cur_mtime);
            self.rows = next_rows;
            self.parents = next_parents;
            true
        } else {
            false
        }
    }
}

pub(super) fn load_calib(data_dir: &Path) -> TelemetryCalib {
    let path = data_dir.join("telemetry_calib.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return TelemetryCalib::default();
    };
    serde_json::from_str::<TelemetryCalib>(&text).unwrap_or_default()
}

pub(super) fn load_history(data_dir: &Path) -> TelemetryHistory {
    let path = data_dir.join("telemetry_history.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return TelemetryHistory::default();
    };
    serde_json::from_str::<TelemetryHistory>(&text).unwrap_or_default()
}

pub(super) fn clean_first_user_title(raw: &str) -> String {
    let mut s = raw
        .replace("<USER_REQUEST>", " ")
        .replace("</USER_REQUEST>", " ");
    loop {
        let trimmed = s.trim_start();
        if trimmed.starts_with('<') {
            if let Some(end_idx) = trimmed.find('>') {
                if end_idx < 48 {
                    s = trimmed[(end_idx + 1)..].to_string();
                    continue;
                }
            }
        }
        break;
    }
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= 28 {
        collapsed
    } else {
        let mut out: String = chars.into_iter().take(27).collect();
        out.push('…');
        out
    }
}

pub(super) fn extract_text_from_value(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(t) = extract_text_from_value(item) {
                    return Some(t);
                }
            }
            None
        }
        Value::Object(map) => {
            for key in ["text", "content", "user_input", "message"] {
                if let Some(v) = map.get(key) {
                    if let Some(t) = extract_text_from_value(v) {
                        return Some(t);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// 仅在内存中提取首条用户消息前 28 字符作本地短标题，绝不写入任何持久化文件
pub(super) fn extract_first_user_title_mem(transcript_path: &Path) -> Option<String> {
    let file = File::open(transcript_path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    for _ in 0..80 {
        line.clear();
        let Ok(n) = reader.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let is_user_type = v
            .get("type")
            .and_then(|t| t.as_str())
            .map(|t| {
                let u = t.to_ascii_uppercase();
                u.contains("USER") || u == "HUMAN"
            })
            .unwrap_or(false)
            || v.get("role")
                .and_then(|r| r.as_str())
                .map(|r| r.eq_ignore_ascii_case("user"))
                .unwrap_or(false);
        if !is_user_type {
            continue;
        }
        for field in ["user_input", "content", "text", "message"] {
            if let Some(raw_txt) = v.get(field).and_then(extract_text_from_value) {
                let cleaned = clean_first_user_title(&raw_txt);
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

/// 仅从行中轻量提取子代理 conversationId（UUID），绝不保留任何正文内容
pub(super) fn extract_subagent_child_ids(line_str: &str, parent_id: &str) -> Vec<String> {
    let mut out = Vec::new();
    let needle = "conversationId";
    let mut pos = 0usize;
    while let Some(rel) = line_str[pos..].find(needle) {
        let after_kw = pos + rel + needle.len();
        pos = after_kw;
        let rest = &line_str[after_kw..];
        let mut idx = 0usize;
        let bytes = rest.as_bytes();
        // 跳过可选转义引号与冒号空白
        while idx < bytes.len()
            && idx < 16
            && matches!(bytes[idx], b'"' | b'\\' | b':' | b' ' | b'\t')
        {
            idx += 1;
        }
        let start = idx;
        while idx < bytes.len()
            && (bytes[idx].is_ascii_hexdigit() || bytes[idx] == b'-')
            && (idx - start) < 64
        {
            idx += 1;
        }
        if idx > start {
            let candidate = &rest[start..idx];
            if candidate.len() >= 16 && candidate.contains('-') && candidate != parent_id {
                out.push(candidate.to_string());
            }
        }
    }
    out
}

pub(super) fn memchr_contains_conv_id(haystack: &[u8]) -> bool {
    let needle = b"conversationId";
    haystack.windows(needle.len()).any(|w| w == needle)
}

pub(super) fn trim_line_bytes(raw: &[u8]) -> &[u8] {
    let mut end = raw.len();
    while end > 0 && (raw[end - 1] == b'\n' || raw[end - 1] == b'\r') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && raw[start].is_ascii_whitespace() {
        start += 1;
    }
    &raw[start..end]
}

impl super::LocalTelemetry {
    pub fn new(data_dir: &Path) -> Self {
        let history = load_history(data_dir);
        let child_to_parent = history.child_to_parent.clone();
        turn_log::prune_old(data_dir);
        let mut tel = Self {
            data_dir: data_dir.to_path_buf(),
            brain_dir: resolve_brain_dir(),
            file_offsets: HashMap::new(),
            file_scan_stamps: HashMap::new(),
            dir_last_checked: HashMap::new(),
            dir_last_file_mtime: HashMap::new(),
            last_brain_dir_mtime: 0,
            last_full_dir_scan: 0.0,
            events: Vec::new(),
            calib: load_calib(data_dir),
            history,
            pricing: load_pricing(data_dir),
            session_last_model: HashMap::new(),
            session_titles: HashMap::new(),
            session_runtime: HashMap::new(),
            child_to_parent,
            subagent_roles: HashMap::new(),
            subagent_types: HashMap::new(),
            session_last_hist_ts: HashMap::new(),
            summary_cache: SummaryMetaCache::new(resolve_antigravity_root()),
            cached_proc_probe: None,
        };
        tel.backfill_initial_pool_plans(data_dir);
        tel
    }

    #[cfg(test)]
    pub fn with_brain_dir(data_dir: &Path, brain_dir: Option<PathBuf>) -> Self {
        let history = load_history(data_dir);
        let child_to_parent = history.child_to_parent.clone();
        let mut tel = Self {
            data_dir: data_dir.to_path_buf(),
            brain_dir,
            file_offsets: HashMap::new(),
            file_scan_stamps: HashMap::new(),
            dir_last_checked: HashMap::new(),
            dir_last_file_mtime: HashMap::new(),
            last_brain_dir_mtime: 0,
            last_full_dir_scan: 0.0,
            events: Vec::new(),
            calib: load_calib(data_dir),
            history,
            pricing: load_pricing(data_dir),
            session_last_model: HashMap::new(),
            session_titles: HashMap::new(),
            session_runtime: HashMap::new(),
            child_to_parent,
            subagent_roles: HashMap::new(),
            subagent_types: HashMap::new(),
            session_last_hist_ts: HashMap::new(),
            summary_cache: SummaryMetaCache::default(),
            cached_proc_probe: None,
        };
        tel.backfill_initial_pool_plans(data_dir);
        tel
    }


    pub(super) fn sync_summary_db_into_state(
        &mut self,
        history_dirty: &mut bool,
    ) -> (bool, Vec<String>) {
        let mut hot_ids = Vec::new();
        if self.summary_cache.refresh_if_needed() {
            for (cid, pid) in &self.summary_cache.parents {
                let changed = self.child_to_parent.get(cid) != Some(pid);
                if changed {
                    self.child_to_parent.insert(cid.clone(), pid.clone());
                    self.history.child_to_parent.insert(cid.clone(), pid.clone());
                    *history_dirty = true;
                }
            }
            // 定向收集活跃（非空闲 / 阻塞等审批）会话 ID，供主循环即时纳入热目录缓存
            for (cid, row) in &self.summary_cache.rows {
                if row.not_fully_idle || row.is_blocked_for_user {
                    hot_ids.push(cid.clone());
                }
            }
            return (true, hot_ids);
        }
        (false, hot_ids)
    }

    pub fn pricing_needs_sync(&self) -> bool {
        if self.pricing.is_fallback || self.pricing.updated_at <= 0.0 || self.pricing.official_sources.len()<5 {
            return true;
        }
        if !self.pricing.prices.iter().any(|p| p.pool == "ag_gem") {
            return true;
        }
        (now_unix_secs() - self.pricing.updated_at) >= PRICING_REFRESH_SECS
    }

    pub fn get_pricing_info(&self) -> PricingCache {
        self.pricing.clone()
    }

    pub fn set_pricing(&mut self, pricing: PricingCache) {
        self.pricing = pricing;
        save_pricing(&self.data_dir, &self.pricing);
    }

    /// 检查是否存在终端类 pending 工具且 idle >= 3.0s，返回最早一条命令的发起时间戳。
    pub fn needs_proc_tree_probe(&self) -> Option<f64> {
        let now = now_unix_secs();
        let mut earliest: Option<f64> = None;
        for rt in self.session_runtime.values() {
            let last_act = rt.last_ts.max(rt.last_file_mtime);
            if last_act <= 0.0 || (now - last_act) > ZOMBIE_IDLE_SECS {
                continue;
            }
            let idle_secs = (now - last_act).max(0.0);
            if idle_secs < 3.0 {
                continue;
            }
            let has_pending = rt.last_event_type == "PLANNER_RESPONSE"
                || (rt.last_event_type == "GENERIC"
                    && rt.pending_tool_count > 0
                    && !rt.last_tool_names.is_empty());
            let is_cmd = has_pending
                && rt.last_tool_names.iter().any(|t| {
                    matches!(
                        t.as_str(),
                        "run_command" | "send_command_input" | "command_status"
                    )
                });
            if is_cmd || rt.bg_task_active {
                let ts = if rt.last_ts > 0.0 { rt.last_ts } else { last_act };
                earliest = Some(earliest.map_or(ts, |cur| cur.min(ts)));
            }
        }
        earliest
    }

    pub fn set_cached_proc_probe(
        &mut self,
        probed_at: f64,
        procs: Vec<proc_tree::ActiveCommandProc>,
    ) {
        self.cached_proc_probe = Some((probed_at, procs));
    }

    pub(super) fn active_cached_proc_probes(&self, now: f64) -> &[proc_tree::ActiveCommandProc] {
        let Some((ts, ref procs)) = self.cached_proc_probe else {
            return &[];
        };
        if (now - ts).abs() <= 2.5 {
            procs.as_slice()
        } else {
            &[]
        }
    }

    pub(super) fn accumulate_daily_record(
        &mut self,
        session_id: &str,
        ts: f64,
        pool: &str,
        model: &str,
        input_tokens: u64,
        cache_read_tokens: u64,
        output_tokens: u64,
        is_cache_drop: bool,
        equiv_usd: f64,
    ) {
        let date_ymd = unix_secs_to_ymd(ts);
        let key = (
            session_id.to_string(),
            date_ymd.clone(),
            pool.to_string(),
            model.to_string(),
        );
        let add_active_secs = if let Some(&prev_ts) = self.session_last_hist_ts.get(&key) {
            let dt = ts - prev_ts;
            if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                dt.round() as u64
            } else {
                0
            }
        } else {
            0
        };
        self.session_last_hist_ts.insert(key, ts);

        if let Some(rec) = self.history.daily_records.iter_mut().find(|r| {
            r.date_ymd == date_ymd
                && r.tool == "antigravity"
                && r.pool == pool
                && r.model == model
        }) {
            rec.input_tokens = rec.input_tokens.saturating_add(input_tokens);
            rec.cache_read_tokens = rec.cache_read_tokens.saturating_add(cache_read_tokens);
            rec.output_tokens = rec.output_tokens.saturating_add(output_tokens);
            rec.turns = rec.turns.saturating_add(1);
            rec.active_secs = rec.active_secs.saturating_add(add_active_secs);
            if is_cache_drop {
                rec.cache_drop_count = rec.cache_drop_count.saturating_add(1);
            }
            rec.equiv_usd += equiv_usd;
        } else {
            self.history.daily_records.push(DailyRecord {
                date_ymd,
                tool: "antigravity".to_string(),
                pool: pool.to_string(),
                model: model.to_string(),
                input_tokens,
                cache_read_tokens,
                output_tokens,
                turns: 1,
                active_secs: add_active_secs,
                cache_drop_count: if is_cache_drop { 1 } else { 0 },
                equiv_usd,
            });
        }
    }

    pub fn scan_incremental(&mut self) -> ScanDelta {
        let (delta, pending) = self.scan_incremental_in_memory();
        self.flush_persistence(pending);
        delta
    }

    pub fn scan_incremental_in_memory(&mut self) -> (ScanDelta, PendingPersistence) {
        let mut delta = ScanDelta::default();
        let now = now_unix_secs();
        let cutoff_14d = now - FOURTEEN_DAYS_SECS;
        self.events.retain(|ev| ev.ts >= cutoff_14d);

        let mut touched_set: HashSet<String> = HashSet::new();
        let mut history_dirty = false;
        let (summary_updated, hot_summary_ids) = self.sync_summary_db_into_state(&mut history_dirty);
        if summary_updated {
            delta.runtime_changed = true;
        }

        let Some(ref brain_dir) = self.brain_dir else {
            return (
                delta,
                PendingPersistence {
                    pending_db_turns: Vec::new(),
                    fallback_sync_events: false,
                    history_dirty,
                },
            );
        };
        let brain_dir_mtime = file_mtime_nanos(brain_dir);
        let brain_dir_changed = brain_dir_mtime != self.last_brain_dir_mtime;
        let need_full_read_dir =
            brain_dir_changed || self.dir_last_file_mtime.is_empty() || (now - self.last_full_dir_scan) >= 5.0;

        let mut candidate_dirs: Vec<(PathBuf, String)> = if need_full_read_dir {
            self.last_brain_dir_mtime = brain_dir_mtime;
            self.last_full_dir_scan = now;
            let Ok(entries) = fs::read_dir(brain_dir) else {
                return (
                    delta,
                    PendingPersistence {
                        pending_db_turns: Vec::new(),
                        fallback_sync_events: false,
                        history_dirty,
                    },
                );
            };
            entries
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    if !p.is_dir() {
                        return None;
                    }
                    let sid = e.file_name().to_string_lossy().to_string();
                    Some((p, sid))
                })
                .collect()
        } else {
            // 热文件直扫：仅 stat 24h 内有活动的已知会话目录，避免高频 read_dir 持锁
            self.dir_last_file_mtime
                .iter()
                .filter(|(_, &last_mtime)| (now - last_mtime) <= 86_400.0)
                .filter_map(|(p, _)| {
                    let sid = p.file_name()?.to_string_lossy().to_string();
                    Some((p.clone(), sid))
                })
                .collect()
        };

        // 定向发现新会话：若 conversation_summaries.db 报出活跃/阻塞会话尚未在热目录缓存中，
        // 立即定向加入本次扫描与热缓存，无需苦等 5s 全量 read_dir。
        if !hot_summary_ids.is_empty() && !need_full_read_dir {
            for cid in hot_summary_ids {
                let p = brain_dir.join(&cid);
                if !self.dir_last_file_mtime.contains_key(&p) && p.is_dir() {
                    self.dir_last_file_mtime.insert(p.clone(), now);
                    candidate_dirs.push((p, cid));
                }
            }
        }

        let mut pending_db_turns: Vec<UnifiedTurn> = Vec::new();

        for (session_dir, session_id) in candidate_dirs {
            // 冷热分层扫描：> 24h 的冷归档会话目录每 60s 才复查一次 stat；brain_dir 变动或热目录立即扫描
            if !brain_dir_changed && need_full_read_dir {
                if let (Some(&last_mtime), Some(&last_chk)) = (
                    self.dir_last_file_mtime.get(&session_dir),
                    self.dir_last_checked.get(&session_dir),
                ) {
                    if (now - last_mtime) > 86_400.0 && (now - last_chk) < 60.0 {
                        continue;
                    }
                }
            }
            self.dir_last_checked.insert(session_dir.clone(), now);

            let transcript_path = session_dir
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");

            let Ok(meta) = fs::metadata(&transcript_path) else {
                let dir_mtime_ts = fs::metadata(&session_dir)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(now);
                self.dir_last_file_mtime.insert(session_dir, dir_mtime_ts);
                continue;
            };
            if !meta.is_file() {
                continue;
            }

            let file_len = meta.len();
            let modified_dur = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            let mtime_nanos = modified_dur.map(|d| d.as_nanos()).unwrap_or(0);
            let file_mtime_ts = modified_dur.map(|d| d.as_secs_f64()).unwrap_or(now);
            self.dir_last_file_mtime
                .insert(session_dir, file_mtime_ts);

            if self.file_scan_stamps.get(&transcript_path).copied()
                == Some((file_len, mtime_nanos))
            {
                continue;
            }

            if !self.session_titles.contains_key(&session_id) {
                if let Some(title) = extract_first_user_title_mem(&transcript_path) {
                    self.session_titles.insert(session_id.clone(), title);
                }
            }

            let path_key = transcript_path.to_string_lossy().to_string();
            let mut mem_offset = self.file_offsets.get(&transcript_path).copied().unwrap_or(0);
            let mut hist_offset = self
                .history
                .processed_file_offsets
                .get(&path_key)
                .copied()
                .unwrap_or(0);

            if file_len == mem_offset {
                if let Some(rt) = self.session_runtime.get_mut(&session_id) {
                    if (file_mtime_ts - rt.last_file_mtime).abs() > f64::EPSILON {
                        rt.last_file_mtime = file_mtime_ts;
                        delta.runtime_changed = true;
                    }
                }
                self.file_scan_stamps
                    .insert(transcript_path, (file_len, mtime_nanos));
                continue;
            }
            if file_len < mem_offset {
                self.events.retain(|ev| ev.session_id != session_id);
                self.session_last_model.remove(&session_id);
                self.session_runtime.remove(&session_id);
                mem_offset = 0;
            }
            if file_len < hist_offset {
                hist_offset = 0;
            }

            let Ok(mut file) = File::open(&transcript_path) else {
                continue;
            };
            if file.seek(SeekFrom::Start(mem_offset)).is_err() {
                continue;
            }

            let mut reader = BufReader::new(file);
            let mut buf = Vec::with_capacity(4096);
            let mut consumed: u64 = 0;
            let mut file_runtime_updated = false;

            loop {
                buf.clear();
                let Ok(n) = reader.read_until(b'\n', &mut buf) else {
                    break;
                };
                if n == 0 {
                    break;
                }
                let ended_with_nl = buf.ends_with(b"\n");
                let line_slice = trim_line_bytes(&buf);

                if line_slice.is_empty() {
                    if ended_with_nl {
                        consumed += n as u64;
                        continue;
                    }
                    break;
                }

                let parsed = serde_json::from_slice::<RawTranscriptLine>(line_slice);
                if !ended_with_nl && parsed.is_err() {
                    break;
                }
                consumed += n as u64;
                let line_end_byte = mem_offset + consumed;

                if memchr_contains_conv_id(line_slice) {
                    if let Ok(line_str) = std::str::from_utf8(line_slice) {
                        for child_id in extract_subagent_child_ids(line_str, &session_id) {
                            if !self.child_to_parent.contains_key(&child_id) {
                                self.child_to_parent
                                    .insert(child_id.clone(), session_id.clone());
                                self.history
                                    .child_to_parent
                                    .insert(child_id, session_id.clone());
                                history_dirty = true;
                            }
                        }
                    }
                }

                let Ok(rec) = parsed else {
                    continue;
                };

                let input_tokens = rec.input_tokens.unwrap_or(0);
                let cache_read_tokens = rec.cache_read_tokens.unwrap_or(0);
                let output_tokens = rec.output_tokens.unwrap_or(0);
                let ts = rec
                    .created_at
                    .as_ref()
                    .and_then(parse_any_ts)
                    .unwrap_or(file_mtime_ts);

                let is_compact_ev = is_context_summary_compact_line(line_slice);
                if is_compact_ev {
                    let rt = self
                        .session_runtime
                        .entry(session_id.clone())
                        .or_default();
                    rt.compact_count = rt.compact_count.saturating_add(1);
                    if ts >= rt.last_compact_ts {
                        rt.last_compact_ts = ts;
                    }
                }

                if let Some(m) = rec
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
                {
                    self.session_last_model
                        .insert(session_id.clone(), m.to_string());
                }

                // 更新纯内存轻量运行时状态（绝不保留正文）
                {
                    let rt = self
                        .session_runtime
                        .entry(session_id.clone())
                        .or_default();
                    let ev_type = rec
                        .event_type
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("");
                    let ev_status = rec
                        .status
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("");

                    if let Some(p_ts) = rt.pending_planner_ts.take() {
                        if rt.pending_planner_out_tokens > 0 && ts >= p_ts {
                            let dt = (ts - p_ts).clamp(1.0, 180.0);
                            rt.last_output_tps =
                                Some(rt.pending_planner_out_tokens as f64 / dt);
                        }
                    }

                    if !ev_type.is_empty() {
                        rt.last_event_type = ev_type.to_string();
                    }
                    rt.last_status = ev_status.to_string();
                    rt.last_ts = ts;
                    rt.last_file_mtime = file_mtime_ts;

                    if ev_type == "GENERIC" {
                        if line_slice
                            .windows(36)
                            .any(|w| w == b"Tool is running as a background task")
                        {
                            rt.bg_task_active = true;
                        }
                    }
                    if line_slice
                        .windows(21)
                        .any(|w| w == b"finished with result:")
                    {
                        rt.bg_task_active = false;
                    }

                    if ev_type == "PLANNER_RESPONSE" {
                        let tc = rec.tool_calls;
                        rt.pending_tool_count = tc.names.len();
                        rt.last_tool_names = tc.names;
                        rt.last_tool_bypass_sandbox = tc.has_bypass;
                        rt.last_tool_hint = tc.hint;
                        for role in tc.subagent_roles {
                            rt.pending_subagent_roles.push_back(role);
                        }
                        for tn in tc.subagent_types {
                            rt.pending_subagent_types.push_back(tn);
                        }
                        if output_tokens > 0 {
                            rt.pending_planner_ts = Some(ts);
                            rt.pending_planner_out_tokens = output_tokens;
                        }
                    } else if ev_type == "GENERIC" {
                        rt.pending_tool_count = rt.pending_tool_count.saturating_sub(1);
                        if rt.pending_tool_count == 0 {
                            rt.last_tool_bypass_sandbox = false;
                            rt.last_tool_hint = None;
                        }
                        if let Some(created_cid) = extract_created_subagent_cid(line_slice) {
                            if let Some(role) = rt.pending_subagent_roles.pop_front() {
                                self.subagent_roles.insert(created_cid.clone(), role);
                            }
                            if let Some(tn) = rt.pending_subagent_types.pop_front() {
                                self.subagent_types.insert(created_cid, tn);
                            }
                        }
                    } else if ev_type == "USER_INPUT" {
                        rt.pending_tool_count = 0;
                        rt.last_tool_bypass_sandbox = false;
                        rt.last_tool_hint = None;
                    }

                    let is_status_err = ev_status.eq_ignore_ascii_case("ERROR");
                    let is_generic_exit_err = ev_type == "GENERIC" && rec.exit_code.is_some_and(|c| c != 0);
                    if is_status_err || is_generic_exit_err {
                        rt.error_streak = rt.error_streak.saturating_add(1);
                        rt.last_error_kind = Some(classify_error_kind(line_slice, ev_type, is_generic_exit_err));
                        rt.last_error_ts = ts;
                    } else if matches!(ev_type, "USER_INPUT" | "PLANNER_RESPONSE" | "GENERIC")
                        || ev_status.eq_ignore_ascii_case("DONE")
                    {
                        rt.error_streak = 0;
                        rt.last_error_kind = None;
                    }
                    file_runtime_updated = true;
                }

                if input_tokens == 0 && cache_read_tokens == 0 && output_tokens == 0 {
                    continue;
                }

                let model = rec
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
                    .map(ToString::to_string)
                    .or_else(|| self.session_last_model.get(&session_id).cloned())
                    .unwrap_or_else(|| "system-aux".to_string());
                let pool = classify_model_pool(&model).to_string();
                let is_cache_drop =
                    cache_read_tokens == 0 && input_tokens >= CACHE_DROP_INPUT_THRESHOLD;
                if is_cache_drop {
                    if let Some(rt) = self.session_runtime.get_mut(&session_id) {
                        if ts >= rt.last_cache_drop_ts {
                            rt.last_cache_drop_ts = ts;
                        }
                        rt.recent_cache_drop = (now - rt.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS;
                    }
                } else {
                    let hit_den = input_tokens.saturating_add(cache_read_tokens);
                    if hit_den > 0 && (cache_read_tokens as f64 / hit_den as f64) >= 0.60 {
                        if let Some(rt) = self.session_runtime.get_mut(&session_id) {
                            if rt.last_cache_drop_ts > 0.0 && ts >= rt.last_cache_drop_ts {
                                rt.last_cache_drop_ts = 0.0;
                                rt.recent_cache_drop = false;
                            }
                        }
                    }
                }
                let equiv_usd = estimate_event_usd_with_pricing(
                    self.pricing.at(ts),
                    &model,
                    input_tokens,
                    cache_read_tokens,
                    output_tokens,
                );

                if line_end_byte > hist_offset {
                    self.accumulate_daily_record(
                        &session_id,
                        ts,
                        &pool,
                        &model,
                        input_tokens,
                        cache_read_tokens,
                        output_tokens,
                        is_cache_drop,
                        equiv_usd,
                    );
                    hist_offset = line_end_byte;
                    history_dirty = true;

                    delta.new_turns = delta.new_turns.saturating_add(1);
                    if ts > delta.latest_ts {
                        delta.latest_ts = ts;
                    }
                    if is_cache_drop {
                        delta.had_cache_drop = true;
                    }
                    touched_set.insert(pool.clone());
                } else if ts >= cutoff_14d {
                    let key = (
                        session_id.clone(),
                        unix_secs_to_ymd(ts),
                        pool.clone(),
                        model.clone(),
                    );
                    self.session_last_hist_ts.insert(key, ts);
                }

                let (sess_title, sess_ws) = self
                    .summary_cache
                    .rows
                    .get(&session_id)
                    .map(|r| (r.title.clone(), r.workspace_name.clone()))
                    .unwrap_or((None, None));
                let session_title = sess_title
                    .or_else(|| self.session_titles.get(&session_id).cloned())
                    .unwrap_or_default();
                let workspace_name = sess_ws.unwrap_or_default();
                pending_db_turns.push(UnifiedTurn {
                    ts,
                    source: "antigravity".to_string(),
                    pool: pool.clone(),
                    session_id: session_id.clone(),
                    session_title,
                    workspace_name,
                    model_id: model.clone(),
                    display_name: format_model_display_name(&model),
                    input_tokens,
                    cache_read_tokens,
                    output_tokens,
                    credits: None,
                    steps: 1,
                    nominal_multiplier: None,
                    routed_model: None,
                });

                if ts >= cutoff_14d {
                    self.events.push(TokenEvent {
                        ts,
                        model,
                        pool,
                        input_tokens,
                        cache_read_tokens,
                        output_tokens,
                        session_id: session_id.clone(),
                        is_cache_drop,
                    });
                }
            }

            if let Some(rt) = self.session_runtime.get_mut(&session_id) {
                if let Some(p_ts) = rt.pending_planner_ts {
                    if rt.pending_planner_out_tokens > 0 && file_mtime_ts >= p_ts {
                        let dt = (file_mtime_ts - p_ts).clamp(1.0, 180.0);
                        rt.last_output_tps = Some(rt.pending_planner_out_tokens as f64 / dt);
                    }
                }
                rt.recent_cache_drop = rt.last_cache_drop_ts > 0.0
                    && (now - rt.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS;
            }
            if file_runtime_updated {
                delta.runtime_changed = true;
            }

            let final_mem_offset = mem_offset + consumed;
            self.file_offsets.insert(transcript_path.clone(), final_mem_offset);
            self.file_scan_stamps
                .insert(transcript_path, (file_len, mtime_nanos));
            if hist_offset > self
                .history
                .processed_file_offsets
                .get(&path_key)
                .copied()
                .unwrap_or(0)
            {
                self.history
                    .processed_file_offsets
                    .insert(path_key, hist_offset);
                history_dirty = true;
            }
        }

        let fallback_sync_events = pending_db_turns.is_empty()
            && !self.events.is_empty()
            && !turn_log::turns_db_path(&self.data_dir).is_file();

        let mut touched: Vec<String> = touched_set.into_iter().collect();
        touched.sort();
        delta.touched_pools = touched;
        (
            delta,
            PendingPersistence {
                pending_db_turns,
                fallback_sync_events,
                history_dirty,
            },
        )
    }

    /// 严格按原有安全顺序落盘：先写 `turns.db`，再原子写 `telemetry_history.json`。
    pub fn flush_persistence(&mut self, pending: PendingPersistence) {
        if !pending.pending_db_turns.is_empty() {
            turn_log::upsert_unified_turns(&self.data_dir, &pending.pending_db_turns);
        } else if pending.fallback_sync_events {
            self.sync_events_to_turns_db();
        }

        if pending.history_dirty {
            let _ = atomic_write_json(&self.data_dir.join("telemetry_history.json"), &self.history);
        }
    }

    pub fn sync_events_to_turns_db(&self) {
        if self.events.is_empty() {
            return;
        }
        let batch: Vec<UnifiedTurn> = self
            .events
            .iter()
            .map(|ev| {
                let (sess_title, sess_ws) = self
                    .summary_cache
                    .rows
                    .get(&ev.session_id)
                    .map(|r| (r.title.clone(), r.workspace_name.clone()))
                    .unwrap_or((None, None));
                let session_title = sess_title
                    .or_else(|| self.session_titles.get(&ev.session_id).cloned())
                    .unwrap_or_default();
                let workspace_name = sess_ws.unwrap_or_default();
                UnifiedTurn {
                    ts: ev.ts,
                    source: "antigravity".to_string(),
                    pool: ev.pool.clone(),
                    session_id: ev.session_id.clone(),
                    session_title,
                    workspace_name,
                    model_id: ev.model.clone(),
                    display_name: format_model_display_name(&ev.model),
                    input_tokens: ev.input_tokens,
                    cache_read_tokens: ev.cache_read_tokens,
                    output_tokens: ev.output_tokens,
                    credits: None,
                    steps: 1,
                    nominal_multiplier: None,
                    routed_model: None,
                }
            })
            .collect();
        turn_log::upsert_unified_turns(&self.data_dir, &batch);
    }
}
