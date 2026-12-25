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
use std::sync::Mutex as StdMutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::analytics::{
    compute_wb_empirical_multipliers_normalized, compute_wb_k_dispersion_pct,
    estimate_weighted_composite_per_m, fit_three_rates_with_prior, median_f64, RawCalibObs,
    ThreeRateFit,
};
use crate::models::UnifiedTurn;
use crate::pricing::{
    builtin_fallback_pricing, load_pricing, lookup_model_rates, PricingCache,
};
use crate::turn_log;
use chrono::{Local, TimeZone};

#[derive(Clone, Debug, Default, PartialEq)]
struct ReqMeta {
    model: String,
    routed_model: Option<String>,
    thought_level: String,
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

#[derive(Clone, Debug, Default, PartialEq)]
struct SessionMeta {
    title: String,
    workspace_name: String,
    context_window: u64,
    context_used: u64,
    context_size: u64,
    thought_level: String,
    is_automation: bool,
    status: String,
    last_ts_ms: i64,
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct WbSessionMetaOut {
    pub title: String,
    pub workspace_name: String,
    pub context_used: u64,
    pub context_limit: u64,
    pub thought_level: String,
    pub interrupted: bool,
    pub is_automation: bool,
    pub status: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct CreditEntry {
    credits: f64,
    updated_ms: i64,
    session_id: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct ModelConfigEntry {
    display_name: String,
    vendor: String,
    nominal_multiplier: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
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
    pub display_r_squared: Option<f64>,
    pub fit_confidence: String,
    pub fit_samples: u32,
    pub fit_mode: String,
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
    pub routed_model: Option<String>,
    pub missing_detail: bool,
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
    pub display_r_squared: f64,
    pub sample_count: u32,
    pub total_credits: f64,
    pub api_equiv_usd: f64,
    pub usd_per_credit: Option<f64>,
    pub nominal_multiplier: Option<f64>,
    pub low_sample: bool,
    pub rate_quality: String,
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
    pub k_dispersion_pct: Option<f64>,
    pub session_meta_map: HashMap<String, WbSessionMetaOut>,
}

pub struct WorkbuddyTelemetry {
    root: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    requests: HashMap<String, ReqMeta>,
    file_offsets: HashMap<PathBuf, u64>,
    credits: HashMap<String, CreditEntry>,
    sessions: Vec<SessionRow>,
    session_meta: HashMap<String, SessionMeta>,
    interrupted_sessions: HashMap<String, Option<i64>>,
    model_cfg: HashMap<String, ModelConfigEntry>,
    model_cfg_aliases: HashMap<String, ModelConfigEntry>,
    config_stamps: HashMap<PathBuf, (u64, u128)>,
    last_db_stamp: (u64, u128),
    last_wal_stamp: (u64, u128),
    has_scanned: bool,
    persisted_wb_sigs: HashMap<String, String>,
    persisted_wb_nominals: HashMap<String, Option<f64>>,
    persisted_wb_models: HashMap<String, String>,
    updated_at: f64,
    cached_summary: StdMutex<Option<WorkbuddySummary>>,
}

fn normalize_thought_level(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("default") {
        None
    } else {
        Some(t.to_string())
    }
}

fn wb_route_tier_info(
    req_model_id: &str,
    req_model_name: &str,
) -> Option<(&'static str, &'static str, f64)> {
    for candidate in [req_model_id.trim(), req_model_name.trim()] {
        if candidate.is_empty() {
            continue;
        }
        if candidate.eq_ignore_ascii_case("deep-model") || candidate == "极致" {
            return Some(("deep-model", "极致", 1.0));
        }
        if candidate.eq_ignore_ascii_case("balanced-model") || candidate == "均衡" {
            return Some(("balanced-model", "均衡", 0.5));
        }
        if candidate.eq_ignore_ascii_case("fast-model") || candidate == "快速" {
            return Some(("fast-model", "快速", 0.15));
        }
    }
    None
}

fn is_wb_route_tier(model_id: &str) -> bool {
    let base = base_model_id(model_id);
    wb_route_tier_info(base, base).is_some()
}

fn normalize_routed_model_id(raw: &str) -> Option<String> {
    let base = base_model_id(raw).trim();
    if base.is_empty() || is_wb_route_tier(base) {
        return None;
    }
    let low = base.to_ascii_lowercase();
    let stripped = strip_common_model_prefix(&low).unwrap_or(low.as_str()).trim();
    if stripped.is_empty() || is_wb_route_tier(stripped) {
        None
    } else {
        Some(stripped.to_string())
    }
}

fn base_model_id(model: &str) -> &str {
    model.split("::").next().unwrap_or(model)
}

fn wb_record_sig(
    ts: f64,
    sid: &str,
    model: &str,
    credits: f64,
    pi: u64,
    ch: u64,
    po: u64,
    st: u32,
    rm: &str,
) -> String {
    format!(
        "{}|{}|{}|{:.4}|{}|{}|{}|{}|{}",
        (ts * 1000.0).round() as i64,
        sid,
        model,
        credits,
        pi,
        ch,
        po,
        st,
        rm
    )
}

fn load_persisted_wb_state(
    data_dir: &Path,
) -> (
    HashMap<String, String>,
    HashMap<String, Option<f64>>,
    HashMap<String, String>,
) {
    let latest = turn_log::load_wb_latest(data_dir);
    let mut sigs = HashMap::with_capacity(latest.len());
    let mut nominals = HashMap::with_capacity(latest.len());
    let mut models = HashMap::with_capacity(latest.len());
    for (rid, r) in latest {
        sigs.insert(
            rid.clone(),
            wb_record_sig(
                r.ts,
                &r.sid,
                &r.m,
                r.cr,
                r.pi,
                r.ch,
                r.po,
                r.st,
                r.rm.as_deref().unwrap_or(""),
            ),
        );
        nominals.insert(rid.clone(), r.k);
        models.insert(rid, r.m);
    }
    (sigs, nominals, models)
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

fn select_recent_window<T: Clone>(
    rows: &[(f64, String, T)],
    today_ymd: &str,
    now_secs: f64,
) -> Vec<T> {
    let today_obs: Vec<T> = rows
        .iter()
        .filter(|(_, y, _)| y == today_ymd)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if today_obs.len() >= 8 {
        return today_obs;
    }
    let w7: Vec<T> = rows
        .iter()
        .filter(|(t, _, _)| *t >= now_secs - 7.0 * 86_400.0)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if w7.len() >= 8 {
        return w7;
    }
    let w30: Vec<T> = rows
        .iter()
        .filter(|(t, _, _)| *t >= now_secs - 30.0 * 86_400.0)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if w30.len() >= 8 {
        return w30;
    }
    rows.iter()
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn parse_credit_multiplier(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let t = s
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, 'x' | 'X' | '*' | '×'))
        .trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_credit_value(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x >= 0.0),
        Value::String(s) => parse_credit_multiplier(s),
        _ => None,
    }
}

fn file_stamp(path: &Path) -> (u64, u128) {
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

fn strip_common_model_prefix(lower: &str) -> Option<&str> {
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

fn model_key_variants(raw: &str) -> Vec<String> {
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

fn is_skipped_project_dir(name: &str) -> bool {
    if name.starts_with('.') {
        return true;
    }
    matches!(
        name.to_ascii_lowercase().as_str(),
        "backup" | "backups" | "archive" | "tmp" | "temp" | "node_modules"
    )
}

fn collect_project_jsonl_files(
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

fn collect_product_config_files(dir: &Path, depth: usize, out: &mut Vec<(u128, u64, PathBuf)>) {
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

fn table_columns(con: &rusqlite::Connection, table: &str) -> Vec<String> {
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

fn parse_db_ts_ms(raw: &str) -> Option<i64> {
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

fn find_col(cols: &[String], candidates: &[&str]) -> Option<String> {
    for cand in candidates {
        if let Some(found) = cols.iter().find(|c| c.eq_ignore_ascii_case(cand)) {
            return Some(found.clone());
        }
    }
    None
}

impl WorkbuddyTelemetry {
    pub fn new(data_dir: &Path) -> Self {
        let root = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join(".workbuddy"))
            .filter(|p| p.is_dir());
        let (persisted_wb_sigs, persisted_wb_nominals, persisted_wb_models) =
            load_persisted_wb_state(data_dir);
        Self {
            root,
            data_dir: Some(data_dir.to_path_buf()),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            interrupted_sessions: HashMap::new(),
            model_cfg: HashMap::new(),
            model_cfg_aliases: HashMap::new(),
            config_stamps: HashMap::new(),
            last_db_stamp: (0, 0),
            last_wal_stamp: (0, 0),
            has_scanned: false,
            persisted_wb_sigs,
            persisted_wb_nominals,
            persisted_wb_models,
            updated_at: 0.0,
            cached_summary: StdMutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        let exists = root.is_dir();
        let data_dir = root.join("_data");
        let (persisted_wb_sigs, persisted_wb_nominals, persisted_wb_models) =
            load_persisted_wb_state(&data_dir);
        Self {
            root: if exists { Some(root) } else { None },
            data_dir: Some(data_dir),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            interrupted_sessions: HashMap::new(),
            model_cfg: HashMap::new(),
            model_cfg_aliases: HashMap::new(),
            config_stamps: HashMap::new(),
            last_db_stamp: (0, 0),
            last_wal_stamp: (0, 0),
            has_scanned: false,
            persisted_wb_sigs,
            persisted_wb_nominals,
            persisted_wb_models,
            updated_at: 0.0,
            cached_summary: StdMutex::new(None),
        }
    }

    fn lookup_model_cfg(&self, raw_base: &str) -> Option<&ModelConfigEntry> {
        if let Some(cfg) = self.model_cfg.get(raw_base) {
            return Some(cfg);
        }
        let trimmed = raw_base.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cfg) = self.model_cfg.get(trimmed) {
            return Some(cfg);
        }
        for key in model_key_variants(trimmed) {
            if let Some(cfg) = self.model_cfg_aliases.get(&key) {
                return Some(cfg);
            }
        }
        None
    }

    fn resolve_base_model_meta(&self, base: &str) -> (String, String, Option<f64>) {
        let tier_info = wb_route_tier_info(base, base);
        let cfg = self.lookup_model_cfg(base);
        let base_display = if base.eq_ignore_ascii_case("unknown") {
            "云端同步 (缺明细)".to_string()
        } else {
            tier_info
                .map(|(_, name, _)| name.to_string())
                .or_else(|| cfg.map(|c| c.display_name.clone()))
                .unwrap_or_else(|| base.to_string())
        };
        let nominal_multiplier = cfg
            .and_then(|c| c.nominal_multiplier)
            .or_else(|| tier_info.map(|(_, _, mult)| mult));
        let vendor = if tier_info.is_some() {
            "WorkBuddy 路由".to_string()
        } else {
            cfg.map(|c| c.vendor.clone()).unwrap_or_default()
        };
        (base_display, vendor, nominal_multiplier)
    }

    fn resolve_model_dim(
        &self,
        raw_model: &str,
        req_thought_level: Option<&str>,
        session_thought_level: Option<&str>,
    ) -> (String, String, Option<f64>, String) {
        let base = base_model_id(raw_model);
        let inline_level = raw_model
            .split_once("::")
            .and_then(|(_, lvl)| normalize_thought_level(lvl));
        let level = if is_wb_route_tier(base) {
            None
        } else {
            req_thought_level
                .and_then(normalize_thought_level)
                .or_else(|| session_thought_level.and_then(normalize_thought_level))
                .or(inline_level)
        };
        let (base_display, vendor, nominal_multiplier) = self.resolve_base_model_meta(base);
        if let Some(lvl) = level {
            (
                format!("{base}::{lvl}"),
                format!("{base_display} ({lvl})"),
                nominal_multiplier,
                vendor,
            )
        } else {
            (
                base.to_string(),
                base_display,
                nominal_multiplier,
                vendor,
            )
        }
    }

    fn resolve_model_display(&self, model_key: &str) -> (String, String, Option<f64>) {
        let (base, lvl_opt) = match model_key.split_once("::") {
            Some((b, l)) => (b, normalize_thought_level(l)),
            None => (model_key, None),
        };
        let (base_display, vendor, nominal_multiplier) = self.resolve_base_model_meta(base);
        let display_name = match lvl_opt {
            Some(lvl) => format!("{base_display} ({lvl})"),
            None => base_display,
        };
        (display_name, vendor, nominal_multiplier)
    }

    /// 增量扫描本机文件与数据库。只读、不写回。
    pub fn scan(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let first_scan = !self.has_scanned;
        let mut changed = first_scan;
        changed |= self.load_product_config(&root);
        changed |= self.scan_jsonl_files(&root);
        changed |= self.load_db(&root);

        if !changed {
            let now_ms = (unix_now_secs() * 1000.0) as i64;
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                if !cached.active_session_ids.is_empty() || cached.latest_status == "working" {
                    let expired = self.requests.iter().any(|(rid, req)| {
                        !req.terminal
                            && !self.credits.contains_key(rid)
                            && req.last_ts_ms > 0
                            && now_ms - req.last_ts_ms >= 25_000
                            && cached
                                .active_session_ids
                                .iter()
                                .any(|s| s == req.session_id.trim())
                    });
                    if expired {
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.persist_wb_records();
            self.updated_at = unix_now_secs();
            if let Ok(mut g) = self.cached_summary.lock() {
                *g = None;
            }
        } else if self.updated_at <= 0.0 {
            self.updated_at = unix_now_secs();
        }
        self.has_scanned = true;
    }

    fn build_session_model_map(&self) -> HashMap<&str, &str> {
        let mut map = HashMap::new();
        for s in &self.sessions {
            let sid = s.id.trim();
            let model = s.model.trim();
            if !sid.is_empty() && !model.is_empty() {
                map.insert(sid, model);
            }
        }
        map
    }

    /// 把已产生积分消耗的请求批量幂等写入 `turns.db`（同请求内容变化时才更新）。
    fn persist_wb_records(&mut self) {
        let Some(data_dir) = self.data_dir.clone() else {
            return;
        };
        let session_model_map = self.build_session_model_map();
        let mut batch: Vec<(String, UnifiedTurn)> = Vec::new();
        let mut next_meta: Vec<(String, String, Option<f64>, String)> = Vec::new();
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
            let sm = self.session_meta.get(&sid);
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(sid.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let (model, display_name, live_k, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let k = match self.persisted_wb_nominals.get(rid) {
                Some(Some(old_k))
                    if self
                        .persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false) =>
                {
                    Some(*old_k)
                }
                _ => live_k,
            };
            let pi = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let ch = meta.map(|m| m.cache_hit_tokens).unwrap_or(0);
            let po = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let st = meta.map(|m| m.steps).unwrap_or(0);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
            let sig = wb_record_sig(
                ts,
                &sid,
                &model,
                ce.credits,
                pi,
                ch,
                po,
                st,
                routed_model.as_deref().unwrap_or(""),
            );
            if self.persisted_wb_sigs.get(rid).map(|old| old == &sig).unwrap_or(false) {
                continue;
            }
            let hit = ch.min(pi);
            let session_title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();
            batch.push((
                rid.clone(),
                UnifiedTurn {
                    ts,
                    source: "workbuddy".to_string(),
                    pool: "workbuddy".to_string(),
                    session_id: sid,
                    session_title,
                    workspace_name,
                    model_id: model.clone(),
                    display_name,
                    input_tokens: pi.saturating_sub(hit),
                    cache_read_tokens: hit,
                    output_tokens: po,
                    credits: Some(ce.credits),
                    steps: st,
                    nominal_multiplier: k,
                    routed_model,
                },
            ));
            next_meta.push((rid.clone(), sig, k, model));
        }
        if !batch.is_empty() {
            turn_log::upsert_wb_turns_with_ids(&data_dir, &batch);
            for (rid, sig, k, model) in next_meta {
                self.persisted_wb_sigs.insert(rid.clone(), sig);
                self.persisted_wb_nominals.insert(rid.clone(), k);
                self.persisted_wb_models.insert(rid, model);
            }
        }
    }

    fn load_product_config(&mut self, root: &Path) -> bool {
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

    fn scan_jsonl_files(&mut self, root: &Path) -> bool {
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

    fn scan_one_jsonl(&mut self, path: &Path, project_dir: Option<&str>) -> bool {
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

    fn load_db(&mut self, root: &Path) -> bool {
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

    pub fn summary(&self) -> WorkbuddySummary {
        {
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                return cached.clone();
            }
        }
        let built = self.compute_summary();
        if let Ok(mut guard) = self.cached_summary.lock() {
            *guard = Some(built.clone());
        }
        built
    }

    fn compute_summary(&self) -> WorkbuddySummary {
        let now_secs = unix_now_secs();
        let today_ymd = Local::now().format("%Y-%m-%d").to_string();
        // (credits, requests, prompt_tokens, cache_hit_tokens, completion_tokens, steps)
        let mut models_acc: HashMap<String, (f64, u32, u64, u64, u64, u32)> = HashMap::new();
        let mut model_obs_acc: HashMap<String, Vec<(f64, String, (RawCalibObs, Option<f64>))>> =
            HashMap::new();
        let mut daily_obs_acc: HashMap<(String, String), Vec<(RawCalibObs, Option<f64>)>> =
            HashMap::new();
        let mut daily_nominals_acc: HashMap<(String, String), Vec<f64>> = HashMap::new();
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
        let session_model_map = self.build_session_model_map();

        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(session_id.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let sm = self.session_meta.get(&session_id);
            let (model, display_name, nominal_multiplier, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let persisted_snap = self
                .persisted_wb_nominals
                .get(rid)
                .copied()
                .flatten()
                .filter(|_| {
                    self.persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false)
                });
            let turn_nominal = persisted_snap.or(nominal_multiplier);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let completion_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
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
                    ts,
                };
                model_obs_acc
                    .entry(model.clone())
                    .or_default()
                    .push((ts, ymd.clone(), (obs.clone(), persisted_snap)));
                if !ymd.is_empty() {
                    daily_obs_acc
                        .entry((ymd.clone(), model.clone()))
                        .or_default()
                        .push((obs, persisted_snap));
                    if let Some(k_val) = turn_nominal.filter(|k| k.is_finite()) {
                        daily_nominals_acc
                            .entry((ymd.clone(), model.clone()))
                            .or_default()
                            .push(k_val);
                    }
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
                nominal_multiplier: turn_nominal,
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
                nominal_multiplier: turn_nominal,
                credits: round2(ce.credits),
                prompt_tokens,
                cache_hit_tokens,
                completion_tokens,
                total_tokens: prompt_tokens.saturating_add(completion_tokens),
                cache_hit_pct: hit_pct,
                steps,
                api_equiv_usd: 0.0,
                routed_model,
                missing_detail: meta.is_none()
                    || (prompt_tokens == 0 && completion_tokens == 0 && ce.credits > 0.0),
            });
        }

        let pricing = self
            .data_dir
            .as_deref()
            .map(load_pricing)
            .unwrap_or_else(builtin_fallback_pricing);
        struct ModelFitEntry {
            display_fit: ThreeRateFit,
            norm_comp: f64,
            display_nom: Option<f64>,
            is_normalized: bool,
        }
        let mut model_fits: HashMap<String, ModelFitEntry> = HashMap::new();
        for (model, mut rows) in model_obs_acc {
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let prior = lookup_model_rates(&pricing, base_model_id(&model));
            let snap_rows: Vec<(f64, String, (RawCalibObs, f64))> = rows
                .iter()
                .filter_map(|(ts, y, (o, nom))| {
                    nom.filter(|r| r.is_finite() && *r > 0.0)
                        .map(|r| (*ts, y.clone(), (o.clone(), r)))
                })
                .collect();
            if !snap_rows.is_empty() {
                let chosen_snaps = select_recent_window(&snap_rows, &today_ymd, now_secs);
                if let Some((_, latest_snap_nom)) = chosen_snaps.first() {
                    let latest_snap_nom = *latest_snap_nom;
                    let q_obs: Vec<RawCalibObs> = chosen_snaps
                        .iter()
                        .map(|(o, r_j)| RawCalibObs {
                            d_in: o.d_in,
                            d_cr: o.d_cr,
                            d_out: o.d_out,
                            d_pct: o.d_pct / r_j,
                            ts: o.ts,
                        })
                        .collect();
                    if let Some(q_fit) = fit_three_rates_with_prior(&q_obs, prior) {
                        let norm_comp = q_fit.composite_per_m;
                        let mut display_fit = q_fit;
                        display_fit.in_per_m *= latest_snap_nom;
                        display_fit.cache_per_m *= latest_snap_nom;
                        display_fit.out_per_m *= latest_snap_nom;
                        display_fit.composite_per_m *= latest_snap_nom;
                        model_fits.insert(
                            model,
                            ModelFitEntry {
                                display_fit,
                                norm_comp,
                                display_nom: Some(latest_snap_nom),
                                is_normalized: true,
                            },
                        );
                    }
                }
            } else {
                let legacy_rows: Vec<(f64, String, RawCalibObs)> =
                    rows.into_iter().map(|(ts, y, (o, _))| (ts, y, o)).collect();
                let chosen_obs = select_recent_window(&legacy_rows, &today_ymd, now_secs);
                if let Some(fit) = fit_three_rates_with_prior(&chosen_obs, prior) {
                    let norm_comp = fit.composite_per_m;
                    let display_nom = self
                        .lookup_model_cfg(base_model_id(&model))
                        .and_then(|c| c.nominal_multiplier);
                    model_fits.insert(
                        model,
                        ModelFitEntry {
                            display_fit: fit,
                            norm_comp,
                            display_nom,
                            is_normalized: false,
                        },
                    );
                }
            }
        }

        let mult_items: Vec<(String, f64, Option<f64>, f64, u32, bool)> = models_acc
            .keys()
            .filter_map(|model| {
                if is_wb_route_tier(model) {
                    return None;
                }
                let entry = model_fits.get(model)?;
                Some((
                    model.clone(),
                    entry.norm_comp,
                    entry.display_nom,
                    entry.display_fit.r_squared,
                    entry.display_fit.sample_count,
                    entry.is_normalized,
                ))
            })
            .collect();
        let (empirical_base_credits_per_m, mult_map) =
            compute_wb_empirical_multipliers_normalized(&mult_items);
        let k_dispersion_pct = compute_wb_k_dispersion_pct(&mult_map).map(round2);

        let mut models: Vec<WbModelStat> = models_acc
            .into_iter()
            .map(|(model, (credits, requests, prompt, hit, comp, steps))| {
                let (display_name, vendor, nominal_multiplier) = self.resolve_model_display(&model);
                let hit_pct = if prompt > 0 {
                    round2(hit as f64 / prompt as f64 * 100.0)
                } else {
                    0.0
                };
                let fit = model_fits.get(&model).map(|e| &e.display_fit);
                let mult_entry = mult_map.get(&model);
                WbModelStat {
                    display_name,
                    vendor,
                    nominal_multiplier,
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
                    in_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.in_per_m)),
                    cache_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.cache_per_m)),
                    out_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.out_per_m)),
                    composite_per_m: fit.map(|f| round4(f.composite_per_m)),
                    est_multiplier: mult_entry.map(|(m, _)| round4(*m)),
                    multiplier_dev_pct: mult_entry.and_then(|(_, d)| d.map(round2)),
                    r_squared: fit.map(|f| round4(f.r_squared)),
                    display_r_squared: fit.map(|f| round4(f.display_r_squared)),
                    fit_confidence: fit.map(|f| f.confidence.clone()).unwrap_or_default(),
                    fit_samples: fit.map(|f| f.sample_count).unwrap_or(0),
                    fit_mode: fit.map(|f| f.fit_mode.clone()).unwrap_or_default(),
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
            .filter_map(|((date_ymd, model), obs_pairs)| {
                if let Some(ref min_ymd) = min_daily_ymd {
                    if &date_ymd < min_ymd {
                        return None;
                    }
                }
                let sample_count = obs_pairs.len() as u32;
                let prior = lookup_model_rates(&pricing, base_model_id(&model));
                let obs_vec: Vec<RawCalibObs> = obs_pairs.iter().map(|(o, _)| o.clone()).collect();
                let snap_vals: Vec<f64> = obs_pairs
                    .iter()
                    .filter_map(|(_, snap)| snap.filter(|r| r.is_finite() && *r > 0.0))
                    .collect();
                let day_snap_q: Vec<RawCalibObs> = obs_pairs
                    .iter()
                    .filter_map(|(o, snap)| {
                        snap.filter(|r| r.is_finite() && *r > 0.0)
                            .map(|r| RawCalibObs {
                                d_in: o.d_in,
                                d_cr: o.d_cr,
                                d_out: o.d_out,
                                d_pct: o.d_pct / r,
                                ts: o.ts,
                            })
                    })
                    .collect();
                let day_nominal = daily_nominals_acc
                    .get(&(date_ymd.clone(), model.clone()))
                    .and_then(|vals| {
                        let mut copy: Vec<f64> =
                            vals.iter().copied().filter(|v| v.is_finite()).collect();
                        median_f64(&mut copy)
                    });
                let all_have_snap = day_snap_q.len() == obs_pairs.len();
                let snap_dn = day_nominal.filter(|dn| dn.is_finite() && *dn > 0.0);
                let is_single_regime = all_have_snap
                    && snap_vals
                        .first()
                        .map(|first| snap_vals.iter().all(|v| (v - first).abs() <= 1e-9))
                        .unwrap_or(false);

                let (comp_opt, r2, disp_r2) = if obs_pairs.len() >= 6 {
                    if all_have_snap {
                        if let (Some(dn), Some(f)) =
                            (snap_dn, fit_three_rates_with_prior(&day_snap_q, prior))
                        {
                            (Some(f.composite_per_m * dn), f.r_squared, f.display_r_squared)
                        } else {
                            (None, 0.0, 0.0)
                        }
                    } else if let Some(f) = fit_three_rates_with_prior(&obs_vec, prior) {
                        (Some(f.composite_per_m), f.r_squared, f.display_r_squared)
                    } else {
                        (None, 0.0, 0.0)
                    }
                } else {
                    (None, 0.0, 0.0)
                };
                let composite_per_m = match comp_opt {
                    Some(c) if c.is_finite() && c > 0.0 => c,
                    _ => {
                        let fallback_day_est = || -> Option<f64> {
                            if all_have_snap {
                                if let Some(dn) = snap_dn {
                                    return estimate_weighted_composite_per_m(&day_snap_q, prior)
                                        .map(|q| q * dn);
                                }
                            }
                            estimate_weighted_composite_per_m(&obs_vec, prior)
                        };
                        if all_have_snap && !is_single_regime {
                            match fallback_day_est() {
                                Some(v) => v,
                                None => return None,
                            }
                        } else {
                            let sum_cr: f64 = obs_vec.iter().map(|o| o.d_pct).sum();
                            let sum_in: f64 = obs_vec.iter().map(|o| o.d_in).sum();
                            let sum_hit: f64 = obs_vec.iter().map(|o| o.d_cr).sum();
                            let sum_out: f64 = obs_vec.iter().map(|o| o.d_out).sum();
                            if let Some(gf) = model_fits
                                .get(&model)
                                .map(|e| &e.display_fit)
                                .filter(|gf| gf.three_rate_reliable && gf.composite_per_m > 0.0)
                            {
                                let expected = (sum_in * gf.in_per_m
                                    + sum_hit * gf.cache_per_m
                                    + sum_out * gf.out_per_m)
                                    / 1_000_000.0;
                                if expected > 0.0 {
                                    gf.composite_per_m * (sum_cr / expected)
                                } else {
                                    match fallback_day_est() {
                                        Some(v) => v,
                                        None => return None,
                                    }
                                }
                            } else {
                                match fallback_day_est() {
                                    Some(v) => v,
                                    None => return None,
                                }
                            }
                        }
                    }
                };
                if !composite_per_m.is_finite() || composite_per_m <= 0.0 {
                    return None;
                }
                let (display_name, _, _) = self.resolve_model_display(&model);
                let total_credits: f64 = obs_vec.iter().map(|o| o.d_pct).sum();
                let api_equiv_usd: f64 =
                    if let Some((in_r, cr_r, out_r)) = prior {
                        obs_vec
                            .iter()
                            .map(|o| {
                                (o.d_in.max(0.0) * in_r
                                    + o.d_cr.max(0.0) * cr_r
                                    + o.d_out.max(0.0) * out_r)
                                    / 1_000_000.0
                            })
                            .sum()
                    } else {
                        0.0
                    };
                let usd_per_credit = if total_credits > 1e-9 && api_equiv_usd > 0.0 {
                    Some(round4(api_equiv_usd / total_credits))
                } else {
                    None
                };
                let rate_quality = if sample_count >= 6 && disp_r2 > 0.0 {
                    "measured".to_string()
                } else if (3..6).contains(&sample_count) {
                    "prior".to_string()
                } else {
                    "fallback".to_string()
                };
                let low_sample = rate_quality != "measured";
                Some(WbDailyModelRate {
                    date_ymd,
                    model,
                    display_name,
                    composite_per_m: round4(composite_per_m),
                    r_squared: round4(r2),
                    display_r_squared: round4(disp_r2),
                    sample_count,
                    total_credits: round2(total_credits),
                    api_equiv_usd: round4(api_equiv_usd),
                    usd_per_credit,
                    nominal_multiplier: day_nominal,
                    low_sample,
                    rate_quality,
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
                name: "体验版".to_string(),
                credits: 500.0,
            },
            WbTierPreset {
                name: "标准版".to_string(),
                credits: 4000.0,
            },
            WbTierPreset {
                name: "高级版".to_string(),
                credits: 9000.0,
            },
            WbTierPreset {
                name: "旗舰版".to_string(),
                credits: 50000.0,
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
        let mut active_session_ids: Vec<String> = active_set.iter().cloned().collect();
        active_session_ids.sort();
        let session_states: HashMap<String, String> = active_session_ids
            .iter()
            .map(|id| (id.clone(), "working".to_string()))
            .collect();

        let (latest_status, raw_latest_model, latest_sid) = if working_sessions > 0 {
            (
                "working".to_string(),
                latest_session.map(|s| s.model.clone()).unwrap_or_default(),
                latest_session.map(|s| s.id.trim().to_string()).unwrap_or_default(),
            )
        } else if let Some((rid, req)) = latest_request_entry {
            let db_allows = db_session_status
                .get(req.session_id.trim())
                .map(|st| st == "working")
                .unwrap_or(true);
            let m = if req.model.is_empty() {
                latest_session.map(|s| s.model.clone()).unwrap_or_default()
            } else {
                req.model.clone()
            };
            let sid = if req.session_id.is_empty() {
                latest_session.map(|s| s.id.trim().to_string()).unwrap_or_default()
            } else {
                req.session_id.trim().to_string()
            };
            if !req.terminal
                && !self.credits.contains_key(rid)
                && now_ms - req.last_ts_ms < 25_000
                && db_allows
            {
                ("working".to_string(), m, sid)
            } else {
                ("completed".to_string(), m, sid)
            }
        } else if let Some(s) = latest_session {
            (s.status.to_lowercase(), s.model.clone(), s.id.trim().to_string())
        } else {
            (String::new(), String::new(), String::new())
        };
        let (latest_model, latest_model_name, _, _) = if raw_latest_model.is_empty() {
            (String::new(), String::new(), None, String::new())
        } else {
            let tl = self
                .session_meta
                .get(&latest_sid)
                .map(|sm| sm.thought_level.as_str());
            self.resolve_model_dim(&raw_latest_model, None, tl)
        };

        let deleted_ids: HashSet<&str> = self
            .sessions
            .iter()
            .filter(|s| s.deleted_at > 0)
            .map(|s| s.id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let mut latest_req_by_sid: HashMap<&str, (&str, i64)> = HashMap::new();
        for (rid, req) in &self.requests {
            let sid = req.session_id.trim();
            if sid.is_empty() {
                continue;
            }
            latest_req_by_sid
                .entry(sid)
                .and_modify(|cur| {
                    if req.last_ts_ms >= cur.1 {
                        *cur = (rid.as_str(), req.last_ts_ms);
                    }
                })
                .or_insert((rid.as_str(), req.last_ts_ms));
        }
        let mut session_last_ts_map: HashMap<&str, i64> = HashMap::new();
        for s in &live_sessions {
            let sid_t = s.id.trim();
            if !sid_t.is_empty() {
                let ts = s.last_activity_ms.max(s.updated_ms);
                session_last_ts_map
                    .entry(sid_t)
                    .and_modify(|cur| *cur = (*cur).max(ts))
                    .or_insert(ts);
            }
        }
        let is_session_interrupted = |sid_t: &str, status: &str, sess_last_ts: i64| -> bool {
            let Some(&latest_intr_opt) = self.interrupted_sessions.get(sid_t) else {
                return false;
            };
            if active_set.contains(sid_t) || status.eq_ignore_ascii_case("working") {
                return false;
            }
            if !status.eq_ignore_ascii_case("completed") {
                return true;
            }
            let Some(intr_ms) = latest_intr_opt else {
                return false;
            };
            if intr_ms < sess_last_ts {
                return false;
            }
            let latest_req_billed = latest_req_by_sid
                .get(sid_t)
                .map(|(rid, _)| self.credits.contains_key(*rid))
                .unwrap_or(false);
            !latest_req_billed
        };

        let mut session_meta_map: HashMap<String, WbSessionMetaOut> = HashMap::new();
        for (sid, sm) in &self.session_meta {
            let sid_t = sid.trim();
            if sid_t.is_empty() || deleted_ids.contains(sid_t) {
                continue;
            }
            let context_limit = if sm.context_size > 0 {
                sm.context_size
            } else {
                sm.context_window
            };
            let sess_last_ts = session_last_ts_map
                .get(sid_t)
                .copied()
                .unwrap_or(sm.last_ts_ms)
                .max(sm.last_ts_ms);
            session_meta_map.insert(
                sid_t.to_string(),
                WbSessionMetaOut {
                    title: sm.title.clone(),
                    workspace_name: sm.workspace_name.clone(),
                    context_used: sm.context_used,
                    context_limit,
                    thought_level: sm.thought_level.clone(),
                    interrupted: is_session_interrupted(sid_t, &sm.status, sess_last_ts),
                    is_automation: sm.is_automation,
                    status: sm.status.clone(),
                },
            );
        }
        for s in &live_sessions {
            let sid_t = s.id.trim();
            if sid_t.is_empty() {
                continue;
            }
            let st = s.status.trim().to_ascii_lowercase();
            let sess_last_ts = s.last_activity_ms.max(s.updated_ms);
            session_meta_map
                .entry(sid_t.to_string())
                .or_insert_with(|| WbSessionMetaOut {
                    interrupted: is_session_interrupted(sid_t, &st, sess_last_ts),
                    status: st,
                    ..Default::default()
                });
        }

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
            k_dispersion_pct,
            session_meta_map,
        }
    }

    fn signature_of(s: &WorkbuddySummary) -> String {
        format!(
            "{}:{}:{}:{}:{}:{:?}:{:?}",
            s.total_requests,
            s.total_credits,
            s.today_credits,
            s.working_sessions,
            s.latest_status,
            s.active_session_ids,
            s.models
                .iter()
                .map(|m| (m.model.clone(), m.requests, m.credits))
                .collect::<Vec<_>>()
        )
    }

    pub fn known_models_for_pricing(&self) -> Vec<(String, String, bool)> {
        let mut seen: HashMap<String, (String, bool)> = HashMap::new();
        for (model_id, cfg) in &self.model_cfg {
            let is_free = cfg.nominal_multiplier.map(|m| m <= 0.0).unwrap_or(false);
            let disp = if cfg.display_name.trim().is_empty() {
                model_id.clone()
            } else {
                cfg.display_name.clone()
            };
            seen.insert(model_id.clone(), (disp, is_free));
        }
        for req in self.requests.values() {
            if req.model.trim().is_empty() || seen.contains_key(&req.model) {
                continue;
            }
            let (disp, _, nom) = self.resolve_model_display(&req.model);
            let is_free = nom.map(|m| m <= 0.0).unwrap_or(false);
            seen.insert(req.model.clone(), (disp, is_free));
        }
        seen.into_iter()
            .map(|(id, (disp, is_free))| (id, disp, is_free))
            .collect()
    }

    pub fn invalidate_cache(&self) {
        if let Ok(mut guard) = self.cached_summary.lock() {
            *guard = None;
        }
    }

    pub fn signature(&self) -> String {
        {
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                return Self::signature_of(cached);
            }
        }
        let s = self.summary();
        Self::signature_of(&s)
    }

    #[allow(dead_code)]
    pub fn to_unified_turns(&self) -> Vec<UnifiedTurn> {
        let session_model_map = self.build_session_model_map();
        let mut out = Vec::with_capacity(self.credits.len());
        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let input_tokens = prompt_tokens.saturating_sub(cache_hit_tokens);
            let output_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(session_id.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let sm = self.session_meta.get(&session_id);
            let (model, display_name, nominal_multiplier, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let persisted_snap = self
                .persisted_wb_nominals
                .get(rid)
                .copied()
                .flatten()
                .filter(|_| {
                    self.persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false)
                });
            let turn_nominal = persisted_snap.or(nominal_multiplier);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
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
                nominal_multiplier: turn_nominal,
                routed_model,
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
        let base = base_model_id(&m.model);
        let rates = *rates_cache
            .entry(base.to_string())
            .or_insert_with(|| lookup_model_rates(pricing, base));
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
        let price_key = r
            .routed_model
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&r.model);
        let base = base_model_id(price_key);
        let rates = *rates_cache
            .entry(base.to_string())
            .or_insert_with(|| lookup_model_rates(pricing, base));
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
        assert_eq!(parse_credit_multiplier("0x"), Some(0.0));
        assert_eq!(parse_credit_multiplier("1.5x"), Some(1.5));
        assert_eq!(parse_credit_multiplier("x2"), Some(2.0));
        assert_eq!(parse_credit_multiplier("0"), Some(0.0));
        assert_eq!(parse_credit_multiplier("*0.25"), Some(0.25));
        assert_eq!(parse_credit_multiplier("2.5*"), Some(2.5));
        assert_eq!(parse_credit_multiplier(""), None);
        assert_eq!(parse_credit_multiplier("abc"), None);
        assert_eq!(parse_credit_value(&serde_json::json!(0)), Some(0.0));
        assert_eq!(parse_credit_value(&serde_json::json!(1.5)), Some(1.5));
        assert_eq!(parse_credit_value(&serde_json::json!("0x")), Some(0.0));
        assert_eq!(parse_credit_value(&serde_json::json!("1.5x")), Some(1.5));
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
        assert_eq!(s.tier_presets.len(), 4);
        assert_eq!(s.tier_presets[0].name, "体验版");
        assert!((s.tier_presets[0].credits - 500.0).abs() < 1e-6);
        assert_eq!(s.tier_presets[3].name, "旗舰版");
        assert!((s.tier_presets[3].credits - 50000.0).abs() < 1e-6);
        // daily_model_rates 包含 model-flash（跨零点运行单测时可能分落两天，按总样本数断言）, model-mid, model-solo
        let flash_total: u32 = s
            .daily_model_rates
            .iter()
            .filter(|d| d.model == "model-flash")
            .map(|d| d.sample_count)
            .sum();
        assert_eq!(flash_total, 8);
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

    #[test]
    fn reads_db_treasure_fields_and_splits_thought_level_models() {
        let root = std::env::temp_dir().join(format!("wb_tel_treasure_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // sess-high: thought_level = high, custom_title 优先于 title, interrupted = true, automation = true
        // sess-none: thought_level = none -> 不拆分后缀
        // sess-collinear: 6 条固定步长共线样本，验证 fit_mode == "composite_only" 且三项单价为 None
        let mut jsonl = String::new();
        let mut credit_col = serde_json::Map::new();
        for i in 0..6_i64 {
            let rid = format!("r-col-{i}");
            credit_col.insert(rid.clone(), serde_json::json!(1.0));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-collinear","providerData":{{"conversationRequestId":"{}","model":"claude-sonnet-4","thoughtLevel":"high","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                now_ms - 60_000 + i * 5_000,
                rid,
                20_000 + (i % 3) * 10_000,
                15_000 + (i % 3) * 5_000,
                500 + (i % 2) * 200
            ));
            jsonl.push('\n');
        }
        jsonl.push_str(&format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-none","providerData":{{"conversationRequestId":"r-none","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000,"prompt_cache_hit_tokens":800,"completion_tokens":100}}}}}}"#,
            now_ms - 5_000
        ));
        jsonl.push('\n');
        write_file(&root.join("projects").join("ws").join("treasure.jsonl"), &jsonl);

        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[{"id":"claude-sonnet-4","name":"Claude Sonnet 4","vendor":"ant","credits":"x1.00"}]}}}"#,
        );

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    status TEXT,
                    last_activity_at INTEGER,
                    updated_at INTEGER,
                    deleted_at INTEGER,
                    model TEXT,
                    title TEXT,
                    custom_title TEXT,
                    cwd TEXT,
                    context_window INTEGER,
                    thought_level TEXT,
                    is_background_automation INTEGER
                 );
                 CREATE TABLE session_usage (
                    session_id TEXT PRIMARY KEY,
                    updated_at INTEGER,
                    credit_json TEXT,
                    used INTEGER,
                    size INTEGER
                 );
                 CREATE TABLE session_turn_interruptions (
                    id INTEGER PRIMARY KEY,
                    session_id TEXT
                 );",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-collinear','completed',?1,?1,0,'claude-sonnet-4','旧标题','自定义置顶标题','D:\\\\AI\\\\plugin\\\\my_proj',200000,'high',1)",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-none','completed',?1,?1,0,'claude-sonnet-4','默认思考会话','','D:\\\\AI\\\\plugin\\\\other_proj',128000,'none',0)",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-collinear',?1,?2,45000,200000)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_col).to_string()],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-none',?1,?2,12000,0)",
                rusqlite::params![now_ms, r#"{"r-none":0.5}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id) VALUES ('sess-collinear')",
                [],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let mut s = tel.summary();

        let pricing = crate::pricing::PricingCache {
            prices: vec![crate::pricing::ModelPriceEntry {
                model_key: "claude-sonnet-4".to_string(),
                display_name: "Claude Sonnet 4".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.0,
                cache_read_per_m: 0.3,
                output_per_m: 15.0,
                max_input_tokens: None,
            }],
            ..Default::default()
        };
        apply_pricing(&mut s, &pricing);

        // thought_level 拆分：claude-sonnet-4::high 与 claude-sonnet-4 各自独立统计，且均能匹配公开单价与标称倍率
        let m_high = s.models.iter().find(|m| m.model == "claude-sonnet-4::high").unwrap();
        assert_eq!(m_high.display_name, "Claude Sonnet 4 (high)");
        assert_eq!(m_high.nominal_multiplier, Some(1.0));
        assert_eq!(m_high.requests, 6);
        assert!(m_high.api_equiv_usd > 0.0);
        assert_eq!(m_high.fit_mode, "prior_ratio");
        assert!(m_high.in_per_m.unwrap_or(0.0) > 0.0);
        assert!(m_high.cache_per_m.unwrap_or(-1.0) >= 0.0);
        assert!(m_high.out_per_m.unwrap_or(0.0) > 0.0);
        assert!(m_high.display_r_squared.unwrap_or(0.0) > 0.5);
        assert!(m_high.composite_per_m.is_some());

        let m_none = s.models.iter().find(|m| m.model == "claude-sonnet-4").unwrap();
        assert_eq!(m_none.display_name, "Claude Sonnet 4");
        assert_eq!(m_none.nominal_multiplier, Some(1.0));
        assert_eq!(m_none.requests, 1);
        assert!(m_none.api_equiv_usd > 0.0);

        // session_meta_map 校验：custom_title 优先、used/size、context_window 回退、thought_level、interrupted、is_automation
        let sm_col = s.session_meta_map.get("sess-collinear").unwrap();
        assert_eq!(sm_col.title, "自定义置顶标题");
        assert_eq!(sm_col.workspace_name, "my_proj");
        assert_eq!(sm_col.context_used, 45_000);
        assert_eq!(sm_col.context_limit, 200_000);
        assert_eq!(sm_col.thought_level, "high");
        assert!(!sm_col.interrupted); // 表无时间戳列且已 completed，绝不误标已中断
        assert!(sm_col.is_automation);
        assert_eq!(sm_col.status, "completed");

        let sm_none = s.session_meta_map.get("sess-none").unwrap();
        assert_eq!(sm_none.title, "默认思考会话");
        assert_eq!(sm_none.workspace_name, "other_proj");
        assert_eq!(sm_none.context_used, 12_000);
        assert_eq!(sm_none.context_limit, 128_000); // size=0 时回退至 sessions.context_window
        assert_eq!(sm_none.thought_level, "");
        assert!(!sm_none.interrupted);
        assert!(!sm_none.is_automation);

        // turns.db 中写入的 model_id 也已按 thought_level 拆分
        let db_turns = turn_log::query_unified_turns(&root.join("_data"), None, Some("workbuddy"));
        assert_eq!(db_turns.len(), 7);
        assert_eq!(
            db_turns.iter().filter(|t| t.model_id == "claude-sonnet-4::high").count(),
            6
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wb_interrupted_flag_ignores_recovered_completed_sessions() {
        let root = std::env::temp_dir().join(format!("wb_tel_intr_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-billed-done","providerData":{{"conversationRequestId":"r-billed-done","model":"m1"}}}}"#,
                now_ms - 5_000
            ),
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-unbilled-intr","providerData":{{"conversationRequestId":"r-unbilled-intr","model":"m1"}}}}"#,
                now_ms - 40_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("intr.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);
                 CREATE TABLE session_turn_interruptions (id INTEGER PRIMARY KEY, session_id TEXT, created_at INTEGER);",
            )
            .unwrap();
            // 1) 历史上中断过（created_at < last_activity_at），后来恢复并 completed -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-hist-recovered','completed',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-hist-recovered', ?1)",
                [now_ms - 60_000],
            )
            .unwrap();
            // 2) 中断时间戳 >= session.updated_at，但 completed 且最新请求已正常落入 credits -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-billed-done','completed',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-billed-done', ?1)",
                [now_ms - 5_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-billed-done',?1,?2)",
                rusqlite::params![now_ms - 4_000, r#"{"r-billed-done":0.8}"#],
            )
            .unwrap();
            // 3) 中断时间戳 >= session.updated_at，completed 但最新请求未落入 credits -> true
            con.execute(
                "INSERT INTO sessions VALUES ('s-unbilled-intr','completed',?1,?1,0,'m1')",
                [now_ms - 30_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-unbilled-intr', ?1)",
                [now_ms - 20_000],
            )
            .unwrap();
            // 4) 非 working 且非 completed -> true
            con.execute(
                "INSERT INTO sessions VALUES ('s-status-intr','interrupted',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-status-intr', ?1)",
                [now_ms - 50_000],
            )
            .unwrap();
            // 5) 正在 working -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-working','working',?1,?1,0,'m1')",
                [now_ms - 2_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-working', ?1)",
                [now_ms - 10_000],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(!s.session_meta_map["s-hist-recovered"].interrupted);
        assert!(!s.session_meta_map["s-billed-done"].interrupted);
        assert!(s.session_meta_map["s-unbilled-intr"].interrupted);
        assert!(s.session_meta_map["s-status-intr"].interrupted);
        assert!(!s.session_meta_map["s-working"].interrupted);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merges_multiple_product_configs_resolves_aliases_zero_credits_and_caches_summary() {
        let root = std::env::temp_dir().join(format!("wb_tel_cfg_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 旧配置（non-scoped 路径）：包含 hy4 与 hy4-flash-free (credits=0)
        write_file(
            &root.join("storage").join("u1").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"hy4","name":"HY 4","vendor":"tencent","credits":0.5},
                {"id":"hy4-flash-free","name":"HY4 Flash Free","vendor":"tencent","credits":0,"aliases":["hy4-free","tencent/hy4-flash-free"]}
            ]}}}"#,
        );
        // 稍微拉开 mtime，确保新 scoped 文件排在后面合并
        std::thread::sleep(std::time::Duration::from_millis(20));
        // 新配置（scoped 路径）：只包含 deepseek-v4.1-flash（1.5x）和更新后的 hy4（"2x"）
        write_file(
            &root.join("storage").join("u1").join("scoped").join("c1").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"hy4","name":"HY 4 Pro","vendor":"tencent","credits":"2x"},
                {"id":"deepseek-v4.1-flash","modelId":"ds-flash","name":"DeepSeek V4.1 Flash","vendor":"ds","credits":"1.5x"}
            ]}}}"#,
        );

        let jsonl = format!(
            "{}\n{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"HY4","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 30_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"models/hy4-free","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r3","model":"DS-FLASH","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("cfg.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'HY4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":2.0,"r2":0.0,"r3":1.5}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s1 = tel.summary();
        // 缓存已填充
        assert!(tel.cached_summary.lock().unwrap().is_some());

        let m_hy4 = s1.models.iter().find(|m| m.model == "HY4").unwrap();
        assert_eq!(m_hy4.display_name, "HY 4 Pro");
        assert_eq!(m_hy4.nominal_multiplier, Some(2.0));

        let m_free = s1.models.iter().find(|m| m.model == "models/hy4-free").unwrap();
        assert_eq!(m_free.display_name, "HY4 Flash Free");
        assert_eq!(m_free.nominal_multiplier, Some(0.0));

        let m_ds = s1.models.iter().find(|m| m.model == "DS-FLASH").unwrap();
        assert_eq!(m_ds.display_name, "DeepSeek V4.1 Flash");
        assert_eq!(m_ds.nominal_multiplier, Some(1.5));

        // 零变化再次 scan()，不失效缓存，且 signature() 直接复用缓存
        tel.scan();
        assert!(tel.cached_summary.lock().unwrap().is_some());
        let sig1 = tel.signature();
        let s2 = tel.summary();
        assert_eq!(s1.total_requests, s2.total_requests);
        assert_eq!(s1.updated_at, s2.updated_at);
        assert_eq!(sig1, WorkbuddyTelemetry::signature_of(&s2));

        // 新增数据后 scan() 失效缓存并反映新请求
        std::thread::sleep(std::time::Duration::from_millis(20));
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "UPDATE session_usage SET credit_json = ?1 WHERE session_id = 's1'",
                [r#"{"r1":2.0,"r2":0.0,"r3":1.5,"r4":3.0}"#],
            )
            .unwrap();
        }
        tel.scan();
        assert!(tel.cached_summary.lock().unwrap().is_none());
        let s3 = tel.summary();
        assert_eq!(s3.total_requests, 4);
        assert_ne!(tel.signature(), sig1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn low_sample_daily_model_rate_uses_real_total_tokens_not_weighted() {
        let root = std::env::temp_dir().join(format!("wb_tel_low_sample_rate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 当日仅 2 条请求（< 6，无全局拟合），每条 1M 总 token（900k 缓存命中 + 100k 未命中），各扣 1.0 积分
        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"test-low-sample","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":900000,"completion_tokens":0}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"test-low-sample","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":900000,"completion_tokens":0}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("low.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'test-low-sample')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":1.0,"r2":1.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "test-low-sample")
            .expect("daily rate should exist");
        assert_eq!(rate.sample_count, 2);
        assert!(rate.low_sample);
        // 标准 95%/1% 先验口径：1.0 / (0.1*1.0 + 0.9*0.1) = 1/0.19，再映射回 compute_composite_per_m(k, 0.1k, 4k)
        let k_exp = 1.0 / 0.19;
        let expected_comp =
            round4(crate::analytics::compute_composite_per_m(k_exp, k_exp * 0.1, k_exp * 4.0));
        assert!(
            (rate.composite_per_m - expected_comp).abs() < 1e-4,
            "expected {}, got {}",
            expected_comp,
            rate.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn route_tier_separation_and_excluded_from_empirical_multipliers() {
        let root = std::env::temp_dir().join(format!("wb_tel_route_tier_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for i in 0..8 {
            let rid = format!("rt_{i}");
            let ts = now_ms - 800_000 + (i as i64) * 20_000;
            let miss = 50_000 + (i % 4) * 20_000;
            let hit = 300_000 + ((i * 3) % 5) * 100_000;
            let out = 10_000 + (i % 3) * 5_000;
            let prompt = miss + hit;
            let cr = (miss as f64 * 2.0 + hit as f64 * 0.2 + out as f64 * 8.0) / 1_000_000.0;
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{ts},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","requestModelId":"deep-model","requestModelName":"极致","model":"hy4","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
            ));
            jsonl.push('\n');
            credit_map.insert(rid, serde_json::json!(cr));
        }
        // 再加 3 个普通模型满足 >=3 达标模型基准，确保不会因为模型数不足而返回空 map
        for (prefix, mid, mult, base_ts) in [
            ("a", "model-a", 0.5_f64, now_ms - 600_000),
            ("b", "model-b", 1.0_f64, now_ms - 400_000),
            ("c", "model-c", 2.0_f64, now_ms - 200_000),
        ] {
            for i in 0..8 {
                let rid = format!("{prefix}_{i}");
                let ts = base_ts + (i as i64) * 15_000;
                let miss = 40_000 + (i % 4) * 20_000;
                let hit = 200_000 + ((i * 2) % 5) * 100_000;
                let out = 10_000 + (i % 3) * 5_000;
                let prompt = miss + hit;
                let cr = (miss as f64 * 2.0 * mult + hit as f64 * 0.2 * mult + out as f64 * 8.0 * mult)
                    / 1_000_000.0;
                jsonl.push_str(&format!(
                    r#"{{"type":"acp-terminal-state","timestamp":{ts},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","model":"{mid}","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
                ));
                jsonl.push('\n');
                credit_map.insert(rid, serde_json::json!(cr));
            }
        }
        write_file(&root.join("projects").join("ws").join("rt.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("wb-product-config.json"),
            r#"{"models":[
                {"id":"model-a","name":"Model A","credits":0.5},
                {"id":"model-b","name":"Model B","credits":1.0},
                {"id":"model-c","name":"Model C","credits":2.0},
                {"id":"hy4","name":"Hunyuan 4","credits":1.0}
            ]}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'deep-model')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        assert!(s.models.iter().all(|m| m.model != "hy4"));
        let deep = s
            .models
            .iter()
            .find(|m| m.model == "deep-model")
            .expect("deep-model should exist");
        assert_eq!(deep.display_name, "极致");
        assert_eq!(deep.vendor, "WorkBuddy 路由");
        assert_eq!(deep.nominal_multiplier, Some(1.0));
        assert!(deep.est_multiplier.is_none());
        assert!(deep.multiplier_dev_pct.is_none());
        assert!(s.empirical_base_credits_per_m.is_some());
        assert!(s
            .requests
            .iter()
            .filter(|r| r.model == "deep-model")
            .all(|r| r.routed_model.as_deref() == Some("hy4")));
        assert!(s
            .requests
            .iter()
            .filter(|r| r.model == "model-a")
            .all(|r| r.routed_model.is_none()));

        // 验证路由挡位带 thoughtLevel 时不在数据层分裂成 balanced-model::medium
        let mut tel_tl = WorkbuddyTelemetry::with_root(root.clone());
        let tl_line = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","thoughtLevel":"medium","providerData":{{"conversationRequestId":"rt_bal","requestModelId":"balanced-model","requestModelName":"均衡","model":"hy4","rawUsage":{{"prompt_tokens":100000,"prompt_cache_hit_tokens":50000,"completion_tokens":5000}}}}}}"#,
            now_ms - 5_000
        );
        write_file(&root.join("projects").join("ws").join("rt_bal.jsonl"), &tl_line);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-bal',?1,?2)",
                rusqlite::params![now_ms, r#"{"rt_bal":0.5}"#],
            )
            .unwrap();
        }
        tel_tl.scan();
        let s_tl = tel_tl.summary();
        assert!(s_tl.models.iter().any(|m| m.model == "balanced-model" && m.display_name == "均衡"));
        assert!(s_tl.models.iter().all(|m| !m.model.starts_with("balanced-model::")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_normalized_fit_stays_stable_across_multiplier_change() {
        let root = std::env::temp_dir().join(format!("wb_tel_snap_norm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        let data_dir = root.join("_data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        let mut seed_turns: Vec<(String, UnifiedTurn)> = Vec::new();
        for i in 0..10 {
            let mult = if i < 5 { 0.11_f64 } else { 0.03_f64 };
            let rid = format!("sn_{i}");
            let ts_ms = now_ms - 500_000 + (i as i64) * 20_000;
            let miss = 60_000 + (i % 4) * 25_000;
            let hit = 300_000 + ((i * 3) % 5) * 120_000;
            let out = 10_000 + (i % 3) * 8_000;
            let prompt = miss + hit;
            // 基础 1.0x 单价: in=2.0, cr=0.2, out=8.0
            let cr = (miss as f64 * 2.0 + hit as f64 * 0.2 + out as f64 * 8.0) * mult / 1_000_000.0;
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{ts_ms},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","model":"model-shift","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
            ));
            jsonl.push('\n');
            credit_map.insert(rid.clone(), serde_json::json!(cr));
            seed_turns.push((
                rid,
                UnifiedTurn {
                    ts: ts_ms as f64 / 1000.0,
                    source: "workbuddy".to_string(),
                    pool: "workbuddy".to_string(),
                    session_id: "s1".to_string(),
                    session_title: String::new(),
                    workspace_name: String::new(),
                    model_id: "model-shift".to_string(),
                    display_name: "Model Shift".to_string(),
                    input_tokens: miss as u64,
                    cache_read_tokens: hit as u64,
                    output_tokens: out as u64,
                    credits: Some(cr),
                    steps: 1,
                    nominal_multiplier: Some(mult),
                    routed_model: None,
                },
            ));
        }
        turn_log::upsert_wb_turns_with_ids(&data_dir, &seed_turns);

        write_file(&root.join("projects").join("ws").join("snap.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("wb-product-config.json"),
            r#"{"models":[{"id":"model-shift","name":"Model Shift","credits":0.03}]}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'model-shift')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let ms = s
            .models
            .iter()
            .find(|m| m.model == "model-shift")
            .expect("model-shift should exist");
        assert!(ms.r_squared.unwrap() > 0.95, "r2={:?}", ms.r_squared);
        // 归一化后按最新快照 0.03x 缩回当前尺度
        let expected_base_comp = crate::analytics::compute_composite_per_m(2.0, 0.2, 8.0);
        let expected_scaled = round4(expected_base_comp * 0.03);
        assert!(
            (ms.composite_per_m.unwrap() - expected_scaled).abs() < 1e-3,
            "expected {}, got {:?}",
            expected_scaled,
            ms.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cold_start_one_turn_zero_cache_uses_prior_weighted_composite_without_spike() {
        let root = std::env::temp_dir().join(format!("wb_tel_cold_1turn_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // claude-sonnet-4 内置单价先验: in=3.0, cache=0.3, out=15.0 (归一化 [1.0, 0.1, 5.0])
        // 1 条 0% 缓存冷启动请求：1M miss + 0 hit + 0 out，按标准 1.0x 基准扣 3.0 积分
        // 旧逻辑 sum_cr/total_tok 会给出 3.0 积分/M（对比 95% 缓存下的真实综合单价 ~0.5835 产生 +400% 假尖刺）；
        // 新逻辑 estimate_weighted_composite_per_m 应直接映射回标准 95%/1% 综合维度 (~0.5835)。
        let jsonl = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
            now_ms - 10_000
        );
        write_file(&root.join("projects").join("ws").join("cold.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":3.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "claude-sonnet-4")
            .expect("cold-start daily rate should exist");
        assert_eq!(rate.sample_count, 1);
        assert!(rate.low_sample);
        let expected_comp =
            round4(crate::analytics::compute_composite_per_m(3.0, 0.3, 15.0));
        assert!(
            (rate.composite_per_m - expected_comp).abs() < 1e-4,
            "expected {}, got {}",
            expected_comp,
            rate.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_daily_usd_per_credit_and_zero_credit_guard() {
        let root = std::env::temp_dir().join(format!("wb_tel_usd_per_cr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // claude-sonnet-4 内置单价: in=3.0/M, cr=0.3/M, out=15.0/M -> 1M in + 0 cr + 0 out = $3.00, 扣 10 积分 => $0.30/积分
        // hy4-flash-free (免费模型): 0 积分 => usd_per_credit 必须为 None
        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"hy4-flash-free","rawUsage":{{"prompt_tokens":500000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("val.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":10.0,"r2":0.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let claude_rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "claude-sonnet-4")
            .expect("claude daily rate");
        assert!((claude_rate.total_credits - 10.0).abs() < 1e-6);
        assert!((claude_rate.api_equiv_usd - 3.0).abs() < 1e-4);
        assert!((claude_rate.usd_per_credit.unwrap() - 0.3).abs() < 1e-4);

        let free_rate = s.daily_model_rates.iter().find(|r| r.model == "hy4-flash-free");
        assert!(free_rate.and_then(|r| r.usd_per_credit).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_recursive_projects_scan_dedup_and_workspace_fallback() {
        let root = std::env::temp_dir().join(format!("wb_tel_rec_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let older = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":0,"completion_tokens":10}}}}}}"#,
            now_ms - 30_000
        );
        let newer = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":200,"prompt_cache_hit_tokens":0,"completion_tokens":20}}}}}}"#,
            now_ms - 20_000
        );
        let backup = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":9999,"prompt_cache_hit_tokens":0,"completion_tokens":99}}}}}}"#,
            now_ms - 10_000
        );
        let hidden = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":8888,"prompt_cache_hit_tokens":0,"completion_tokens":88}}}}}}"#,
            now_ms - 5_000
        );

        write_file(
            &root.join("projects").join("older-ws").join("sess1.jsonl"),
            &format!("{older}\n"),
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_file(
            &root
                .join("projects")
                .join("my-ws")
                .join("nested")
                .join("sess1.jsonl"),
            &format!("{newer}\n"),
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_file(
            &root
                .join("projects")
                .join("my-ws")
                .join("backup")
                .join("sess1.jsonl"),
            &format!("{backup}\n"),
        );
        write_file(
            &root.join("projects").join(".hidden").join("sess1.jsonl"),
            &format!("{hidden}\n"),
        );

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();

        let req = tel.requests.get("r1").expect("r1 should be scanned");
        assert_eq!(req.workspace_fallback, "my-ws");
        assert_eq!(req.prompt_tokens, 200);
        assert_eq!(req.completion_tokens, 20);
        assert_eq!(req.steps, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_missing_jsonl_credit_record_model_fallback_and_display() {
        let root =
            std::env::temp_dir().join(format!("wb_tel_missing_detail_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        fs::create_dir_all(&root).unwrap();

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s_with_model','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s_no_model','completed',?1,?1,0,'')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s_with_model',?1,?2)",
                rusqlite::params![now_ms, r#"{"r_sync_model":3.5}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s_no_model',?1,?2)",
                rusqlite::params![now_ms, r#"{"r_sync_empty":2.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        let with_model = s
            .requests
            .iter()
            .find(|r| r.request_id == "r_sync_model")
            .expect("r_sync_model present");
        assert_eq!(with_model.model, "claude-sonnet-4");
        assert!(with_model.missing_detail);
        assert_eq!(with_model.total_tokens, 0);
        assert!((with_model.credits - 3.5).abs() < 1e-6);

        let no_model = s
            .requests
            .iter()
            .find(|r| r.request_id == "r_sync_empty")
            .expect("r_sync_empty present");
        assert_eq!(no_model.model, "unknown");
        assert_eq!(no_model.display_name, "云端同步 (缺明细)");
        assert!(no_model.missing_detail);
        assert_eq!(no_model.total_tokens, 0);
        assert!((no_model.credits - 2.0).abs() < 1e-6);

        let turns = tel.to_unified_turns();
        let t_with_model = turns
            .iter()
            .find(|t| t.session_id == "s_with_model")
            .expect("unified turn with model");
        assert_eq!(t_with_model.model_id, "claude-sonnet-4");
        let t_no_model = turns
            .iter()
            .find(|t| t.session_id == "s_no_model")
            .expect("unified turn without model");
        assert_eq!(t_no_model.model_id, "unknown");
        assert_eq!(t_no_model.display_name, "云端同步 (缺明细)");

        let _ = fs::remove_dir_all(&root);
    }
}
