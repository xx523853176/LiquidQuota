use crate::analytics::{
    compute_composite_per_m, estimate_weekly_ratio_k, fit_three_rates_with_prior, median_f64,
    solve_three_weights, weighted_equiv_tokens, RawCalibObs,
};
use crate::config::atomic_write_json;
use crate::models::UnifiedTurn;
use crate::pricing::{
    classify_model_pool, estimate_event_usd_with_pricing, infer_context_limit, load_pricing,
    lookup_model_rates, model_rates_with_pricing, save_pricing, PricingCache,
    PRICING_REFRESH_SECS,
};
use crate::providers::google_web::{now_unix_secs, parse_any_ts};
use crate::turn_log;
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FOURTEEN_DAYS_SECS: f64 = 14.0 * 86_400.0;
const SEVEN_DAYS_SECS: f64 = 7.0 * 86_400.0;
const FIVE_HOURS_SECS: f64 = 5.0 * 3_600.0;
const CACHE_DROP_INPUT_THRESHOLD: u64 = 20_000;
const ACTIVE_GAP_SECS: f64 = 600.0;
const MIN_PURE_DOMINANT_RATIO: f64 = 0.85;
const MIN_CALIB_SAMPLES: u32 = 5;
const MIN_CALIB_SUM_PCT: f64 = 3.0;
const FAST_CALIB_SAMPLES: u32 = 3;
const FAST_CALIB_SUM_PCT: f64 = 5.0;
const MAX_RAW_OBS_PER_MODEL: usize = 60;
const MAX_RECENT_POOL_SAMPLES: usize = 500;
const RECENT_CACHE_DROP_SECS: f64 = 300.0;
const ZOMBIE_IDLE_SECS: f64 = 900.0;

fn is_calib_ready(samples: u32, sum_pct: f64) -> bool {
    (samples >= MIN_CALIB_SAMPLES && sum_pct >= MIN_CALIB_SUM_PCT)
        || (samples >= FAST_CALIB_SAMPLES && sum_pct >= FAST_CALIB_SUM_PCT)
}

fn is_weekly_calib_ready(samples: u32, sum_pct: f64) -> bool {
    (samples >= 5 && sum_pct >= 1.5) || (samples >= 3 && sum_pct >= 2.5)
}

#[derive(Debug, Clone)]
pub struct TokenEvent {
    pub ts: f64,
    pub model: String,
    pub pool: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub session_id: String,
    pub is_cache_drop: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ScanDelta {
    pub new_turns: u32,
    pub latest_ts: f64,
    pub had_cache_drop: bool,
    pub touched_pools: Vec<String>,
    pub runtime_changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModelCalibEntry {
    pub sum_weighted: f64,
    pub sum_usd: f64,
    pub sum_pct: f64,
    pub sum_pct_usd: f64,
    pub samples: u32,
    pub raw_obs: Vec<RawCalibObs>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolObsAnchor {
    pub pct: f64,
    pub ts: f64,
    pub reset_ts: Option<f64>,
    pub cold_anchor: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolCapSample {
    pub ts: f64,
    pub date_ymd: String,
    pub delta_pct: f64,
    pub delta_usd: f64,
    pub delta_weighted: f64,
    /// 该样本采集时所处套餐（如 PRO / ULTRA）；旧数据为空
    pub plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PlanChangePoint {
    pub ts: f64,
    pub plan: String,
}

/// 每个额度池的套餐纪元：套餐变化时开启新纪元，旧纪元校准不再混入当前容量预估。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolPlanEpoch {
    pub plan: String,
    pub epoch: u32,
    pub since_ts: f64,
    pub history: Vec<PlanChangePoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TelemetryCalib {
    pub models: HashMap<String, ModelCalibEntry>,
    pub weekly_models: HashMap<String, ModelCalibEntry>,
    pub pool_anchors: HashMap<String, PoolObsAnchor>,
    pub recent_samples: HashMap<String, Vec<PoolCapSample>>,
    pub pool_plans: HashMap<String, PoolPlanEpoch>,
    pub ratio_5h_7d_samples: HashMap<String, Vec<(f64, f64, f64)>>,
    #[serde(default)]
    pub ratio_window_anchors: HashMap<String, (f64, f64, Option<f64>, Option<f64>)>,
    #[serde(default)]
    pub ratio_window_samples: HashMap<String, Vec<(f64, f64, f64)>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DailyRecord {
    pub date_ymd: String,
    pub tool: String,
    pub pool: String,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub turns: u32,
    pub active_secs: u64,
    pub cache_drop_count: u32,
    pub equiv_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DailyPoolCap {
    pub date_ymd: String,
    pub pool: String,
    pub sum_weighted: f64,
    pub sum_usd: f64,
    pub sum_pct: f64,
    pub samples: u32,
    /// 当日样本对应套餐（同一天跨套餐切换时会拆成两条，避免容量口径混算）
    pub plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TelemetryHistory {
    pub daily_records: Vec<DailyRecord>,
    pub daily_pool_caps: Vec<DailyPoolCap>,
    pub processed_file_offsets: HashMap<String, u64>,
    pub child_to_parent: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModelTelemetryRow {
    pub model_id: String,
    pub display_name: String,
    pub pool: String,
    pub turns: u32,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: f64,
    pub equiv_usd: f64,
    pub tokens_per_pct: Option<f64>,
    pub est_multiplier: Option<f64>,
    pub sample_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TelemetryPayload {
    pub pool: String,
    pub window: String,
    pub has_data: bool,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub cache_drop_count: u32,
    pub turns: u32,
    pub active_secs: u64,
    pub latest_context_tokens: u64,
    pub equiv_usd: f64,
    pub est_pool_capacity_tokens: Option<f64>,
    pub models: Vec<ModelTelemetryRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolBadge {
    pub pool: String,
    pub has_data: bool,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub equiv_usd: f64,
    pub cache_drop_count: u32,
    pub turns: u32,
    pub running_count: u32,
    pub attention_count: u32,
    pub burn_rate_tpm: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolLiveState {
    pub pool: String,
    pub top_state: String,
    pub running_count: u32,
    pub waiting_count: u32,
    pub stalled_count: u32,
    pub just_done_count: u32,
    pub top_action: String,
    pub top_state_secs: u64,
    pub active_model: String,
    pub burn_rate_tpm: f64,
    pub tooltip_lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LiveWorkSummary {
    pub running_count: u32,
    pub attention_count: u32,
    pub just_done_count: u32,
    pub error_streak_count: u32,
    pub total_burn_rate_tpm: f64,
    pub top_state: String,
    pub top_action: String,
    pub top_state_secs: u64,
    pub top_title: String,
    pub tooltip_lines: Vec<String>,
    pub by_source: HashMap<String, PoolLiveState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TrendBucket {
    pub label: String,
    pub full_label: String,
    pub ts: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub equiv_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SessionModelSlice {
    pub model_id: String,
    pub display_name: String,
    pub role_label: String,
    pub turns: u32,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SessionInstanceNode {
    pub kind: String,
    pub label: String,
    pub session_id: String,
    pub short_id: String,
    pub pool: String,
    pub is_active: bool,
    pub work_state: String,
    pub action_label: String,
    pub state_secs: u64,
    pub last_output_tps: Option<f64>,
    pub burn_rate_tpm: f64,
    pub error_streak: u32,
    pub recent_cache_drop: bool,
    pub turns: u32,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub last_turn_hit_pct: Option<f64>,
    pub context_tokens: u64,
    pub context_limit: u64,
    pub context_pct: f64,
    pub models: Vec<SessionModelSlice>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SessionFlowRow {
    pub session_id: String,
    pub short_id: String,
    pub title: String,
    pub workspace_name: Option<String>,
    pub last_ts: f64,
    pub is_active: bool,
    pub pool: String,
    pub pools_used: Vec<String>,
    pub work_state: String,
    pub action_label: String,
    pub state_secs: u64,
    pub last_output_tps: Option<f64>,
    pub burn_rate_tpm: f64,
    pub error_streak: u32,
    pub recent_cache_drop: bool,
    pub primary_model: String,
    pub primary_display: String,
    pub thinking_level: String,
    pub subagent_count: u32,
    pub turns: u32,
    pub active_secs: u64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub last_turn_hit_pct: Option<f64>,
    pub context_tokens: u64,
    pub context_limit: u64,
    pub context_pct: f64,
    pub breakdown: Vec<SessionModelSlice>,
    pub instances: Vec<SessionInstanceNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InsightModelRow {
    pub model_id: String,
    pub display_name: String,
    pub pool: String,
    pub turns: u32,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: f64,
    pub equiv_usd: f64,
    pub tokens_per_pct: Option<f64>,
    pub est_multiplier: Option<f64>,
    pub is_baseline: bool,
    pub sample_count: u32,
    pub in_weight: Option<f64>,
    pub cache_weight: Option<f64>,
    pub out_weight: Option<f64>,
    pub weight_sample_count: u32,
    pub in_per_m: Option<f64>,
    pub cache_per_m: Option<f64>,
    pub out_per_m: Option<f64>,
    pub composite_per_m: Option<f64>,
    pub r_squared: Option<f64>,
    pub fit_confidence: String,
    pub fit_samples: u32,
    pub fit_mode: String,
    pub cap_5h_tokens: Option<f64>,
    pub cap_5h_usd: Option<f64>,
    pub cap_7d_tokens: Option<f64>,
    pub cap_7d_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DailyCapPoint {
    pub date_ymd: String,
    pub est_capacity_tokens: Option<f64>,
    pub est_capacity_usd: Option<f64>,
    pub samples: u32,
    #[serde(default)]
    pub window_samples: u32,
    pub plan: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PoolCapacitySummary {
    pub pool: String,
    pub est_capacity_tokens: Option<f64>,
    pub est_capacity_usd: Option<f64>,
    pub baseline_model: Option<String>,
    pub total_samples: u32,
    pub total_sum_pct: f64,
    pub window_ratio_sample_count: u32,
    pub daily_series: Vec<DailyCapPoint>,
    /// 当前套餐标识（如 PRO / ULTRA）与纪元信息
    pub plan: String,
    pub plan_epoch: u32,
    pub plan_since_ts: Option<f64>,
    pub plan_history: Vec<PlanChangePoint>,
    pub ratio_5h_7d_k: Option<f64>,
    pub window_start_ymd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InsightTurnRow {
    pub ts: f64,
    pub model_id: String,
    pub pool: String,
    pub session_short: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: f64,
    pub equiv_usd: f64,
    pub is_cache_drop: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct InsightsPayload {
    pub pool: String,
    pub window: String,
    pub granularity: String,
    pub cycle_aligned: bool,
    pub has_data: bool,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_hit_pct: f64,
    pub cache_drop_count: u32,
    pub turns: u32,
    pub active_secs: u64,
    pub equiv_usd: f64,
    pub task_count: u32,
    pub series: Vec<TrendBucket>,
    pub sessions: Vec<SessionFlowRow>,
    pub models: Vec<InsightModelRow>,
    pub pool_caps: HashMap<String, PoolCapacitySummary>,
    pub pool_caps_weekly: HashMap<String, PoolCapacitySummary>,
    pub pool_badges: HashMap<String, PoolBadge>,
    /// 近 365 天逐轮明细（按模型展开用；已按当前窗口与池过滤并截断）
    pub turn_details: Vec<InsightTurnRow>,
}

#[derive(Debug, Deserialize)]
struct RawToolCallMeta {
    name: Option<String>,
    #[serde(default, alias = "arguments")]
    args: Option<Value>,
}

fn value_is_truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => s.trim().eq_ignore_ascii_case("true"),
        Value::Number(n) => n.as_i64() == Some(1),
        _ => false,
    }
}

fn args_has_bypass_sandbox(args: Option<&Value>) -> bool {
    let Some(val) = args else {
        return false;
    };
    match val {
        Value::Object(map) => map
            .get("BypassSandbox")
            .or_else(|| map.get("bypassSandbox"))
            .is_some_and(value_is_truthy),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .is_some_and(|parsed| args_has_bypass_sandbox(Some(&parsed))),
        _ => false,
    }
}

fn deserialize_tool_calls_meta<'de, D>(deserializer: D) -> Result<(Vec<String>, bool), D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct ToolCallsVisitor;
    impl<'de> serde::de::Visitor<'de> for ToolCallsVisitor {
        type Value = (Vec<String>, bool);
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("optional array of tool call objects")
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok((Vec::new(), false))
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok((Vec::new(), false))
        }
        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut names = Vec::new();
            let mut has_bypass = false;
            while let Some(item) = seq.next_element::<RawToolCallMeta>()? {
                if let Some(n) = item.name {
                    let trimmed = n.trim();
                    if !trimmed.is_empty() {
                        names.push(trimmed.to_string());
                    }
                }
                if args_has_bypass_sandbox(item.args.as_ref()) {
                    has_bypass = true;
                }
            }
            Ok((names, has_bypass))
        }
        fn visit_some<D2>(self, deserializer: D2) -> Result<Self::Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }
    }
    deserializer.deserialize_any(ToolCallsVisitor)
}

/// 仅反序列化元数据与 token 计数字段，绝不读取任何对话正文或思考内容
#[derive(Debug, Deserialize)]
struct RawTranscriptLine {
    #[serde(rename = "type")]
    event_type: Option<String>,
    status: Option<String>,
    #[serde(default, alias = "exitCode")]
    exit_code: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_tool_calls_meta", alias = "toolCalls")]
    tool_calls: (Vec<String>, bool),
    model: Option<String>,
    created_at: Option<Value>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

/// 轻量级内存运行时状态，仅用于工作状态与速率推导，不持久化且绝不保留对话正文
#[derive(Debug, Clone, Default)]
struct SessionRuntimeState {
    last_event_type: String,
    last_status: String,
    last_tool_names: Vec<String>,
    last_tool_bypass_sandbox: bool,
    pending_tool_count: usize,
    last_ts: f64,
    last_file_mtime: f64,
    error_streak: u32,
    recent_cache_drop: bool,
    last_cache_drop_ts: f64,
    last_output_tps: Option<f64>,
    pending_planner_ts: Option<f64>,
    pending_planner_out_tokens: u64,
}

#[derive(Debug, Clone, Default)]
struct SummaryDbRow {
    title: Option<String>,
    workspace_name: Option<String>,
    parent_id: Option<String>,
    nesting_depth: i64,
    agent_name: Option<String>,
    not_fully_idle: bool,
    is_blocked_for_user: bool,
}

#[derive(Debug, Default)]
struct SummaryMetaCache {
    db_path: Option<PathBuf>,
    last_mtime: Option<(u128, u128)>,
    blocked_col: Option<Option<String>>,
    rows: HashMap<String, SummaryDbRow>,
    parents: HashMap<String, String>,
}

pub struct LocalTelemetry {
    data_dir: PathBuf,
    brain_dir: Option<PathBuf>,
    file_offsets: HashMap<PathBuf, u64>,
    file_scan_stamps: HashMap<PathBuf, (u64, u128)>,
    dir_last_checked: HashMap<PathBuf, f64>,
    dir_last_file_mtime: HashMap<PathBuf, f64>,
    last_brain_dir_mtime: u128,
    last_full_dir_scan: f64,
    events: Vec<TokenEvent>,
    calib: TelemetryCalib,
    history: TelemetryHistory,
    pricing: PricingCache,
    session_last_model: HashMap<String, String>,
    session_titles: HashMap<String, String>,
    session_runtime: HashMap<String, SessionRuntimeState>,
    child_to_parent: HashMap<String, String>,
    session_last_hist_ts: HashMap<(String, String, String, String), f64>,
    summary_cache: SummaryMetaCache,
}

fn format_model_display_name(model_id: &str) -> String {
    let trimmed = model_id.trim();
    let no_prefix = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    if no_prefix.eq_ignore_ascii_case("system-aux") || no_prefix.is_empty() {
        "系统辅助".to_string()
    } else {
        no_prefix.to_string()
    }
}

fn extract_thinking_level(model_id: &str) -> String {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("xhigh") || lower.contains("extra_high") {
        "xhigh".to_string()
    } else if lower.contains("high") {
        "high".to_string()
    } else if lower.contains("medium") || lower.contains("med") {
        "medium".to_string()
    } else if lower.contains("low") {
        "low".to_string()
    } else {
        String::new()
    }
}

fn end_of_ymd_unix_secs(ymd: &str) -> Option<f64> {
    let d = NaiveDate::parse_from_str(ymd, "%Y-%m-%d").ok()?;
    let ndt = d.and_hms_opt(23, 59, 59)?;
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .map(|dt| dt.timestamp() as f64 + 0.999)
}

fn estimate_trimmed_pool_cap(
    samples: &[&PoolCapSample],
    is_weekly: bool,
) -> (Option<f64>, Option<f64>) {
    let sum_pct: f64 = samples.iter().map(|s| s.delta_pct).sum();
    if samples.len() < 3 || sum_pct < 2.0 {
        return (None, None);
    }
    let use_usd_rank = samples.iter().all(|s| s.delta_usd > 0.0);
    let trimmed_refs: Vec<&PoolCapSample> = if samples.len() >= 4 {
        let mut scored: Vec<(f64, &PoolCapSample)> = samples
            .iter()
            .map(|&s| {
                let metric = if use_usd_rank {
                    (s.delta_usd / s.delta_pct) * 100.0
                } else {
                    (s.delta_weighted / s.delta_pct) * 100.0
                };
                (metric, s)
            })
            .collect();
        scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let trim = ((scored.len() as f64) * 0.15).floor().max(1.0) as usize;
        let slice = if trim * 2 < scored.len() {
            &scored[trim..(scored.len() - trim)]
        } else {
            &scored[..]
        };
        slice.iter().map(|(_, s)| *s).collect()
    } else {
        samples.to_vec()
    };

    let latest_ts = trimmed_refs
        .iter()
        .map(|s| s.ts)
        .fold(0.0_f64, f64::max);
    let tau_days = if is_weekly { 5.0_f64 } else { 3.0_f64 };
    let mut w_pct = 0.0_f64;
    let mut w_usd = 0.0_f64;
    let mut w_tok = 0.0_f64;
    for s in &trimmed_refs {
        let age_days = ((latest_ts - s.ts).max(0.0)) / 86_400.0;
        let w = (-age_days / tau_days).exp();
        w_pct += w * s.delta_pct;
        w_usd += w * s.delta_usd;
        w_tok += w * s.delta_weighted;
    }
    let est_tok = if w_pct > 0.0 && w_tok > 0.0 {
        Some((w_tok / w_pct) * 100.0)
    } else {
        None
    };
    let est_usd = if w_pct > 0.0 && w_usd > 0.0 {
        Some((w_usd / w_pct) * 100.0)
    } else {
        None
    };
    (est_tok, est_usd)
}

fn resolve_antigravity_root() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".gemini").join("antigravity"))
}

fn resolve_brain_dir() -> Option<PathBuf> {
    resolve_antigravity_root().map(|r| r.join("brain"))
}

fn file_mtime_nanos(path: &Path) -> u128 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn percent_decode_utf8(input: &str) -> String {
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

fn parse_workspace_name(raw: &str) -> Option<String> {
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

impl SummaryMetaCache {
    fn new(ag_root: Option<PathBuf>) -> Self {
        Self {
            db_path: ag_root.map(|r| r.join("conversation_summaries.db")),
            last_mtime: None,
            blocked_col: None,
            rows: HashMap::new(),
            parents: HashMap::new(),
        }
    }

    fn refresh_if_needed(&mut self) -> bool {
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

fn load_calib(data_dir: &Path) -> TelemetryCalib {
    let path = data_dir.join("telemetry_calib.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return TelemetryCalib::default();
    };
    serde_json::from_str::<TelemetryCalib>(&text).unwrap_or_default()
}

fn load_history(data_dir: &Path) -> TelemetryHistory {
    let path = data_dir.join("telemetry_history.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return TelemetryHistory::default();
    };
    serde_json::from_str::<TelemetryHistory>(&text).unwrap_or_default()
}

fn unix_secs_to_ymd(ts: f64) -> String {
    let secs = ts.floor() as i64;
    DateTime::<Utc>::from_timestamp(secs, 0)
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string())
}

fn today_start_unix_secs() -> f64 {
    let now_local = Local::now();
    let Some(midnight) = now_local.date_naive().and_hms_opt(0, 0, 0) else {
        return now_unix_secs() - 86_400.0;
    };
    Local
        .from_local_datetime(&midnight)
        .earliest()
        .map(|dt| dt.timestamp() as f64)
        .unwrap_or_else(|| now_unix_secs() - 86_400.0)
}

fn week_start_ymd() -> String {
    let today = Local::now().date_naive();
    let days_from_mon = today.weekday().num_days_from_monday() as i64;
    let start = today - chrono::Duration::days(days_from_mon);
    start.format("%Y-%m-%d").to_string()
}

fn month_start_ymd() -> String {
    let today = Local::now().date_naive();
    NaiveDate::from_ymd_opt(today.year(), today.month(), 1)
        .unwrap_or(today)
        .format("%Y-%m-%d")
        .to_string()
}

fn year_start_ymd() -> String {
    let today = Local::now().date_naive();
    NaiveDate::from_ymd_opt(today.year(), 1, 1)
        .unwrap_or(today)
        .format("%Y-%m-%d")
        .to_string()
}

fn normalize_window_key(window_key: &str) -> &'static str {
    match window_key.trim() {
        "cycle_5h" => "cycle_5h",
        "cycle_7d" => "cycle_7d",
        "today" => "today",
        "week" | "7d" | "weekly" => "week",
        "month" => "month",
        "year" => "year",
        "all" => "all",
        _ => "5h",
    }
}

fn normalize_pool_key(pool_filter: &str) -> &'static str {
    match pool_filter.trim() {
        "ag_gem" => "ag_gem",
        "ag_cg" => "ag_cg",
        _ => "all",
    }
}

fn clean_first_user_title(raw: &str) -> String {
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

fn extract_text_from_value(val: &Value) -> Option<String> {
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
fn extract_first_user_title_mem(transcript_path: &Path) -> Option<String> {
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
fn extract_subagent_child_ids(line_str: &str, parent_id: &str) -> Vec<String> {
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

impl LocalTelemetry {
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
            session_last_hist_ts: HashMap::new(),
            summary_cache: SummaryMetaCache::new(resolve_antigravity_root()),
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
            session_last_hist_ts: HashMap::new(),
            summary_cache: SummaryMetaCache::default(),
        };
        tel.backfill_initial_pool_plans(data_dir);
        tel
    }

    /// 启动加载时对仍处于首个套餐纪元的池子执行存量空套餐标签回填与同日合并落盘。
    fn backfill_initial_pool_plans(&mut self, data_dir: &Path) {
        let candidates: Vec<(String, String)> = self
            .calib
            .pool_plans
            .iter()
            .filter(|(_, ep)| ep.epoch <= 1 && ep.history.is_empty() && !ep.plan.trim().is_empty())
            .map(|(pool, ep)| (pool.clone(), ep.plan.trim().to_ascii_uppercase()))
            .collect();
        for (pool, norm_plan) in candidates {
            self.backfill_empty_plan_for_pool(data_dir, &pool, &norm_plan);
        }
    }

    /// 首个纪元内把空 `plan` 的样本与日容量点无条件回填为当前套餐，并累加合并同日同池同套餐记录后同时落盘。
    fn backfill_empty_plan_for_pool(
        &mut self,
        data_dir: &Path,
        event_pool: &str,
        norm_plan: &str,
    ) -> bool {
        let norm_plan = norm_plan.trim().to_ascii_uppercase();
        if norm_plan.is_empty() {
            return false;
        }
        let is_first_epoch = self
            .calib
            .pool_plans
            .get(event_pool)
            .map_or(true, |ep| ep.epoch <= 1 && ep.history.is_empty());
        if !is_first_epoch {
            return false;
        }

        let wk_pool = format!("{event_pool}_wk");
        let mut changed = false;

        for key in [event_pool, wk_pool.as_str()] {
            if let Some(samples) = self.calib.recent_samples.get_mut(key) {
                for sample in samples.iter_mut() {
                    if sample.plan.trim().is_empty() {
                        sample.plan = norm_plan.clone();
                        changed = true;
                    }
                }
            }
        }

        let mut merged_caps: Vec<DailyPoolCap> =
            Vec::with_capacity(self.history.daily_pool_caps.len());
        let mut target_idx: HashMap<(String, String, String), usize> = HashMap::new();
        for mut cap in self.history.daily_pool_caps.drain(..) {
            if cap.pool == event_pool || cap.pool == wk_pool {
                if cap.plan.trim().is_empty() {
                    cap.plan = norm_plan.clone();
                    changed = true;
                }
                let norm_cap_plan = cap.plan.trim().to_ascii_uppercase();
                let key = (cap.date_ymd.clone(), cap.pool.clone(), norm_cap_plan);
                if let Some(&idx) = target_idx.get(&key) {
                    let dst = &mut merged_caps[idx];
                    dst.sum_weighted += cap.sum_weighted;
                    dst.sum_usd += cap.sum_usd;
                    dst.sum_pct += cap.sum_pct;
                    dst.samples = dst.samples.saturating_add(cap.samples);
                    changed = true;
                } else {
                    let idx = merged_caps.len();
                    target_idx.insert(key, idx);
                    merged_caps.push(cap);
                }
            } else {
                merged_caps.push(cap);
            }
        }
        self.history.daily_pool_caps = merged_caps;

        if changed {
            let _ = atomic_write_json(&data_dir.join("telemetry_calib.json"), &self.calib);
            let _ = atomic_write_json(&data_dir.join("telemetry_history.json"), &self.history);
        }
        changed
    }

    fn sync_summary_db_into_state(&mut self, history_dirty: &mut bool) -> bool {
        if self.summary_cache.refresh_if_needed() {
            for (cid, pid) in &self.summary_cache.parents {
                let changed = self.child_to_parent.get(cid) != Some(pid);
                if changed {
                    self.child_to_parent.insert(cid.clone(), pid.clone());
                    self.history.child_to_parent.insert(cid.clone(), pid.clone());
                    *history_dirty = true;
                }
            }
            return true;
        }
        false
    }

    pub fn pricing_needs_sync(&self) -> bool {
        if self.pricing.is_fallback || self.pricing.updated_at <= 0.0 {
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

    fn accumulate_daily_record(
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
        let mut delta = ScanDelta::default();
        let now = now_unix_secs();
        let cutoff_14d = now - FOURTEEN_DAYS_SECS;
        self.events.retain(|ev| ev.ts >= cutoff_14d);

        let mut touched_set: HashSet<String> = HashSet::new();
        let mut history_dirty = false;
        if self.sync_summary_db_into_state(&mut history_dirty) {
            delta.runtime_changed = true;
        }

        let Some(ref brain_dir) = self.brain_dir else {
            if history_dirty {
                let _ = atomic_write_json(&self.data_dir.join("telemetry_history.json"), &self.history);
            }
            return delta;
        };
        let brain_dir_mtime = file_mtime_nanos(brain_dir);
        let brain_dir_changed = brain_dir_mtime != self.last_brain_dir_mtime;
        if brain_dir_changed {
            self.last_brain_dir_mtime = brain_dir_mtime;
            self.last_full_dir_scan = now;
        } else if now - self.last_full_dir_scan >= 60.0 {
            self.last_full_dir_scan = now;
        }

        let Ok(entries) = fs::read_dir(brain_dir) else {
            if history_dirty {
                let _ = atomic_write_json(&self.data_dir.join("telemetry_history.json"), &self.history);
            }
            return delta;
        };

        let mut pending_db_turns: Vec<UnifiedTurn> = Vec::new();

        for entry in entries.flatten() {
            let session_dir = entry.path();
            if !session_dir.is_dir() {
                continue;
            }
            // 冷热分层扫描：> 24h 的冷归档会话目录每 60s 才复查一次 stat；brain_dir 变动或热目录立即扫描
            if !brain_dir_changed {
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

            let session_id = entry.file_name().to_string_lossy().to_string();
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

                if let Some(m) = rec
                    .model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
                {
                    self.session_last_model
                        .insert(session_id.clone(), m.to_string());
                }

                let input_tokens = rec.input_tokens.unwrap_or(0);
                let cache_read_tokens = rec.cache_read_tokens.unwrap_or(0);
                let output_tokens = rec.output_tokens.unwrap_or(0);
                let ts = rec
                    .created_at
                    .as_ref()
                    .and_then(parse_any_ts)
                    .unwrap_or(file_mtime_ts);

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

                    if ev_type == "PLANNER_RESPONSE" {
                        rt.pending_tool_count = rec.tool_calls.0.len();
                        rt.last_tool_names = rec.tool_calls.0;
                        rt.last_tool_bypass_sandbox = rec.tool_calls.1;
                        if output_tokens > 0 {
                            rt.pending_planner_ts = Some(ts);
                            rt.pending_planner_out_tokens = output_tokens;
                        }
                    } else if ev_type == "GENERIC" {
                        rt.pending_tool_count = rt.pending_tool_count.saturating_sub(1);
                        if rt.pending_tool_count == 0 {
                            rt.last_tool_bypass_sandbox = false;
                        }
                    } else if ev_type == "USER_INPUT" {
                        rt.pending_tool_count = 0;
                        rt.last_tool_bypass_sandbox = false;
                    }

                    let is_generic_err = ev_type == "GENERIC"
                        && (ev_status.eq_ignore_ascii_case("ERROR")
                            || rec.exit_code.is_some_and(|c| c != 0));
                    if is_generic_err {
                        rt.error_streak = rt.error_streak.saturating_add(1);
                    } else if ev_type == "USER_INPUT" || ev_status.eq_ignore_ascii_case("DONE") {
                        rt.error_streak = 0;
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
                    &self.pricing,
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

        if !pending_db_turns.is_empty() {
            turn_log::upsert_unified_turns(&self.data_dir, &pending_db_turns);
        } else if !self.events.is_empty() && !turn_log::turns_db_path(&self.data_dir).is_file() {
            self.sync_events_to_turns_db();
        }

        if history_dirty {
            let _ = atomic_write_json(&self.data_dir.join("telemetry_history.json"), &self.history);
        }

        let mut touched: Vec<String> = touched_set.into_iter().collect();
        touched.sort();
        delta.touched_pools = touched;
        delta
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
                }
            })
            .collect();
        turn_log::upsert_unified_turns(&self.data_dir, &batch);
    }

    fn update_ratio_window_state(&mut self, base_pool: &str, now_ts: f64) {
        let wk_pool = format!("{base_pool}_wk");
        let Some(a5) = self.calib.pool_anchors.get(base_pool).cloned() else {
            return;
        };
        let Some(a7) = self.calib.pool_anchors.get(&wk_pool).cloned() else {
            return;
        };
        let r5 = a5.reset_ts;
        let r7 = a7.reset_ts;
        let reset_diff = |a: Option<f64>, b: Option<f64>| -> bool {
            match (a, b) {
                (Some(x), Some(y)) => (x - y).abs() > 120.0,
                _ => false,
            }
        };
        let Some((start_5h, start_7d, anc_r5, anc_r7)) =
            self.calib.ratio_window_anchors.get(base_pool).copied()
        else {
            self.calib
                .ratio_window_anchors
                .insert(base_pool.to_string(), (a5.pct, a7.pct, r5, r7));
            return;
        };
        if reset_diff(anc_r5, r5)
            || reset_diff(anc_r7, r7)
            || a5.pct < start_5h - 2.0
            || a7.pct < start_7d - 2.0
        {
            self.calib
                .ratio_window_anchors
                .insert(base_pool.to_string(), (a5.pct, a7.pct, r5, r7));
            return;
        }
        let merged_r5 = r5.or(anc_r5);
        let merged_r7 = r7.or(anc_r7);
        if merged_r5 != anc_r5 || merged_r7 != anc_r7 {
            self.calib.ratio_window_anchors.insert(
                base_pool.to_string(),
                (start_5h, start_7d, merged_r5, merged_r7),
            );
        }
        let cum_5h = a5.pct - start_5h;
        let cum_7d = a7.pct - start_7d;
        if cum_5h >= 15.0 && cum_7d > 0.0 && (1.0..=50.0).contains(&(cum_5h / cum_7d)) {
            let wlist = self
                .calib
                .ratio_window_samples
                .entry(base_pool.to_string())
                .or_default();
            let same_window = wlist.last().map_or(false, |&(p5, p7, pts)| {
                let mono = cum_5h >= p5 - 1e-6 && cum_7d >= p7 - 1e-6;
                let within_5h = (now_ts - pts).abs() <= 18_120.0;
                let same_reset = match merged_r5 {
                    Some(rv) => pts >= rv - 18_060.0,
                    None => true,
                };
                mono && within_5h && same_reset
            });
            if same_window {
                if let Some(last) = wlist.last_mut() {
                    *last = (cum_5h, cum_7d, now_ts);
                }
            } else {
                wlist.push((cum_5h, cum_7d, now_ts));
                if wlist.len() > 60 {
                    let excess = wlist.len() - 60;
                    wlist.drain(0..excess);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn record_quota_observation(
        &mut self,
        data_dir: &Path,
        obs_pool: &str,
        new_pct: f64,
        reset_ts: Option<f64>,
        now_ts: f64,
    ) -> bool {
        self.record_quota_observation_with_plan(
            data_dir, obs_pool, new_pct, reset_ts, now_ts, "",
        )
    }

    pub fn record_quota_observation_with_plan(
        &mut self,
        data_dir: &Path,
        obs_pool: &str,
        new_pct: f64,
        reset_ts: Option<f64>,
        now_ts: f64,
        plan: &str,
    ) -> bool {
        if !new_pct.is_finite() || !now_ts.is_finite() {
            return false;
        }
        let new_pct = new_pct.clamp(0.0, 100.0);
        let save_calib = |calib: &TelemetryCalib| {
            let _ = atomic_write_json(&data_dir.join("telemetry_calib.json"), calib);
        };

        let base_pool = obs_pool.strip_suffix("_wk").unwrap_or(obs_pool);
        let norm_plan = plan.trim().to_ascii_uppercase();
        if !norm_plan.is_empty() {
            let existing = self
                .calib
                .pool_plans
                .get(base_pool)
                .cloned()
                .unwrap_or_default();
            if existing.plan.trim().is_empty() {
                self.calib.pool_plans.insert(
                    base_pool.to_string(),
                    PoolPlanEpoch {
                        plan: norm_plan.clone(),
                        epoch: existing.epoch.max(1),
                        since_ts: if existing.since_ts > 0.0 {
                            existing.since_ts
                        } else {
                            now_ts
                        },
                        history: existing.history,
                    },
                );
                // 升级前落盘的历史样本与日容量点没有套餐标签：首次识别到套餐时立即回填并落盘，
                // 避免后续 delta_pct / dt 提前返回导致档案或迁移未持久化。
                if !self.backfill_empty_plan_for_pool(data_dir, base_pool, &norm_plan) {
                    save_calib(&self.calib);
                }
            } else if existing.plan.trim().eq_ignore_ascii_case(&norm_plan) {
                self.backfill_empty_plan_for_pool(data_dir, base_pool, &norm_plan);
            } else {
                let epoch = existing.epoch.saturating_add(1).max(2);
                let mut history = existing.history.clone();
                history.push(PlanChangePoint {
                    ts: now_ts,
                    plan: norm_plan.clone(),
                });
                if history.len() > 24 {
                    let cut = history.len() - 24;
                    history.drain(0..cut);
                }
                self.calib.pool_plans.insert(
                    base_pool.to_string(),
                    PoolPlanEpoch {
                        plan: norm_plan,
                        epoch,
                        since_ts: now_ts,
                        history,
                    },
                );
                // 新套餐纪元：只重置额度锚点与容量样本；模型倍率校准保留（历史倍率继续展示）
                for key in [base_pool.to_string(), format!("{base_pool}_wk")] {
                    self.calib.pool_anchors.remove(&key);
                    self.calib.recent_samples.remove(&key);
                }
                self.calib.ratio_5h_7d_samples.remove(base_pool);
                self.calib.ratio_window_anchors.remove(base_pool);
                self.calib.ratio_window_samples.remove(base_pool);
            }
        }
        let active_plan = self
            .calib
            .pool_plans
            .get(base_pool)
            .map(|e| e.plan.clone())
            .unwrap_or_default();

        let Some(prev) = self.calib.pool_anchors.get(obs_pool).cloned() else {
            self.calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts,
                    cold_anchor: true,
                },
            );
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        };

        let reset_changed = match (prev.reset_ts, reset_ts) {
            (Some(a), Some(b)) => (a - b).abs() > 120.0,
            _ => false,
        };
        if reset_changed {
            self.calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts,
                    cold_anchor: true,
                },
            );
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        }
        if new_pct < prev.pct {
            // 同一未重置周期内轻微短暂回弹（<=2.0%）保持单调最大包络，防止读数抖动误触冷锚点
            if prev.pct - new_pct <= 2.0 {
                if prev.reset_ts.is_none() && reset_ts.is_some() {
                    if let Some(a) = self.calib.pool_anchors.get_mut(obs_pool) {
                        a.reset_ts = reset_ts;
                        save_calib(&self.calib);
                    }
                }
                return false;
            }
            self.calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts,
                    cold_anchor: true,
                },
            );
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        }

        let merged_reset_ts = reset_ts.or(prev.reset_ts);
        let advance_anchor = |calib: &mut TelemetryCalib| {
            calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts: merged_reset_ts,
                    cold_anchor: false,
                },
            );
        };

        // 额度耗尽（>=99.9%，可能开启了 AI 积分超额）：更新锚点后停止该周期后续容量样本累计
        if new_pct >= 99.9 {
            if prev.pct < 99.9 || (prev.reset_ts.is_none() && reset_ts.is_some()) || prev.cold_anchor {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        }

        let is_weekly = obs_pool.ends_with("_wk");
        let min_delta_pct = if is_weekly { 0.3 } else { 0.5 };
        let dt = now_ts - prev.ts;
        let delta_pct = new_pct - prev.pct;
        if delta_pct < min_delta_pct {
            if prev.reset_ts.is_none() && reset_ts.is_some() {
                if let Some(a) = self.calib.pool_anchors.get_mut(obs_pool) {
                    a.reset_ts = reset_ts;
                    save_calib(&self.calib);
                }
            }
            return false;
        }
        if dt < 5.0 {
            return false;
        }

        if prev.cold_anchor && delta_pct >= 0.9 && (delta_pct - delta_pct.round()).abs() < 0.05 {
            advance_anchor(&mut self.calib);
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        }

        let event_pool = obs_pool.strip_suffix("_wk").unwrap_or(obs_pool);

        struct IntervalSums {
            w: f64,
        }
        let mut per_model: HashMap<String, IntervalSums> = HashMap::new();
        let mut total_weighted = 0.0_f64;
        let mut sum_usd = 0.0_f64;
        let mut sum_in = 0.0_f64;
        let mut sum_cr = 0.0_f64;
        let mut sum_out = 0.0_f64;

        for ev in &self.events {
            if ev.pool == event_pool && ev.ts > prev.ts && ev.ts <= now_ts {
                let w = weighted_equiv_tokens(
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                let usd = estimate_event_usd_with_pricing(
                    &self.pricing,
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                total_weighted += w;
                sum_usd += usd;
                sum_in += ev.input_tokens as f64;
                sum_cr += ev.cache_read_tokens as f64;
                sum_out += ev.output_tokens as f64;
                let e = per_model.entry(ev.model.clone()).or_insert(IntervalSums { w: 0.0 });
                e.w += w;
            }
        }

        if total_weighted <= 1_000.0 && sum_usd <= 0.0005 {
            if delta_pct >= 1.0 {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        }

        let Some((dominant_model, dom_sums)) = per_model
            .into_iter()
            .max_by(|a, b| a.1.w.partial_cmp(&b.1.w).unwrap_or(std::cmp::Ordering::Equal))
        else {
            if delta_pct >= 1.0 {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        };

        if total_weighted <= 0.0 {
            if delta_pct >= 1.0 {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        }
        let is_pure_dominant = dom_sums.w / total_weighted >= MIN_PURE_DOMINANT_RATIO;

        let est_usd = (sum_usd / delta_pct) * 100.0;
        let est_tok = (total_weighted / delta_pct) * 100.0;

        if is_weekly {
            let caps_5h = self.build_pool_caps_map(false);
            if let Some(cap_5h) = caps_5h.get(event_pool) {
                if let Some(cap_5h_usd) = cap_5h.est_capacity_usd.filter(|&v| v > 0.0) {
                    if est_usd > 0.0 && est_usd < cap_5h_usd * 0.8 {
                        if delta_pct >= 1.0 {
                            advance_anchor(&mut self.calib);
                            save_calib(&self.calib);
                        }
                        return false;
                    }
                } else if let Some(cap_5h_tok) = cap_5h.est_capacity_tokens.filter(|&v| v > 0.0) {
                    if est_tok > 0.0 && est_tok < cap_5h_tok * 0.8 {
                        if delta_pct >= 1.0 {
                            advance_anchor(&mut self.calib);
                            save_calib(&self.calib);
                        }
                        return false;
                    }
                }
            }
        }

        if let Some(existing) = self.calib.recent_samples.get(obs_pool) {
            if existing.len() >= 3 {
                let mut usd_vals: Vec<f64> = existing
                    .iter()
                    .filter(|s| s.delta_pct > 0.0 && s.delta_usd > 0.0)
                    .map(|s| (s.delta_usd / s.delta_pct) * 100.0)
                    .collect();
                if usd_vals.len() >= 3 && est_usd > 0.0 {
                    if let Some(med) = median_f64(&mut usd_vals) {
                        if med > 0.0 && (est_usd > med * 3.5 || est_usd < med / 3.5) {
                            if delta_pct >= 1.0 {
                                advance_anchor(&mut self.calib);
                                save_calib(&self.calib);
                            }
                            return false;
                        }
                    }
                } else {
                    let mut tok_vals: Vec<f64> = existing
                        .iter()
                        .filter(|s| s.delta_pct > 0.0 && s.delta_weighted > 0.0)
                        .map(|s| (s.delta_weighted / s.delta_pct) * 100.0)
                        .collect();
                    if tok_vals.len() >= 3 && est_tok > 0.0 {
                        if let Some(med) = median_f64(&mut tok_vals) {
                            if med > 0.0 && (est_tok > med * 3.5 || est_tok < med / 3.5) {
                                if delta_pct >= 1.0 {
                                    advance_anchor(&mut self.calib);
                                    save_calib(&self.calib);
                                }
                                return false;
                            }
                        }
                    }
                }
            }
        }

        advance_anchor(&mut self.calib);
        self.update_ratio_window_state(base_pool, now_ts);

        if is_pure_dominant {
            let target_map = if is_weekly {
                &mut self.calib.weekly_models
            } else {
                &mut self.calib.models
            };
            let entry = target_map.entry(dominant_model).or_default();
            entry.sum_weighted += total_weighted;
            entry.sum_usd += sum_usd;
            entry.sum_pct += delta_pct;
            if sum_usd > 0.0 {
                entry.sum_pct_usd += delta_pct;
            }
            entry.samples = entry.samples.saturating_add(1);
            if !is_weekly {
                entry.raw_obs.push(RawCalibObs {
                    d_in: sum_in,
                    d_cr: sum_cr,
                    d_out: sum_out,
                    d_pct: delta_pct,
                });
                if entry.raw_obs.len() > MAX_RAW_OBS_PER_MODEL {
                    let excess = entry.raw_obs.len() - MAX_RAW_OBS_PER_MODEL;
                    entry.raw_obs.drain(0..excess);
                }
            }
        }

        if is_weekly {
            let anchor_5h_ok = self
                .calib
                .pool_anchors
                .get(event_pool)
                .map_or(false, |a| !a.cold_anchor);
            if anchor_5h_ok {
                let d_5h: f64 = self
                    .calib
                    .recent_samples
                    .get(event_pool)
                    .map(|rs| {
                        rs.iter()
                            .filter(|s| {
                                s.ts > prev.ts
                                    && s.ts <= now_ts + 1e-6
                                    && s.delta_pct > 0.0
                                    && (active_plan.is_empty()
                                        || s.plan.is_empty()
                                        || s.plan.eq_ignore_ascii_case(&active_plan))
                            })
                            .map(|s| s.delta_pct)
                            .sum()
                    })
                    .unwrap_or(0.0);
                if d_5h > 0.0 && delta_pct > 0.0 && (1.0..=50.0).contains(&(d_5h / delta_pct)) {
                    let rlist = self
                        .calib
                        .ratio_5h_7d_samples
                        .entry(base_pool.to_string())
                        .or_default();
                    rlist.push((d_5h, delta_pct, now_ts));
                    if rlist.len() > 60 {
                        let excess = rlist.len() - 60;
                        rlist.drain(0..excess);
                    }
                }
            }
        }

        let date_ymd = unix_secs_to_ymd(now_ts);
        let q = self
            .calib
            .recent_samples
            .entry(obs_pool.to_string())
            .or_default();
        q.push(PoolCapSample {
            ts: now_ts,
            date_ymd: date_ymd.clone(),
            delta_pct,
            delta_usd: sum_usd,
            delta_weighted: total_weighted,
            plan: active_plan.clone(),
        });
        if q.len() > MAX_RECENT_POOL_SAMPLES {
            let excess = q.len() - MAX_RECENT_POOL_SAMPLES;
            q.drain(0..excess);
        }

        if let Some(cap) = self
            .history
            .daily_pool_caps
            .iter_mut()
            .find(|c| c.date_ymd == date_ymd && c.pool == obs_pool && c.plan == active_plan)
        {
            cap.sum_weighted += total_weighted;
            cap.sum_usd += sum_usd;
            cap.sum_pct += delta_pct;
            cap.samples = cap.samples.saturating_add(1);
        } else {
            self.history.daily_pool_caps.push(DailyPoolCap {
                date_ymd,
                pool: obs_pool.to_string(),
                sum_weighted: total_weighted,
                sum_usd,
                sum_pct: delta_pct,
                samples: 1,
                plan: active_plan,
            });
        }

        save_calib(&self.calib);
        let _ = atomic_write_json(&data_dir.join("telemetry_history.json"), &self.history);
        true
    }

    fn pool_base_info_in(
        map: &HashMap<String, ModelCalibEntry>,
        pool: &str,
        is_weekly: bool,
    ) -> Option<(f64, String)> {
        let mut best: Option<(f64, String)> = None;
        for (model_id, entry) in map {
            if classify_model_pool(model_id) != pool {
                continue;
            }
            let ready = if is_weekly {
                is_weekly_calib_ready(entry.samples, entry.sum_pct)
            } else {
                is_calib_ready(entry.samples, entry.sum_pct)
            };
            if ready && entry.sum_weighted > 0.0 {
                let tpp = entry.sum_weighted / entry.sum_pct;
                let replace = match best {
                    Some((cur, _)) => tpp > cur,
                    None => true,
                };
                if replace {
                    best = Some((tpp, model_id.clone()));
                }
            }
        }
        best
    }

    fn pool_base_info(&self, pool: &str) -> Option<(f64, String)> {
        Self::pool_base_info_in(&self.calib.models, pool, false)
    }

    fn pool_base_tpp(&self, pool: &str) -> Option<f64> {
        self.pool_base_info(pool).map(|(tpp, _)| tpp)
    }

    pub fn build_payload(&self, pool_filter: &str, window_key: &str) -> TelemetryPayload {
        let norm_win = match window_key.trim() {
            "today" => "today",
            "7d" | "week" | "weekly" => "7d",
            _ => "5h",
        };
        let now = now_unix_secs();
        let cutoff = match norm_win {
            "today" => today_start_unix_secs(),
            "7d" => now - 7.0 * 86_400.0,
            _ => now - FIVE_HOURS_SECS,
        };
        let norm_pool = normalize_pool_key(pool_filter);

        let filtered: Vec<&TokenEvent> = self
            .events
            .iter()
            .filter(|ev| ev.ts >= cutoff && (norm_pool == "all" || ev.pool == norm_pool))
            .collect();

        if filtered.is_empty() {
            let est_cap = if norm_pool == "all" {
                None
            } else {
                self.build_pool_caps_map(false)
                    .get(norm_pool)
                    .and_then(|c| c.est_capacity_tokens)
            };
            return TelemetryPayload {
                pool: norm_pool.to_string(),
                window: norm_win.to_string(),
                has_data: false,
                est_pool_capacity_tokens: est_cap,
                ..Default::default()
            };
        }

        let mut total_input: u64 = 0;
        let mut total_cache: u64 = 0;
        let mut total_output: u64 = 0;
        let mut total_drops: u32 = 0;
        let mut total_usd: f64 = 0.0;
        let mut latest_ev: Option<&TokenEvent> = None;

        struct ModelAgg {
            pool: String,
            turns: u32,
            input: u64,
            cache: u64,
            output: u64,
            usd: f64,
        }
        let mut by_model: HashMap<String, ModelAgg> = HashMap::new();
        let mut ts_by_pool: HashMap<&str, Vec<f64>> = HashMap::new();

        for ev in &filtered {
            total_input = total_input.saturating_add(ev.input_tokens);
            total_cache = total_cache.saturating_add(ev.cache_read_tokens);
            total_output = total_output.saturating_add(ev.output_tokens);
            if ev.is_cache_drop {
                total_drops = total_drops.saturating_add(1);
            }
            let ev_usd = estimate_event_usd_with_pricing(
                &self.pricing,
                &ev.model,
                ev.input_tokens,
                ev.cache_read_tokens,
                ev.output_tokens,
            );
            total_usd += ev_usd;

            if latest_ev.map(|cur| ev.ts >= cur.ts).unwrap_or(true) {
                latest_ev = Some(ev);
            }

            let agg = by_model.entry(ev.model.clone()).or_insert_with(|| ModelAgg {
                pool: ev.pool.clone(),
                turns: 0,
                input: 0,
                cache: 0,
                output: 0,
                usd: 0.0,
            });
            agg.turns = agg.turns.saturating_add(1);
            agg.input = agg.input.saturating_add(ev.input_tokens);
            agg.cache = agg.cache.saturating_add(ev.cache_read_tokens);
            agg.output = agg.output.saturating_add(ev.output_tokens);
            agg.usd += ev_usd;

            ts_by_pool.entry(ev.pool.as_str()).or_default().push(ev.ts);
        }

        let mut active_secs_f = 0.0_f64;
        for ts_list in ts_by_pool.values_mut() {
            ts_list.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for win in ts_list.windows(2) {
                let dt = win[1] - win[0];
                if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                    active_secs_f += dt;
                }
            }
        }

        let base_gem = self.pool_base_tpp("ag_gem");
        let base_cg = self.pool_base_tpp("ag_cg");

        let mut models: Vec<ModelTelemetryRow> = by_model
            .into_iter()
            .map(|(model_id, agg)| {
                let denom = agg.input.saturating_add(agg.cache);
                let hit_pct = if denom > 0 {
                    (agg.cache as f64 / denom as f64) * 100.0
                } else {
                    0.0
                };
                let calib_entry = self.calib.models.get(&model_id);
                let (tokens_per_pct, sample_count) = match calib_entry {
                    Some(c) if is_calib_ready(c.samples, c.sum_pct) && c.sum_weighted > 0.0 => {
                        (Some(c.sum_weighted / c.sum_pct), c.samples)
                    }
                    Some(c) => (None, c.samples),
                    None => (None, 0),
                };
                let pool_base = if agg.pool == "ag_cg" {
                    base_cg
                } else {
                    base_gem
                };
                let est_multiplier = match (pool_base, tokens_per_pct) {
                    (Some(base), Some(tpp)) if base > 0.0 && tpp > 0.0 => {
                        Some((base / tpp).max(1.0))
                    }
                    _ => None,
                };
                ModelTelemetryRow {
                    display_name: format_model_display_name(&model_id),
                    model_id,
                    pool: agg.pool,
                    turns: agg.turns,
                    input_tokens: agg.input,
                    cache_read_tokens: agg.cache,
                    output_tokens: agg.output,
                    cache_hit_pct: hit_pct,
                    equiv_usd: agg.usd,
                    tokens_per_pct,
                    est_multiplier,
                    sample_count,
                }
            })
            .collect();

        models.sort_by(|a, b| {
            let ta = a
                .input_tokens
                .saturating_add(a.cache_read_tokens)
                .saturating_add(a.output_tokens);
            let tb = b
                .input_tokens
                .saturating_add(b.cache_read_tokens)
                .saturating_add(b.output_tokens);
            tb.cmp(&ta).then_with(|| a.model_id.cmp(&b.model_id))
        });

        let total_tokens = total_input
            .saturating_add(total_cache)
            .saturating_add(total_output);
        let hit_denom = total_input.saturating_add(total_cache);
        let cache_hit_pct = if hit_denom > 0 {
            (total_cache as f64 / hit_denom as f64) * 100.0
        } else {
            0.0
        };
        let latest_context_tokens = latest_ev
            .map(|ev| ev.input_tokens.saturating_add(ev.cache_read_tokens))
            .unwrap_or(0);
        let est_pool_capacity_tokens = if norm_pool == "all" {
            None
        } else {
            self.build_pool_caps_map(false)
                .get(norm_pool)
                .and_then(|c| c.est_capacity_tokens)
        };

        TelemetryPayload {
            pool: norm_pool.to_string(),
            window: norm_win.to_string(),
            has_data: true,
            input_tokens: total_input,
            cache_read_tokens: total_cache,
            output_tokens: total_output,
            total_tokens,
            cache_hit_pct,
            cache_drop_count: total_drops,
            turns: filtered.len() as u32,
            active_secs: active_secs_f.round() as u64,
            latest_context_tokens,
            equiv_usd: total_usd,
            est_pool_capacity_tokens,
            models,
        }
    }

    pub fn build_pool_badges(&self) -> HashMap<String, PoolBadge> {
        self.build_pool_badges_for_window("5h")
    }

    pub fn build_pool_badges_for_window(&self, window_key: &str) -> HashMap<String, PoolBadge> {
        self.build_pool_badges_for_window_with_override(window_key, None)
    }

    fn build_pool_badges_for_window_with_override(
        &self,
        window_key: &str,
        pool_override: Option<(&str, Option<f64>)>,
    ) -> HashMap<String, PoolBadge> {
        let now = now_unix_secs();
        let norm_win = normalize_window_key(window_key);
        let cutoff_5m = now - 300.0;
        let flows = self.build_session_flows("all", Some(now - FIVE_HOURS_SECS));

        let event_cutoff = match norm_win {
            "cycle_5h" | "5h" => Some(now - FIVE_HOURS_SECS),
            "today" => Some(today_start_unix_secs()),
            "cycle_7d" | "week" => Some(now - 7.0 * 86_400.0),
            "month" => Some(now - 30.0 * 86_400.0),
            _ => None,
        };
        let ymd_cutoff = match norm_win {
            "cycle_5h" | "5h" | "today" => Some(Local::now().format("%Y-%m-%d").to_string()),
            "cycle_7d" | "week" => Some(week_start_ymd()),
            "month" => Some(month_start_ymd()),
            "year" => Some(year_start_ymd()),
            _ => None,
        };

        struct PoolWinAgg {
            input: u64,
            cache: u64,
            output: u64,
            turns: u32,
            drops: u32,
            usd: f64,
        }
        let mut agg_by_pool: HashMap<&str, PoolWinAgg> = HashMap::from([
            (
                "ag_gem",
                PoolWinAgg {
                    input: 0,
                    cache: 0,
                    output: 0,
                    turns: 0,
                    drops: 0,
                    usd: 0.0,
                },
            ),
            (
                "ag_cg",
                PoolWinAgg {
                    input: 0,
                    cache: 0,
                    output: 0,
                    turns: 0,
                    drops: 0,
                    usd: 0.0,
                },
            ),
        ]);

        if matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week") {
            let default_cut = event_cutoff.unwrap_or(0.0);
            for ev in &self.events {
                let cut = match pool_override {
                    Some((target_pool, Some(ov_cut))) if ev.pool == target_pool => ov_cut,
                    _ => default_cut,
                };
                if ev.ts < cut {
                    continue;
                }
                if let Some(a) = agg_by_pool.get_mut(ev.pool.as_str()) {
                    a.input = a.input.saturating_add(ev.input_tokens);
                    a.cache = a.cache.saturating_add(ev.cache_read_tokens);
                    a.output = a.output.saturating_add(ev.output_tokens);
                    a.turns = a.turns.saturating_add(1);
                    if ev.is_cache_drop {
                        a.drops = a.drops.saturating_add(1);
                    }
                    a.usd += estimate_event_usd_with_pricing(
                        &self.pricing,
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                }
            }
        } else {
            for rec in &self.history.daily_records {
                if let Some(ref c_ymd) = ymd_cutoff {
                    if rec.date_ymd < *c_ymd {
                        continue;
                    }
                }
                if let Some(a) = agg_by_pool.get_mut(rec.pool.as_str()) {
                    a.input = a.input.saturating_add(rec.input_tokens);
                    a.cache = a.cache.saturating_add(rec.cache_read_tokens);
                    a.output = a.output.saturating_add(rec.output_tokens);
                    a.turns = a.turns.saturating_add(rec.turns);
                    a.drops = a.drops.saturating_add(rec.cache_drop_count);
                    a.usd += rec.equiv_usd;
                }
            }
        }

        let mut burn_5m_by_pool: HashMap<&str, u64> = HashMap::new();
        for ev in &self.events {
            if ev.ts >= cutoff_5m {
                let tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                *burn_5m_by_pool.entry(ev.pool.as_str()).or_insert(0) += tot;
            }
        }

        let mut map = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let mut running_count = 0u32;
            let mut attention_count = 0u32;

            for flow in &flows {
                let mut best_state: Option<&str> = None;
                let mut matched_instance = false;
                for inst in &flow.instances {
                    if inst.pool == pool {
                        matched_instance = true;
                        let replace = best_state
                            .map(|cur| {
                                work_state_priority(&inst.work_state) > work_state_priority(cur)
                            })
                            .unwrap_or(true);
                        if replace {
                            best_state = Some(inst.work_state.as_str());
                        }
                    }
                }
                if !matched_instance && flow.pool == pool {
                    best_state = Some(flow.work_state.as_str());
                }
                if let Some(st) = best_state {
                    match st {
                        "running" => running_count = running_count.saturating_add(1),
                        "waiting_input" | "waiting_approval" | "possibly_stalled" | "stalled" => {
                            attention_count = attention_count.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }

            let burn_rate_tpm = if running_count > 0 {
                burn_5m_by_pool.get(pool).copied().unwrap_or(0) as f64 / 5.0
            } else {
                0.0
            };

            let a = &agg_by_pool[pool];
            let total_tokens = a.input.saturating_add(a.cache).saturating_add(a.output);
            let hit_den = a.input.saturating_add(a.cache);
            let cache_hit_pct = if hit_den > 0 {
                (a.cache as f64 / hit_den as f64) * 100.0
            } else {
                0.0
            };

            map.insert(
                pool.to_string(),
                PoolBadge {
                    pool: pool.to_string(),
                    has_data: a.turns > 0,
                    total_tokens,
                    cache_hit_pct,
                    equiv_usd: a.usd,
                    cache_drop_count: a.drops,
                    turns: a.turns,
                    running_count,
                    attention_count,
                    burn_rate_tpm,
                },
            );
        }
        map
    }

    pub fn live_work_summary(&self) -> LiveWorkSummary {
        let now = now_unix_secs();
        let cutoff_5m = now - 300.0;
        let mut burn_5m_by_pool: HashMap<&str, u64> = HashMap::new();
        for ev in &self.events {
            if ev.ts >= cutoff_5m {
                let tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                *burn_5m_by_pool.entry(ev.pool.as_str()).or_insert(0) += tot;
            }
        }

        #[derive(Clone)]
        struct SummaryCandidate {
            title: String,
            work_state: String,
            action_label: String,
            state_secs: u64,
            burn_rate_tpm: f64,
            error_streak: u32,
            model_id: String,
        }

        let flows = self.build_session_flows("all", Some(now - FIVE_HOURS_SECS));
        let mut seen_sids: HashSet<String> = HashSet::new();
        let mut candidates: Vec<SummaryCandidate> = Vec::with_capacity(flows.len() + 4);
        let mut pool_cands: HashMap<String, Vec<SummaryCandidate>> = HashMap::from([
            ("ag_gem".to_string(), Vec::new()),
            ("ag_cg".to_string(), Vec::new()),
        ]);

        for f in flows {
            seen_sids.insert(f.session_id.clone());
            for inst in &f.instances {
                seen_sids.insert(inst.session_id.clone());
            }

            for pool in ["ag_gem", "ag_cg"] {
                let mut best_inst: Option<&SessionInstanceNode> = None;
                for inst in &f.instances {
                    if inst.pool == pool {
                        let replace = best_inst
                            .map(|cur| {
                                work_state_priority(&inst.work_state)
                                    > work_state_priority(&cur.work_state)
                                    || (work_state_priority(&inst.work_state)
                                        == work_state_priority(&cur.work_state)
                                        && inst.state_secs < cur.state_secs)
                            })
                            .unwrap_or(true);
                        if replace {
                            best_inst = Some(inst);
                        }
                    }
                }
                if let Some(inst) = best_inst {
                    let mid = inst
                        .models
                        .first()
                        .map(|m| m.model_id.clone())
                        .unwrap_or_else(|| f.primary_model.clone());
                    let rate = if inst.work_state == "running" {
                        inst.burn_rate_tpm
                    } else {
                        0.0
                    };
                    pool_cands.entry(pool.to_string()).or_default().push(
                        SummaryCandidate {
                            title: f.title.clone(),
                            work_state: inst.work_state.clone(),
                            action_label: inst.action_label.clone(),
                            state_secs: inst.state_secs,
                            burn_rate_tpm: rate,
                            error_streak: inst.error_streak,
                            model_id: mid,
                        },
                    );
                } else if f.instances.is_empty() && f.pool == pool {
                    let rate = if f.work_state == "running" {
                        f.burn_rate_tpm
                    } else {
                        0.0
                    };
                    pool_cands.entry(pool.to_string()).or_default().push(
                        SummaryCandidate {
                            title: f.title.clone(),
                            work_state: f.work_state.clone(),
                            action_label: f.action_label.clone(),
                            state_secs: f.state_secs,
                            burn_rate_tpm: rate,
                            error_streak: f.error_streak,
                            model_id: f.primary_model.clone(),
                        },
                    );
                }
            }

            let flow_rate = if f.work_state == "running" {
                f.burn_rate_tpm
            } else {
                0.0
            };
            candidates.push(SummaryCandidate {
                title: f.title,
                work_state: f.work_state,
                action_label: f.action_label,
                state_secs: f.state_secs,
                burn_rate_tpm: flow_rate,
                error_streak: f.error_streak,
                model_id: f.primary_model,
            });
        }

        // 补充尚未产生首条 token 事件但已写入 USER_INPUT 的实时会话
        for (sid, rt) in &self.session_runtime {
            let root = self.resolve_root_session(sid);
            if seen_sids.contains(sid) || seen_sids.contains(root) {
                continue;
            }
            if let Some(db) = self.summary_cache.rows.get(sid) {
                if db.nesting_depth > 0 || db.parent_id.is_some() {
                    continue;
                }
            }
            let db_row = self.summary_cache.rows.get(sid);
            let not_fully_idle = db_row.map(|r| r.not_fully_idle).unwrap_or(false);
            let is_blocked_for_user = db_row.map(|r| r.is_blocked_for_user).unwrap_or(false);
            let (st, act, secs) =
                derive_instance_work_state(Some(rt), not_fully_idle, is_blocked_for_user, 0.0, now);
            if st == "idle" {
                continue;
            }
            seen_sids.insert(sid.clone());
            let short_raw: String = sid.chars().take(4).collect();
            let title = self
                .summary_cache
                .rows
                .get(sid)
                .and_then(|r| r.title.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| self.session_titles.get(sid).cloned())
                .unwrap_or_else(|| format!("任务 #{short_raw}"));
            let mid = self
                .session_last_model
                .get(sid)
                .cloned()
                .unwrap_or_default();
            let pool = if mid.is_empty() {
                "ag_gem".to_string()
            } else {
                classify_model_pool(&mid).to_string()
            };
            let cand = SummaryCandidate {
                title,
                work_state: st,
                action_label: act,
                state_secs: secs,
                burn_rate_tpm: 0.0,
                error_streak: rt.error_streak,
                model_id: mid,
            };
            pool_cands.entry(pool).or_default().push(cand.clone());
            candidates.push(cand);
        }

        let mut by_source: HashMap<String, PoolLiveState> = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let mut list = pool_cands.remove(pool).unwrap_or_default();
            let mut p_run = 0u32;
            let mut p_wait = 0u32;
            let mut p_stall = 0u32;
            let mut p_done = 0u32;
            for c in &list {
                match c.work_state.as_str() {
                    "running" => p_run = p_run.saturating_add(1),
                    "waiting_input" | "waiting_approval" | "possibly_stalled" => {
                        p_wait = p_wait.saturating_add(1)
                    }
                    "stalled" => p_stall = p_stall.saturating_add(1),
                    "just_done" => p_done = p_done.saturating_add(1),
                    _ => {}
                }
            }
            list.sort_by(|a, b| {
                work_state_priority(&b.work_state)
                    .cmp(&work_state_priority(&a.work_state))
                    .then_with(|| a.state_secs.cmp(&b.state_secs))
            });
            let (p_top_state, p_top_action, p_top_secs, p_active_model) =
                if let Some(top) = list.first() {
                    let active_m = if p_run > 0 || p_wait > 0 || p_stall > 0 {
                        simplify_model_short_name(&top.model_id)
                    } else {
                        String::new()
                    };
                    (
                        top.work_state.clone(),
                        top.action_label.clone(),
                        top.state_secs,
                        active_m,
                    )
                } else {
                    (
                        "idle".to_string(),
                        "已静默".to_string(),
                        0,
                        String::new(),
                    )
                };
            let p_burn_rate_tpm = if p_run > 0 {
                burn_5m_by_pool.get(pool).copied().unwrap_or(0) as f64 / 5.0
            } else {
                0.0
            };
            let p_tooltip_lines: Vec<String> = list
                .iter()
                .filter(|c| c.work_state != "idle")
                .take(4)
                .map(|c| {
                    let short_title = truncate_short_title(&c.title, 18);
                    let rate = if c.work_state == "running" {
                        format_compact_tpm(c.burn_rate_tpm)
                    } else {
                        String::new()
                    };
                    if rate.is_empty() {
                        format!("{short_title} · {}", c.action_label)
                    } else {
                        format!("{short_title} · {} · {rate}", c.action_label)
                    }
                })
                .collect();

            by_source.insert(
                pool.to_string(),
                PoolLiveState {
                    pool: pool.to_string(),
                    top_state: p_top_state,
                    running_count: p_run,
                    waiting_count: p_wait,
                    stalled_count: p_stall,
                    just_done_count: p_done,
                    top_action: p_top_action,
                    top_state_secs: p_top_secs,
                    active_model: p_active_model,
                    burn_rate_tpm: p_burn_rate_tpm,
                    tooltip_lines: p_tooltip_lines,
                },
            );
        }

        let mut running_count = 0u32;
        let mut attention_count = 0u32;
        let mut just_done_count = 0u32;
        let mut error_streak_count = 0u32;

        for c in &candidates {
            match c.work_state.as_str() {
                "running" => running_count = running_count.saturating_add(1),
                "waiting_input" | "waiting_approval" | "possibly_stalled" | "stalled" => {
                    attention_count = attention_count.saturating_add(1);
                }
                "just_done" => just_done_count = just_done_count.saturating_add(1),
                _ => {}
            }
            if c.error_streak > 0 && c.work_state != "idle" {
                error_streak_count = error_streak_count.saturating_add(1);
            }
        }

        let total_burn_rate_tpm = if running_count > 0 {
            by_source.values().map(|p| p.burn_rate_tpm).sum()
        } else {
            0.0
        };

        candidates.sort_by(|a, b| {
            work_state_priority(&b.work_state)
                .cmp(&work_state_priority(&a.work_state))
                .then_with(|| a.state_secs.cmp(&b.state_secs))
        });

        let (top_state, top_action, top_state_secs, top_title) =
            if let Some(top) = candidates.first() {
                (
                    top.work_state.clone(),
                    top.action_label.clone(),
                    top.state_secs,
                    truncate_short_title(&top.title, 20),
                )
            } else {
                (
                    "idle".to_string(),
                    "已静默".to_string(),
                    0,
                    String::new(),
                )
            };

        let tooltip_lines: Vec<String> = candidates
            .iter()
            .filter(|c| c.work_state != "idle")
            .take(4)
            .map(|c| {
                let short_title = truncate_short_title(&c.title, 18);
                let rate = if c.work_state == "running" {
                    format_compact_tpm(c.burn_rate_tpm)
                } else {
                    String::new()
                };
                if rate.is_empty() {
                    format!("{short_title} · {}", c.action_label)
                } else {
                    format!("{short_title} · {} · {rate}", c.action_label)
                }
            })
            .collect();

        LiveWorkSummary {
            running_count,
            attention_count,
            just_done_count,
            error_streak_count,
            total_burn_rate_tpm,
            top_state,
            top_action,
            top_state_secs,
            top_title,
            tooltip_lines,
            by_source,
        }
    }

    fn resolve_root_session<'a>(&'a self, sid: &'a str) -> &'a str {
        let mut cur = sid;
        let mut steps = 0usize;
        while steps < 8 {
            let Some(parent) = self.child_to_parent.get(cur) else {
                break;
            };
            if parent.as_str() == sid || parent.as_str() == cur {
                break;
            }
            cur = parent.as_str();
            steps += 1;
        }
        cur
    }

    fn build_session_flows(&self, norm_pool: &str, cutoff_ts: Option<f64>) -> Vec<SessionFlowRow> {
        let now = now_unix_secs();
        let cutoff_5m = now - 300.0;
        let mut by_root: HashMap<String, Vec<&TokenEvent>> = HashMap::new();
        for ev in &self.events {
            if let Some(c) = cutoff_ts {
                if ev.ts < c {
                    continue;
                }
            }
            let root = self.resolve_root_session(&ev.session_id).to_string();
            by_root.entry(root).or_default().push(ev);
        }

        let mut rows = Vec::new();
        for (root_id, mut evs) in by_root {
            if let Some(db_row) = self.summary_cache.rows.get(&root_id) {
                if db_row.nesting_depth > 0 || db_row.parent_id.is_some() {
                    continue;
                }
            }
            evs.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
            let Some(last_ev) = evs.last().copied() else {
                continue;
            };

            struct SliceAgg {
                turns: u32,
                inp: u64,
                cr: u64,
                out: u64,
                last_ctx: u64,
                last_ts: f64,
            }
            struct ChildAgg {
                turns: u32,
                inp: u64,
                cr: u64,
                out: u64,
                tokens_5m: u64,
                last_ts: f64,
                last_ev: Option<(f64, u64, u64, String)>,
                last_real_ev: Option<(f64, u64, u64, String)>,
                pool_tokens: HashMap<String, u64>,
                by_model: HashMap<String, SliceAgg>,
            }
            let mut root_by_m: HashMap<String, SliceAgg> = HashMap::new();
            let mut root_turns = 0u32;
            let mut root_in = 0u64;
            let mut root_cr = 0u64;
            let mut root_out = 0u64;
            let mut root_tokens_5m = 0u64;
            let mut root_last_ts = 0.0_f64;
            let mut root_last_ev: Option<(f64, u64, u64, String)> = None;
            let mut root_last_real_ev: Option<(f64, u64, u64, String)> = None;
            let mut root_pool_tokens: HashMap<String, u64> = HashMap::new();
            let mut task_pool_tokens: HashMap<String, u64> = HashMap::new();
            let mut child_by_sid: HashMap<String, ChildAgg> = HashMap::new();
            let mut total_in = 0u64;
            let mut total_cr = 0u64;
            let mut total_out = 0u64;
            let mut total_tokens_5m = 0u64;
            let mut active_secs_f = 0.0_f64;

            for (idx, ev) in evs.iter().enumerate() {
                let ev_tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                total_in = total_in.saturating_add(ev.input_tokens);
                total_cr = total_cr.saturating_add(ev.cache_read_tokens);
                total_out = total_out.saturating_add(ev.output_tokens);
                if ev.ts >= cutoff_5m {
                    total_tokens_5m = total_tokens_5m.saturating_add(ev_tot);
                }
                if ev_tot > 0 {
                    *task_pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                }
                if idx > 0 {
                    let dt = ev.ts - evs[idx - 1].ts;
                    if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                        active_secs_f += dt;
                    }
                }
                if ev.session_id == root_id {
                    root_turns = root_turns.saturating_add(1);
                    root_in = root_in.saturating_add(ev.input_tokens);
                    root_cr = root_cr.saturating_add(ev.cache_read_tokens);
                    root_out = root_out.saturating_add(ev.output_tokens);
                    if ev.ts >= cutoff_5m {
                        root_tokens_5m = root_tokens_5m.saturating_add(ev_tot);
                    }
                    if ev_tot > 0 {
                        *root_pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                    }
                    if ev.ts >= root_last_ts {
                        root_last_ts = ev.ts;
                    }
                    if root_last_ev.as_ref().is_none_or(|p| ev.ts >= p.0) {
                        root_last_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    if ev.model != "system-aux"
                        && ev.input_tokens.saturating_add(ev.cache_read_tokens) > 0
                        && root_last_real_ev.as_ref().is_none_or(|p| ev.ts >= p.0)
                    {
                        root_last_real_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    let s_agg = root_by_m.entry(ev.model.clone()).or_insert(SliceAgg {
                        turns: 0,
                        inp: 0,
                        cr: 0,
                        out: 0,
                        last_ctx: 0,
                        last_ts: 0.0,
                    });
                    s_agg.turns = s_agg.turns.saturating_add(1);
                    s_agg.inp = s_agg.inp.saturating_add(ev.input_tokens);
                    s_agg.cr = s_agg.cr.saturating_add(ev.cache_read_tokens);
                    s_agg.out = s_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= s_agg.last_ts {
                        s_agg.last_ts = ev.ts;
                        s_agg.last_ctx = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    }
                } else {
                    let c_agg = child_by_sid
                        .entry(ev.session_id.clone())
                        .or_insert_with(|| ChildAgg {
                            turns: 0,
                            inp: 0,
                            cr: 0,
                            out: 0,
                            tokens_5m: 0,
                            last_ts: 0.0,
                            last_ev: None,
                            last_real_ev: None,
                            pool_tokens: HashMap::new(),
                            by_model: HashMap::new(),
                        });
                    c_agg.turns = c_agg.turns.saturating_add(1);
                    c_agg.inp = c_agg.inp.saturating_add(ev.input_tokens);
                    c_agg.cr = c_agg.cr.saturating_add(ev.cache_read_tokens);
                    c_agg.out = c_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= cutoff_5m {
                        c_agg.tokens_5m = c_agg.tokens_5m.saturating_add(ev_tot);
                    }
                    if ev_tot > 0 {
                        *c_agg.pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                    }
                    if ev.ts >= c_agg.last_ts {
                        c_agg.last_ts = ev.ts;
                    }
                    if c_agg.last_ev.as_ref().is_none_or(|p| ev.ts >= p.0) {
                        c_agg.last_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    if ev.model != "system-aux"
                        && ev.input_tokens.saturating_add(ev.cache_read_tokens) > 0
                        && c_agg.last_real_ev.as_ref().is_none_or(|p| ev.ts >= p.0)
                    {
                        c_agg.last_real_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    let m_agg = c_agg.by_model.entry(ev.model.clone()).or_insert(SliceAgg {
                        turns: 0,
                        inp: 0,
                        cr: 0,
                        out: 0,
                        last_ctx: 0,
                        last_ts: 0.0,
                    });
                    m_agg.turns = m_agg.turns.saturating_add(1);
                    m_agg.inp = m_agg.inp.saturating_add(ev.input_tokens);
                    m_agg.cr = m_agg.cr.saturating_add(ev.cache_read_tokens);
                    m_agg.out = m_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= m_agg.last_ts {
                        m_agg.last_ts = ev.ts;
                        m_agg.last_ctx = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    }
                }
            }

            let primary_model = root_by_m
                .iter()
                .max_by(|a, b| {
                    let a_real = a.0 != "system-aux";
                    let b_real = b.0 != "system-aux";
                    let ta = a.1.inp.saturating_add(a.1.cr).saturating_add(a.1.out);
                    let tb = b.1.inp.saturating_add(b.1.cr).saturating_add(b.1.out);
                    a_real.cmp(&b_real).then_with(|| ta.cmp(&tb))
                })
                .map(|(m, _)| m.clone())
                .or_else(|| {
                    child_by_sid
                        .values()
                        .flat_map(|c| c.by_model.iter())
                        .max_by_key(|(_, s)| s.inp.saturating_add(s.cr).saturating_add(s.out))
                        .map(|(m, _)| m.clone())
                })
                .or_else(|| self.session_last_model.get(&root_id).cloned())
                .unwrap_or_else(|| "system-aux".to_string());

            let pool = classify_model_pool(&primary_model).to_string();
            let mut pool_list: Vec<(String, u64)> = task_pool_tokens.into_iter().collect();
            pool_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let pools_used: Vec<String> = pool_list.into_iter().map(|(p, _)| p).collect();

            if norm_pool != "all"
                && pool != norm_pool
                && !pools_used.iter().any(|p| p == norm_pool)
            {
                continue;
            }

            let primary_ctx = root_by_m
                .get(&primary_model)
                .map(|s| s.last_ctx)
                .or_else(|| {
                    root_by_m
                        .values()
                        .max_by(|a, b| {
                            a.last_ts
                                .partial_cmp(&b.last_ts)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .map(|s| s.last_ctx)
                })
                .unwrap_or_else(|| last_ev.input_tokens.saturating_add(last_ev.cache_read_tokens));
            let ctx_limit = infer_context_limit(&primary_model, &self.pricing);
            let ctx_pct =
                ((primary_ctx as f64 / ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);

            let subagent_count = child_by_sid.len() as u32;
            let mut breakdown: Vec<SessionModelSlice> = Vec::new();
            let mut instances: Vec<SessionInstanceNode> = Vec::new();

            let root_db = self.summary_cache.rows.get(&root_id);
            let root_rt = self.session_runtime.get(&root_id);
            let root_not_idle = root_db.map(|r| r.not_fully_idle).unwrap_or(false);
            let root_blocked = root_db.map(|r| r.is_blocked_for_user).unwrap_or(false);
            let (mut root_state, mut root_action, root_state_secs) =
                derive_instance_work_state(root_rt, root_not_idle, root_blocked, root_last_ts, now);
            let root_err_streak = root_rt.map(|r| r.error_streak).unwrap_or(0);
            let root_cache_drop = root_rt
                .map(|r| {
                    r.last_cache_drop_ts > 0.0
                        && (now - r.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS
                })
                .unwrap_or(false);
            let root_tps = root_rt.and_then(|r| r.last_output_tps);
            let root_pool = root_pool_tokens
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(p, _)| p)
                .unwrap_or_else(|| pool.clone());

            let mut root_slices: Vec<SessionModelSlice> = root_by_m
                .into_iter()
                .map(|(mid, s)| {
                    let tot = s.inp.saturating_add(s.cr).saturating_add(s.out);
                    let den = s.inp.saturating_add(s.cr);
                    let hit = if den > 0 {
                        (s.cr as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    SessionModelSlice {
                        display_name: format_model_display_name(&mid),
                        role_label: if mid == primary_model {
                            "主对话".to_string()
                        } else {
                            "主对话 · 辅助".to_string()
                        },
                        model_id: mid,
                        turns: s.turns,
                        input_tokens: s.inp,
                        cache_read_tokens: s.cr,
                        output_tokens: s.out,
                        total_tokens: tot,
                        cache_hit_pct: hit,
                    }
                })
                .collect();
            root_slices.sort_by(|a, b| {
                let a_main = a.model_id == primary_model;
                let b_main = b.model_id == primary_model;
                b_main
                    .cmp(&a_main)
                    .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            });
            breakdown.extend(root_slices.clone());

            let short_raw: String = root_id.chars().take(4).collect();
            let short_id = format!("#{short_raw}");

            let mut child_nodes: Vec<SessionInstanceNode> = Vec::new();
            let mut child_slices: Vec<SessionModelSlice> = Vec::new();
            let mut any_child_busy = false;
            let mut max_err_streak = root_err_streak;
            let mut any_cache_drop = root_cache_drop;

            for (cid, c_agg) in child_by_sid {
                let c_db = self.summary_cache.rows.get(&cid);
                let c_rt = self.session_runtime.get(&cid);
                let c_not_idle = c_db.map(|r| r.not_fully_idle).unwrap_or(false);
                let c_blocked = c_db.map(|r| r.is_blocked_for_user).unwrap_or(false);
                let (c_state, c_action, c_state_secs) =
                    derive_instance_work_state(c_rt, c_not_idle, c_blocked, c_agg.last_ts, now);
                let c_active = matches!(
                    c_state.as_str(),
                    "running" | "waiting_input" | "waiting_approval" | "possibly_stalled" | "stalled"
                );
                if c_active {
                    any_child_busy = true;
                }
                let c_err = c_rt.map(|r| r.error_streak).unwrap_or(0);
                max_err_streak = max_err_streak.max(c_err);
                let c_drop = c_rt
                    .map(|r| {
                        r.last_cache_drop_ts > 0.0
                            && (now - r.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS
                    })
                    .unwrap_or(false);
                any_cache_drop = any_cache_drop || c_drop;
                let c_tps = c_rt.and_then(|r| r.last_output_tps);

                let c_short_raw: String = cid.chars().take(4).collect();
                let c_short = format!("#{c_short_raw}");
                let c_label = c_db
                    .and_then(|r| r.agent_name.as_ref().or(r.title.as_ref()))
                    .cloned()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "子代理".to_string());

                let mut c_models: Vec<SessionModelSlice> = c_agg
                    .by_model
                    .into_iter()
                    .map(|(mid, s)| {
                        let tot = s.inp.saturating_add(s.cr).saturating_add(s.out);
                        let den = s.inp.saturating_add(s.cr);
                        let hit = if den > 0 {
                            (s.cr as f64 / den as f64) * 100.0
                        } else {
                            0.0
                        };
                        SessionModelSlice {
                            display_name: format_model_display_name(&mid),
                            role_label: format!("{c_label} {c_short}"),
                            model_id: mid,
                            turns: s.turns,
                            input_tokens: s.inp,
                            cache_read_tokens: s.cr,
                            output_tokens: s.out,
                            total_tokens: tot,
                            cache_hit_pct: hit,
                        }
                    })
                    .collect();
                c_models.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));

                if let Some(top_m) = c_models.first() {
                    let tot = c_agg.inp.saturating_add(c_agg.cr).saturating_add(c_agg.out);
                    let den = c_agg.inp.saturating_add(c_agg.cr);
                    let hit = if den > 0 {
                        (c_agg.cr as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    child_slices.push(SessionModelSlice {
                        model_id: top_m.model_id.clone(),
                        display_name: top_m.display_name.clone(),
                        role_label: format!("子代理 {c_short}"),
                        turns: c_agg.turns,
                        input_tokens: c_agg.inp,
                        cache_read_tokens: c_agg.cr,
                        output_tokens: c_agg.out,
                        total_tokens: tot,
                        cache_hit_pct: hit,
                    });
                }

                let c_pool = c_agg
                    .pool_tokens
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(p, _)| p)
                    .or_else(|| c_models.first().map(|m| classify_model_pool(&m.model_id).to_string()))
                    .unwrap_or_else(|| pool.clone());

                let c_tot = c_agg.inp.saturating_add(c_agg.cr).saturating_add(c_agg.out);
                let c_den = c_agg.inp.saturating_add(c_agg.cr);
                let c_hit = if c_den > 0 {
                    (c_agg.cr as f64 / c_den as f64) * 100.0
                } else {
                    0.0
                };
                let c_pick = c_agg.last_real_ev.or(c_agg.last_ev);
                let c_last_turn_hit_pct = c_pick.as_ref().and_then(|(_, inp, cr, _)| {
                    let den = inp.saturating_add(*cr);
                    (den > 0).then(|| (*cr as f64 / den as f64) * 100.0)
                });
                let c_ctx_tokens = c_pick
                    .as_ref()
                    .map(|(_, inp, cr, _)| inp.saturating_add(*cr))
                    .unwrap_or(0);
                let c_ctx_limit = c_pick
                    .as_ref()
                    .map(|(_, _, _, m)| infer_context_limit(m, &self.pricing))
                    .unwrap_or_else(|| infer_context_limit(&primary_model, &self.pricing));
                let c_ctx_pct =
                    ((c_ctx_tokens as f64 / c_ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);
                child_nodes.push(SessionInstanceNode {
                    kind: "subagent".to_string(),
                    label: c_label,
                    session_id: cid,
                    short_id: c_short,
                    pool: c_pool,
                    is_active: c_active,
                    burn_rate_tpm: if c_state == "running" {
                        c_agg.tokens_5m as f64 / 5.0
                    } else {
                        0.0
                    },
                    work_state: c_state,
                    action_label: c_action,
                    state_secs: c_state_secs,
                    last_output_tps: c_tps,
                    error_streak: c_err,
                    recent_cache_drop: c_drop,
                    turns: c_agg.turns,
                    total_tokens: c_tot,
                    cache_hit_pct: c_hit,
                    last_turn_hit_pct: c_last_turn_hit_pct,
                    context_tokens: c_ctx_tokens,
                    context_limit: c_ctx_limit,
                    context_pct: c_ctx_pct,
                    models: c_models,
                });
            }

            // 父子状态联动：若有子代理活跃且主对话末条工具包含 invoke_subagent，则主对话不报卡住
            if any_child_busy
                && root_rt
                    .map(|r| r.last_tool_names.iter().any(|t| t == "invoke_subagent"))
                    .unwrap_or(false)
            {
                root_state = "running".to_string();
                root_action = "等子代理".to_string();
            }
            let root_is_active = matches!(
                root_state.as_str(),
                "running" | "waiting_input" | "waiting_approval" | "possibly_stalled" | "stalled"
            );

            let r_pick = root_last_real_ev.or(root_last_ev);
            let root_last_turn_hit_pct = r_pick.as_ref().and_then(|(_, inp, cr, _)| {
                let den = inp.saturating_add(*cr);
                (den > 0).then(|| (*cr as f64 / den as f64) * 100.0)
            });

            if root_turns > 0 {
                let r_tot = root_in.saturating_add(root_cr).saturating_add(root_out);
                let r_den = root_in.saturating_add(root_cr);
                let r_hit = if r_den > 0 {
                    (root_cr as f64 / r_den as f64) * 100.0
                } else {
                    0.0
                };
                let r_ctx_tokens = r_pick
                    .as_ref()
                    .map(|(_, inp, cr, _)| inp.saturating_add(*cr))
                    .unwrap_or(primary_ctx);
                let r_ctx_limit = r_pick
                    .as_ref()
                    .map(|(_, _, _, m)| infer_context_limit(m, &self.pricing))
                    .unwrap_or(ctx_limit);
                let r_ctx_pct =
                    ((r_ctx_tokens as f64 / r_ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);
                instances.push(SessionInstanceNode {
                    kind: "main".to_string(),
                    label: "主对话".to_string(),
                    session_id: root_id.clone(),
                    short_id: short_id.clone(),
                    pool: root_pool,
                    is_active: root_is_active,
                    burn_rate_tpm: if root_state == "running" {
                        root_tokens_5m as f64 / 5.0
                    } else {
                        0.0
                    },
                    work_state: root_state.clone(),
                    action_label: root_action.clone(),
                    state_secs: root_state_secs,
                    last_output_tps: root_tps,
                    error_streak: root_err_streak,
                    recent_cache_drop: root_cache_drop,
                    turns: root_turns,
                    total_tokens: r_tot,
                    cache_hit_pct: r_hit,
                    last_turn_hit_pct: root_last_turn_hit_pct,
                    context_tokens: r_ctx_tokens,
                    context_limit: r_ctx_limit,
                    context_pct: r_ctx_pct,
                    models: root_slices,
                });
            }

            child_slices.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));
            breakdown.extend(child_slices);
            child_nodes.sort_by(|a, b| {
                work_state_priority(&b.work_state)
                    .cmp(&work_state_priority(&a.work_state))
                    .then_with(|| b.is_active.cmp(&a.is_active))
                    .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            });
            instances.extend(child_nodes);

            // 聚合主任务状态：waiting_input > waiting_approval > stalled > running > just_done > idle
            let mut flow_state = root_state.clone();
            let mut flow_action = root_action.clone();
            let mut flow_secs = root_state_secs;
            let mut flow_tps = root_tps;

            if let Some(best) = instances.iter().max_by(|a, b| {
                work_state_priority(&a.work_state)
                    .cmp(&work_state_priority(&b.work_state))
                    .then_with(|| b.state_secs.cmp(&a.state_secs))
            }) {
                flow_state = best.work_state.clone();
                flow_action = best.action_label.clone();
                flow_secs = best.state_secs;
                if best.last_output_tps.is_some() {
                    flow_tps = best.last_output_tps;
                }
            }

            let workspace_name = root_db.and_then(|r| r.workspace_name.clone());
            let title = root_db
                .and_then(|r| r.title.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| self.session_titles.get(&root_id).cloned())
                .unwrap_or_else(|| format!("任务 {short_id}"));
            let total_tokens = total_in.saturating_add(total_cr).saturating_add(total_out);
            let hit_denom = total_in.saturating_add(total_cr);
            let cache_hit_pct = if hit_denom > 0 {
                (total_cr as f64 / hit_denom as f64) * 100.0
            } else {
                0.0
            };

            let flow_last_turn_hit_pct = root_last_turn_hit_pct.or_else(|| {
                let d = last_ev.input_tokens.saturating_add(last_ev.cache_read_tokens);
                (d > 0).then(|| (last_ev.cache_read_tokens as f64 / d as f64) * 100.0)
            });

            rows.push(SessionFlowRow {
                session_id: root_id,
                short_id,
                title,
                workspace_name,
                last_ts: last_ev.ts,
                is_active: root_is_active || any_child_busy,
                pool,
                pools_used,
                burn_rate_tpm: if flow_state == "running" {
                    total_tokens_5m as f64 / 5.0
                } else {
                    0.0
                },
                work_state: flow_state,
                action_label: flow_action,
                state_secs: flow_secs,
                last_output_tps: flow_tps,
                error_streak: max_err_streak,
                recent_cache_drop: any_cache_drop,
                primary_display: format_model_display_name(&primary_model),
                thinking_level: extract_thinking_level(&primary_model),
                primary_model,
                subagent_count,
                turns: evs.len() as u32,
                active_secs: active_secs_f.round() as u64,
                input_tokens: total_in,
                cache_read_tokens: total_cr,
                output_tokens: total_out,
                total_tokens,
                cache_hit_pct,
                last_turn_hit_pct: flow_last_turn_hit_pct,
                context_tokens: primary_ctx,
                context_limit: ctx_limit,
                context_pct: ctx_pct,
                breakdown,
                instances,
            });
        }

        rows.sort_by(|a, b| {
            b.last_ts
                .partial_cmp(&a.last_ts)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        rows.truncate(24);
        rows
    }

    fn build_pool_caps_pair(
        &self,
    ) -> (
        HashMap<String, PoolCapacitySummary>,
        HashMap<String, PoolCapacitySummary>,
    ) {
        let caps_5h = self.build_pool_caps_map_with_5h(false, None);
        let caps_wk = self.build_pool_caps_map_with_5h(true, Some(&caps_5h));
        (caps_5h, caps_wk)
    }

    fn build_pool_caps_map(&self, is_weekly: bool) -> HashMap<String, PoolCapacitySummary> {
        if is_weekly {
            let caps_5h = self.build_pool_caps_map_with_5h(false, None);
            self.build_pool_caps_map_with_5h(true, Some(&caps_5h))
        } else {
            self.build_pool_caps_map_with_5h(false, None)
        }
    }

    fn build_pool_caps_map_with_5h(
        &self,
        is_weekly: bool,
        caps_5h_map: Option<&HashMap<String, PoolCapacitySummary>>,
    ) -> HashMap<String, PoolCapacitySummary> {
        let now = now_unix_secs();
        let cutoff_7d = now - SEVEN_DAYS_SECS;
        let calib_map = if is_weekly {
            &self.calib.weekly_models
        } else {
            &self.calib.models
        };
        let ready_fn = if is_weekly {
            is_weekly_calib_ready
        } else {
            is_calib_ready
        };
        let mut pool_caps = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let plan_state = self
                .calib
                .pool_plans
                .get(pool)
                .cloned()
                .unwrap_or_default();
            let base = Self::pool_base_info_in(calib_map, pool, is_weekly);
            let mut total_samples = 0u32;
            let mut total_sum_pct = 0.0_f64;
            let mut total_sum_pct_usd = 0.0_f64;
            let mut total_sum_weighted = 0.0_f64;
            let mut total_sum_usd = 0.0_f64;
            for (mid, c) in calib_map {
                if classify_model_pool(mid) == pool {
                    total_samples = total_samples.saturating_add(c.samples);
                    total_sum_pct += c.sum_pct;
                    total_sum_pct_usd += c.sum_pct_usd;
                    total_sum_weighted += c.sum_weighted;
                    total_sum_usd += c.sum_usd;
                }
            }
            let cap_pool_key = if is_weekly {
                format!("{pool}_wk")
            } else {
                pool.to_string()
            };
            let recent_all = self.calib.recent_samples.get(&cap_pool_key);
            let is_first_epoch = plan_state.epoch <= 1;
            let sample_in_plan = |s: &PoolCapSample| -> bool {
                let s_plan = s.plan.trim();
                let cur_plan = plan_state.plan.trim();
                let plan_matches = if cur_plan.is_empty() {
                    is_first_epoch
                } else if is_first_epoch {
                    s_plan.is_empty() || s_plan.eq_ignore_ascii_case(cur_plan)
                } else {
                    !s_plan.is_empty() && s_plan.eq_ignore_ascii_case(cur_plan)
                };
                plan_matches
                    && (is_first_epoch
                        || plan_state.since_ts <= 0.0
                        || s.ts >= plan_state.since_ts - 1.0)
            };
            if plan_state.epoch >= 2 && !plan_state.plan.is_empty() {
                // 新纪元：容量校准只看本纪元样本，不混入旧套餐的模型校准总量
                let rs = recent_all.map(|v| v.as_slice()).unwrap_or(&[]);
                let epoch_samples: Vec<&PoolCapSample> = rs
                    .iter()
                    .filter(|s| s.delta_pct > 0.0 && sample_in_plan(s))
                    .collect();
                total_samples = epoch_samples.len() as u32;
                total_sum_pct = epoch_samples.iter().map(|s| s.delta_pct).sum();
            } else if let Some(rs) = recent_all {
                let r_cnt = rs.len() as u32;
                let r_pct: f64 = rs.iter().map(|s| s.delta_pct.max(0.0)).sum();
                total_samples = total_samples.max(r_cnt);
                total_sum_pct = total_sum_pct.max(r_pct);
            }

            let pool_ready = ready_fn(total_samples, total_sum_pct);
            let mut est_capacity_tokens: Option<f64> = None;
            let mut est_capacity_usd: Option<f64> = None;
            let mut baseline_model: Option<String> = None;
            let mut n_7d_samples: u32 = if pool_ready { total_samples } else { 0 };

            if pool_ready {
                let mut active_samples: Vec<&PoolCapSample> = recent_all
                    .map(|rs| {
                        rs.iter()
                            .filter(|s| {
                                s.delta_pct > 0.0 && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                            })
                            .filter(|s| s.ts >= cutoff_7d)
                            .filter(|s| sample_in_plan(s))
                            .collect()
                    })
                    .unwrap_or_default();
                let active_sum_pct_7d: f64 = active_samples.iter().map(|s| s.delta_pct).sum();
                if active_samples.len() < 3 || active_sum_pct_7d < 2.0 {
                    if let Some(rs) = recent_all {
                        active_samples = rs
                            .iter()
                            .filter(|s| {
                                s.delta_pct > 0.0
                                    && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                    && sample_in_plan(s)
                            })
                            .collect();
                    }
                }

                let active_sum_pct: f64 = active_samples.iter().map(|s| s.delta_pct).sum();
                if active_samples.len() >= 3 && active_sum_pct >= 2.0 {
                    n_7d_samples = active_samples.len() as u32;
                    let (tok_est, usd_est) = estimate_trimmed_pool_cap(&active_samples, is_weekly);
                    if tok_est.is_some() {
                        est_capacity_tokens = tok_est;
                    }
                    if usd_est.is_some() {
                        est_capacity_usd = usd_est;
                    }
                    baseline_model = if plan_state.epoch >= 2 {
                        Some("多模型综合估算".to_string())
                    } else {
                        base.as_ref()
                            .map(|(_, mid)| format_model_display_name(mid))
                            .or_else(|| Some("多模型综合估算".to_string()))
                    };
                }

                if est_capacity_tokens.is_none() && plan_state.epoch < 2 {
                    let (legacy_tok, legacy_disp, legacy_raw) = if let Some((tpp, mid)) = base {
                        (
                            Some(tpp * 100.0),
                            Some(format_model_display_name(&mid)),
                            Some(mid),
                        )
                    } else if total_sum_weighted > 0.0 && total_sum_pct > 0.0 {
                        (
                            Some((total_sum_weighted / total_sum_pct) * 100.0),
                            Some("多模型综合估算".to_string()),
                            None,
                        )
                    } else {
                        (None, None, None)
                    };
                    est_capacity_tokens = legacy_tok;
                    if baseline_model.is_none() {
                        baseline_model = legacy_disp;
                    }
                    if est_capacity_usd.is_none() {
                        if let Some(cap_tok) = legacy_tok.filter(|&v| v > 0.0) {
                            if total_sum_usd > 0.0 && total_sum_pct_usd >= 2.0 {
                                est_capacity_usd = Some((total_sum_usd / total_sum_pct_usd) * 100.0);
                            } else if let Some(ref raw_mid) = legacy_raw {
                                let (input_per_m, _, _) =
                                    model_rates_with_pricing(&self.pricing, raw_mid);
                                est_capacity_usd = Some((cap_tok / 1_000_000.0) * input_per_m);
                            } else {
                                let mut sum_w = 0.0_f64;
                                let mut sum_usd = 0.0_f64;
                                for ev in &self.events {
                                    if ev.pool == pool {
                                        sum_w += weighted_equiv_tokens(
                                            ev.input_tokens,
                                            ev.cache_read_tokens,
                                            ev.output_tokens,
                                        );
                                        sum_usd += estimate_event_usd_with_pricing(
                                            &self.pricing,
                                            &ev.model,
                                            ev.input_tokens,
                                            ev.cache_read_tokens,
                                            ev.output_tokens,
                                        );
                                    }
                                }
                                if sum_w <= 0.0 {
                                    for rec in &self.history.daily_records {
                                        if rec.pool == pool {
                                            sum_w += weighted_equiv_tokens(
                                                rec.input_tokens,
                                                rec.cache_read_tokens,
                                                rec.output_tokens,
                                            );
                                            sum_usd += rec.equiv_usd;
                                        }
                                    }
                                }
                                if sum_w > 0.0 && sum_usd > 0.0 {
                                    est_capacity_usd = Some((sum_usd / sum_w) * cap_tok);
                                } else {
                                    let fallback_rate =
                                        if pool == "ag_cg" { 3.0 } else { 1.25 };
                                    est_capacity_usd =
                                        Some((cap_tok / 1_000_000.0) * fallback_rate);
                                }
                            }
                        }
                    }
                }
            }

            let today_ymd = unix_secs_to_ymd(now);
            let mut daily_series: Vec<DailyCapPoint> = {
                let fallback_hist_plan = plan_state
                    .history
                    .first()
                    .map(|p| p.plan.trim().to_ascii_uppercase())
                    .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(&plan_state.plan))
                    .unwrap_or_else(|| "历史".to_string());
                let mut daily_map: BTreeMap<(String, String), DailyPoolCap> = BTreeMap::new();
                for cap in &self.history.daily_pool_caps {
                    if cap.pool != cap_pool_key {
                        continue;
                    }
                    let trimmed_plan = cap.plan.trim();
                    let resolved_plan = if !trimmed_plan.is_empty() {
                        trimmed_plan.to_ascii_uppercase()
                    } else if is_first_epoch {
                        plan_state.plan.trim().to_ascii_uppercase()
                    } else {
                        fallback_hist_plan.clone()
                    };
                    let key = (cap.date_ymd.clone(), resolved_plan.clone());
                    let agg = daily_map.entry(key).or_insert_with(|| DailyPoolCap {
                        date_ymd: cap.date_ymd.clone(),
                        pool: cap.pool.clone(),
                        sum_weighted: 0.0,
                        sum_usd: 0.0,
                        sum_pct: 0.0,
                        samples: 0,
                        plan: resolved_plan,
                    });
                    agg.sum_weighted += cap.sum_weighted;
                    agg.sum_usd += cap.sum_usd;
                    agg.sum_pct += cap.sum_pct;
                    agg.samples = agg.samples.saturating_add(cap.samples);
                }
                let days: Vec<((String, String), DailyPoolCap)> = daily_map.into_iter().collect();
                let sample_matches_day_plan = |s: &PoolCapSample, target_plan: &str| -> bool {
                    let sp = s.plan.trim();
                    if target_plan == "历史" {
                        return sp.is_empty();
                    }
                    let plan_ok = if is_first_epoch && target_plan.eq_ignore_ascii_case(&plan_state.plan) {
                        sp.is_empty() || sp.eq_ignore_ascii_case(target_plan)
                    } else {
                        sp.eq_ignore_ascii_case(target_plan)
                    };
                    if !plan_ok {
                        return false;
                    }
                    if !is_first_epoch
                        && target_plan.eq_ignore_ascii_case(&plan_state.plan)
                        && plan_state.since_ts > 0.0
                    {
                        return s.ts >= plan_state.since_ts - 1.0;
                    }
                    true
                };
                let mut pts = Vec::with_capacity(days.len());
                for i in 0..days.len() {
                    let cap = &days[i].1;
                    let date_ymd = &cap.date_ymd;
                    if cap.samples == 0 || cap.sum_pct <= 0.0 || cap.sum_weighted <= 0.0 {
                        continue;
                    }
                    let day_end_ts = end_of_ymd_unix_secs(date_ymd);
                    let rolling_samples: Vec<&PoolCapSample> = match (recent_all, day_end_ts) {
                        (Some(rs), Some(end_ts)) => {
                            let win_start = end_ts - SEVEN_DAYS_SECS;
                            rs.iter()
                                .filter(|s| {
                                    s.delta_pct > 0.0
                                        && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                        && s.ts <= end_ts
                                        && s.ts >= win_start
                                        && sample_matches_day_plan(s, &cap.plan)
                                })
                                .collect()
                        }
                        _ => Vec::new(),
                    };
                    let (mut est_tok_opt, mut est_usd_opt) =
                        estimate_trimmed_pool_cap(&rolling_samples, is_weekly);
                    let mut win_samples: u32 = if est_tok_opt.is_some() {
                        (rolling_samples.len() as u32).max(cap.samples)
                    } else {
                        0
                    };

                    if est_tok_opt.is_none() {
                        let is_today_sparse =
                            date_ymd == &today_ymd && cap.samples <= 1 && cap.sum_pct < 0.3;
                        let cur_date = NaiveDate::parse_from_str(date_ymd, "%Y-%m-%d").ok();
                        let mut m_w = 0.0_f64;
                        let mut m_usd = 0.0_f64;
                        let mut m_pct = 0.0_f64;
                        let mut m_samples = 0u32;
                        for (_, prev_cap) in &days[..=i] {
                            let within_7d = match (
                                cur_date,
                                NaiveDate::parse_from_str(&prev_cap.date_ymd, "%Y-%m-%d").ok(),
                            ) {
                                (Some(cd), Some(pd)) => {
                                    let diff = (cd - pd).num_days();
                                    (0..=6).contains(&diff)
                                }
                                _ => prev_cap.date_ymd == *date_ymd,
                            };
                            if within_7d
                                && prev_cap.plan == cap.plan
                                && prev_cap.samples > 0
                                && prev_cap.sum_pct > 0.0
                                && prev_cap.sum_weighted > 0.0
                            {
                                m_w += prev_cap.sum_weighted;
                                m_usd += prev_cap.sum_usd;
                                m_pct += prev_cap.sum_pct;
                                m_samples = m_samples.saturating_add(prev_cap.samples);
                            }
                        }
                        if (!is_today_sparse || m_pct >= 0.3 || m_samples >= 2)
                            && m_pct > 0.0
                            && m_w > 0.0
                        {
                            est_tok_opt = Some((m_w / m_pct) * 100.0);
                            if m_usd > 0.0 {
                                est_usd_opt = Some((m_usd / m_pct) * 100.0);
                            }
                            win_samples = m_samples.max(cap.samples);
                        }
                    }

                    let Some(est) = est_tok_opt.filter(|&v| v.is_finite() && v > 0.0) else {
                        continue;
                    };
                    pts.push(DailyCapPoint {
                        date_ymd: date_ymd.clone(),
                        est_capacity_tokens: Some(est),
                        est_capacity_usd: est_usd_opt.filter(|&v| v.is_finite() && v > 0.0),
                        samples: cap.samples,
                        window_samples: win_samples,
                        plan: cap.plan.clone(),
                    });
                }
                // 同一天跨套餐切换时只保留一个点：优先当前套餐，其次非占位历史套餐
                let current_plan = plan_state.plan.clone();
                let is_placeholder = |pl: &str| pl.trim().is_empty() || pl.trim() == "历史";
                let mut by_date: BTreeMap<String, DailyCapPoint> = BTreeMap::new();
                for p in pts {
                    let keep_new = match by_date.get(&p.date_ymd) {
                        None => true,
                        Some(existing) => {
                            if !current_plan.is_empty()
                                && existing.plan.eq_ignore_ascii_case(&current_plan)
                                && !p.plan.eq_ignore_ascii_case(&current_plan)
                            {
                                false
                            } else if !is_placeholder(&existing.plan) && is_placeholder(&p.plan) {
                                false
                            } else {
                                true
                            }
                        }
                    };
                    if keep_new {
                        by_date.insert(p.date_ymd.clone(), p);
                    }
                }
                by_date.into_values().collect()
            };

            let (ratio_5h_7d_k, window_ratio_sample_count) = if is_weekly {
                let filter_epoch = |vec: &Vec<(f64, f64, f64)>| -> Vec<(f64, f64)> {
                    vec.iter()
                        .filter(|(_, _, ts)| {
                            plan_state.epoch < 2
                                || plan_state.since_ts <= 0.0
                                || *ts >= plan_state.since_ts - 1.0
                        })
                        .map(|&(d5, d7, _)| (d5, d7))
                        .collect()
                };
                let win_pairs = self
                    .calib
                    .ratio_window_samples
                    .get(pool)
                    .map(filter_epoch)
                    .unwrap_or_default();
                let win_cnt = win_pairs.len() as u32;
                let win_k = if win_pairs.len() >= 2 {
                    estimate_weekly_ratio_k(&win_pairs).map(|(k, _)| k)
                } else {
                    None
                };
                let k = win_k.or_else(|| {
                    self.calib.ratio_5h_7d_samples.get(pool).and_then(|vec| {
                        let pairs = filter_epoch(vec);
                        estimate_weekly_ratio_k(&pairs).map(|(k, _)| k)
                    })
                });
                (k, win_cnt)
            } else {
                (None, 0)
            };

            if is_weekly && n_7d_samples < 15 {
                if let (Some(k), Some(cap_5h)) = (
                    ratio_5h_7d_k,
                    caps_5h_map.and_then(|m| m.get(pool)),
                ) {
                    let w_self = (n_7d_samples as f64) / (n_7d_samples as f64 + 8.0);
                    if let Some(tok_5h) = cap_5h.est_capacity_tokens.filter(|&v| v > 0.0) {
                        let derived_tok = tok_5h * k;
                        est_capacity_tokens = Some(match est_capacity_tokens {
                            Some(self_tok) if self_tok > 0.0 => {
                                w_self * self_tok + (1.0 - w_self) * derived_tok
                            }
                            _ => derived_tok,
                        });
                        if baseline_model.is_none() {
                            baseline_model = Some("5h/7d 联动估算".to_string());
                        }
                    }
                    if let Some(usd_5h) = cap_5h.est_capacity_usd.filter(|&v| v > 0.0) {
                        let derived_usd = usd_5h * k;
                        est_capacity_usd = Some(match est_capacity_usd {
                            Some(self_usd) if self_usd > 0.0 => {
                                w_self * self_usd + (1.0 - w_self) * derived_usd
                            }
                            _ => derived_usd,
                        });
                    }
                }
            }

            if let Some(last) = daily_series.last_mut() {
                if last.date_ymd == today_ymd
                    && (plan_state.plan.is_empty()
                        || last.plan.is_empty()
                        || last.plan.eq_ignore_ascii_case(&plan_state.plan))
                {
                    if let Some(top_tok) = est_capacity_tokens {
                        last.est_capacity_tokens = Some(top_tok);
                        last.window_samples = if n_7d_samples > 0 {
                            n_7d_samples.max(last.samples)
                        } else {
                            last.window_samples.max(last.samples)
                        };
                    }
                    if let Some(top_usd) = est_capacity_usd {
                        last.est_capacity_usd = Some(top_usd);
                    }
                }
            }

            let window_start_ymd = recent_all
                .and_then(|rs| {
                    rs.iter()
                        .filter(|s| {
                            s.delta_pct > 0.0
                                && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                && s.ts >= cutoff_7d
                                && sample_in_plan(s)
                        })
                        .min_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal))
                        .map(|s| {
                            if !s.date_ymd.trim().is_empty() {
                                s.date_ymd.clone()
                            } else {
                                unix_secs_to_ymd(s.ts)
                            }
                        })
                })
                .or_else(|| {
                    if total_samples > 0 {
                        recent_all.and_then(|rs| {
                            rs.iter()
                                .filter(|s| {
                                    s.delta_pct > 0.0
                                        && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                        && sample_in_plan(s)
                                })
                                .min_by(|a, b| {
                                    a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal)
                                })
                                .map(|s| {
                                    if !s.date_ymd.trim().is_empty() {
                                        s.date_ymd.clone()
                                    } else {
                                        unix_secs_to_ymd(s.ts)
                                    }
                                })
                        })
                    } else {
                        None
                    }
                });

            pool_caps.insert(
                pool.to_string(),
                PoolCapacitySummary {
                    pool: pool.to_string(),
                    est_capacity_tokens,
                    est_capacity_usd,
                    baseline_model,
                    total_samples,
                    total_sum_pct: (total_sum_pct * 100.0).round() / 100.0,
                    window_ratio_sample_count,
                    daily_series,
                    plan: plan_state.plan.clone(),
                    plan_epoch: plan_state.epoch,
                    plan_since_ts: if plan_state.since_ts > 0.0 {
                        Some(plan_state.since_ts)
                    } else {
                        None
                    },
                    plan_history: plan_state.history.clone(),
                    ratio_5h_7d_k,
                    window_start_ymd,
                },
            );
        }
        pool_caps
    }

    #[cfg(test)]
    pub fn build_insights(
        &self,
        pool_filter: &str,
        window_key: &str,
        granularity_key: &str,
    ) -> InsightsPayload {
        self.build_insights_payload(pool_filter, window_key, granularity_key, &HashMap::new())
    }

    pub fn build_insights_payload(
        &self,
        pool_filter: &str,
        window_key: &str,
        granularity_key: &str,
        pool_resets: &HashMap<&str, (Option<f64>, Option<f64>)>,
    ) -> InsightsPayload {
        let norm_pool = normalize_pool_key(pool_filter);
        let norm_win = normalize_window_key(window_key);
        let now = now_unix_secs();

        let use_fine_events = matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week")
            || matches!(granularity_key.trim(), "minute" | "hour");
        let resolved_granularity = match granularity_key.trim() {
            "minute" => "minute",
            "hour" => "hour",
            "day" => "day",
            "month" => "month",
            _ => match norm_win {
                "cycle_5h" | "5h" => "minute",
                "today" => "hour",
                "cycle_7d" | "week" | "month" => "day",
                _ => "month",
            },
        };

        let (event_cutoff, cycle_aligned) = match norm_win {
            "cycle_5h" => {
                if norm_pool != "all" {
                    if let Some(rst) = pool_resets.get(norm_pool).and_then(|r| r.0) {
                        if rst > now {
                            (Some((rst - FIVE_HOURS_SECS).min(now)), true)
                        } else {
                            (Some(now - FIVE_HOURS_SECS), false)
                        }
                    } else {
                        (Some(now - FIVE_HOURS_SECS), false)
                    }
                } else {
                    (Some(now - FIVE_HOURS_SECS), false)
                }
            }
            "5h" => (Some(now - FIVE_HOURS_SECS), false),
            "today" => (Some(today_start_unix_secs()), false),
            "cycle_7d" => {
                if norm_pool != "all" {
                    if let Some(rst) = pool_resets.get(norm_pool).and_then(|r| r.1) {
                        if rst > now {
                            (Some((rst - 7.0 * 86_400.0).min(now)), true)
                        } else {
                            (Some(now - 7.0 * 86_400.0), false)
                        }
                    } else {
                        (Some(now - 7.0 * 86_400.0), false)
                    }
                } else {
                    (Some(now - 7.0 * 86_400.0), false)
                }
            }
            "week" => (Some(now - 7.0 * 86_400.0), false),
            "month" => (Some(now - 30.0 * 86_400.0), false),
            _ => (None, false),
        };

        let ymd_cutoff = match norm_win {
            "cycle_5h" | "5h" | "today" => Some(Local::now().format("%Y-%m-%d").to_string()),
            "cycle_7d" | "week" => Some(week_start_ymd()),
            "month" => Some(month_start_ymd()),
            "year" => Some(year_start_ymd()),
            _ => None,
        };

        struct ModelAgg {
            pool: String,
            turns: u32,
            input: u64,
            cache: u64,
            output: u64,
            usd: f64,
        }
        let mut by_model: HashMap<String, ModelAgg> = HashMap::new();
        let mut total_in = 0u64;
        let mut total_cr = 0u64;
        let mut total_out = 0u64;
        let mut total_turns = 0u32;
        let mut total_drops = 0u32;
        let mut total_usd = 0.0_f64;
        let mut active_secs = 0u64;

        let sessions = self.build_session_flows(
            norm_pool,
            match norm_win {
                "cycle_5h" | "5h" | "today" | "cycle_7d" | "week" => event_cutoff,
                _ => None,
            },
        );
        let task_count = sessions.len() as u32;

        if matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week") {
            let cut = event_cutoff.unwrap_or(0.0);
            let mut ts_by_pool: HashMap<&str, Vec<f64>> = HashMap::new();
            for ev in &self.events {
                if ev.ts < cut || (norm_pool != "all" && ev.pool != norm_pool) {
                    continue;
                }
                total_in = total_in.saturating_add(ev.input_tokens);
                total_cr = total_cr.saturating_add(ev.cache_read_tokens);
                total_out = total_out.saturating_add(ev.output_tokens);
                total_turns = total_turns.saturating_add(1);
                if ev.is_cache_drop {
                    total_drops = total_drops.saturating_add(1);
                }
                let usd = estimate_event_usd_with_pricing(
                    &self.pricing,
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                total_usd += usd;
                let agg = by_model.entry(ev.model.clone()).or_insert_with(|| ModelAgg {
                    pool: ev.pool.clone(),
                    turns: 0,
                    input: 0,
                    cache: 0,
                    output: 0,
                    usd: 0.0,
                });
                agg.turns = agg.turns.saturating_add(1);
                agg.input = agg.input.saturating_add(ev.input_tokens);
                agg.cache = agg.cache.saturating_add(ev.cache_read_tokens);
                agg.output = agg.output.saturating_add(ev.output_tokens);
                agg.usd += usd;
                ts_by_pool.entry(ev.pool.as_str()).or_default().push(ev.ts);
            }
            let mut active_f = 0.0_f64;
            for list in ts_by_pool.values_mut() {
                list.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                for w in list.windows(2) {
                    let dt = w[1] - w[0];
                    if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                        active_f += dt;
                    }
                }
            }
            active_secs = active_f.round() as u64;
        } else {
            for rec in &self.history.daily_records {
                if norm_pool != "all" && rec.pool != norm_pool {
                    continue;
                }
                if let Some(ref c_ymd) = ymd_cutoff {
                    if rec.date_ymd < *c_ymd {
                        continue;
                    }
                }
                total_in = total_in.saturating_add(rec.input_tokens);
                total_cr = total_cr.saturating_add(rec.cache_read_tokens);
                total_out = total_out.saturating_add(rec.output_tokens);
                total_turns = total_turns.saturating_add(rec.turns);
                active_secs = active_secs.saturating_add(rec.active_secs);
                total_drops = total_drops.saturating_add(rec.cache_drop_count);
                total_usd += rec.equiv_usd;
                let agg = by_model.entry(rec.model.clone()).or_insert_with(|| ModelAgg {
                    pool: rec.pool.clone(),
                    turns: 0,
                    input: 0,
                    cache: 0,
                    output: 0,
                    usd: 0.0,
                });
                agg.turns = agg.turns.saturating_add(rec.turns);
                agg.input = agg.input.saturating_add(rec.input_tokens);
                agg.cache = agg.cache.saturating_add(rec.cache_read_tokens);
                agg.output = agg.output.saturating_add(rec.output_tokens);
                agg.usd += rec.equiv_usd;
            }
        }

        let series = self.build_trend_series(
            norm_pool,
            norm_win,
            resolved_granularity,
            use_fine_events,
            event_cutoff,
            ymd_cutoff.as_deref(),
        );

        let base_gem_info = self.pool_base_info("ag_gem");
        let base_cg_info = self.pool_base_info("ag_cg");
        let (pool_caps, pool_caps_weekly) = self.build_pool_caps_pair();

        let mut models: Vec<InsightModelRow> = by_model
            .into_iter()
            .map(|(model_id, agg)| {
                let den = agg.input.saturating_add(agg.cache);
                let hit_pct = if den > 0 {
                    (agg.cache as f64 / den as f64) * 100.0
                } else {
                    0.0
                };
                let calib_entry = self.calib.models.get(&model_id);
                let (tokens_per_pct, sample_count, weight_sample_count, solved_w, three_fit) =
                    match calib_entry {
                        Some(c) => {
                            let tpp = if is_calib_ready(c.samples, c.sum_pct) && c.sum_weighted > 0.0 {
                                Some(c.sum_weighted / c.sum_pct)
                            } else {
                                None
                            };
                            let sw = solve_three_weights(&c.raw_obs);
                            let prior = lookup_model_rates(&self.pricing, &model_id);
                            let tf = fit_three_rates_with_prior(&c.raw_obs, prior);
                            (tpp, c.samples, c.raw_obs.len() as u32, sw, tf)
                        }
                        None => (None, 0, 0, None, None),
                    };

                let base_info = if agg.pool == "ag_cg" {
                    &base_cg_info
                } else {
                    &base_gem_info
                };
                let (est_multiplier, is_baseline) = match (base_info, tokens_per_pct) {
                    (Some((base_tpp, base_mid)), Some(tpp)) if *base_tpp > 0.0 && tpp > 0.0 => {
                        let is_base = *base_mid == model_id;
                        let mult = if is_base {
                            1.0
                        } else {
                            (*base_tpp / tpp).max(1.0)
                        };
                        (Some(mult), is_base)
                    }
                    _ => (None, false),
                };

                let (in_weight, cache_weight, out_weight) = match solved_w {
                    Some((iw, cw, ow)) => (Some(iw), Some(cw), Some(ow)),
                    None => (None, None, None),
                };
                let (
                    in_per_m,
                    cache_per_m,
                    out_per_m,
                    composite_per_m,
                    r_squared,
                    fit_confidence,
                    fit_samples,
                    fit_mode,
                ) = match three_fit {
                    Some(tf) => {
                        let (ipm, cpm, opm) = if tf.three_rate_reliable {
                            (Some(tf.in_per_m), Some(tf.cache_per_m), Some(tf.out_per_m))
                        } else {
                            (None, None, None)
                        };
                        (
                            ipm,
                            cpm,
                            opm,
                            Some(tf.composite_per_m),
                            Some(tf.r_squared),
                            tf.confidence,
                            tf.sample_count,
                            tf.fit_mode,
                        )
                    }
                    None => (None, None, None, None, None, String::new(), 0, String::new()),
                };

                let (in_rate, cache_read_rate, out_rate) =
                    model_rates_with_pricing(&self.pricing, &model_id);
                let blended_usd_per_m =
                    compute_composite_per_m(in_rate, cache_read_rate, out_rate);

                let has_composite = composite_per_m.filter(|&c| c > 0.0).is_some();
                let cap_5h_tokens = composite_per_m
                    .filter(|&c| c > 0.0)
                    .map(|c| (100.0 / c) * 1_000_000.0)
                    .or_else(|| tokens_per_pct.filter(|&v| v > 0.0).map(|t| t * 100.0));
                let cap_5h_usd = cap_5h_tokens.and_then(|cap_tok| {
                    if has_composite {
                        if blended_usd_per_m > 0.0 {
                            Some((cap_tok / 1_000_000.0) * blended_usd_per_m)
                        } else {
                            calib_entry
                                .filter(|c| c.sum_usd > 0.0 && c.sum_pct_usd >= 2.0)
                                .map(|c| (c.sum_usd / c.sum_pct_usd) * 100.0)
                        }
                    } else if let Some(c) =
                        calib_entry.filter(|c| c.sum_usd > 0.0 && c.sum_pct_usd >= 2.0)
                    {
                        Some((c.sum_usd / c.sum_pct_usd) * 100.0)
                    } else if blended_usd_per_m > 0.0 {
                        Some((cap_tok / 1_000_000.0) * blended_usd_per_m)
                    } else {
                        None
                    }
                });

                let ratio_k = pool_caps_weekly
                    .get(&agg.pool)
                    .and_then(|pw| pw.ratio_5h_7d_k)
                    .or_else(|| {
                        let c5 = pool_caps.get(&agg.pool)?.est_capacity_tokens?;
                        let c7 = pool_caps_weekly.get(&agg.pool)?.est_capacity_tokens?;
                        if c5 > 0.0 && c7 > 0.0 {
                            Some(c7 / c5)
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        let u5 = pool_caps.get(&agg.pool)?.est_capacity_usd?;
                        let u7 = pool_caps_weekly.get(&agg.pool)?.est_capacity_usd?;
                        if u5 > 0.0 && u7 > 0.0 {
                            Some(u7 / u5)
                        } else {
                            None
                        }
                    });
                let weekly_calib = self.calib.weekly_models.get(&model_id);
                let prior_wk = lookup_model_rates(&self.pricing, &model_id);
                let weekly_fit = weekly_calib
                    .filter(|wc| is_weekly_calib_ready(wc.samples, wc.sum_pct) && wc.samples >= 6)
                    .and_then(|wc| fit_three_rates_with_prior(&wc.raw_obs, prior_wk))
                    .filter(|wf| wf.composite_per_m > 0.0 && wf.r_squared >= 0.60);
                let (cap_7d_tokens, cap_7d_usd) = if let Some(wf) = weekly_fit {
                    let tok7 = (100.0 / wf.composite_per_m) * 1_000_000.0;
                    let usd7 = if blended_usd_per_m > 0.0 {
                        Some((tok7 / 1_000_000.0) * blended_usd_per_m)
                    } else {
                        weekly_calib
                            .filter(|wc| wc.sum_usd > 0.0 && wc.sum_pct_usd >= 2.0)
                            .map(|wc| (wc.sum_usd / wc.sum_pct_usd) * 100.0)
                    };
                    (Some(tok7), usd7)
                } else if let Some(k) = ratio_k {
                    (
                        cap_5h_tokens.map(|c5| c5 * k),
                        cap_5h_usd.map(|u5| u5 * k),
                    )
                } else if let Some(wc) = weekly_calib
                    .filter(|wc| is_weekly_calib_ready(wc.samples, wc.sum_pct) && wc.sum_weighted > 0.0)
                {
                    let tok7 = (wc.sum_weighted / wc.sum_pct) * 100.0;
                    let usd7 = if wc.sum_usd > 0.0 && wc.sum_pct_usd >= 2.0 {
                        Some((wc.sum_usd / wc.sum_pct_usd) * 100.0)
                    } else if blended_usd_per_m > 0.0 {
                        Some((tok7 / 1_000_000.0) * blended_usd_per_m)
                    } else {
                        None
                    };
                    (Some(tok7), usd7)
                } else {
                    (None, None)
                };

                InsightModelRow {
                    display_name: format_model_display_name(&model_id),
                    model_id,
                    pool: agg.pool,
                    turns: agg.turns,
                    input_tokens: agg.input,
                    cache_read_tokens: agg.cache,
                    output_tokens: agg.output,
                    cache_hit_pct: hit_pct,
                    equiv_usd: agg.usd,
                    tokens_per_pct,
                    est_multiplier,
                    is_baseline,
                    sample_count,
                    in_weight,
                    cache_weight,
                    out_weight,
                    weight_sample_count,
                    in_per_m,
                    cache_per_m,
                    out_per_m,
                    composite_per_m,
                    r_squared,
                    fit_confidence,
                    fit_samples,
                    fit_mode,
                    cap_5h_tokens,
                    cap_5h_usd,
                    cap_7d_tokens,
                    cap_7d_usd,
                }
            })
            .collect();

        models.sort_by(|a, b| {
            let ta = a
                .input_tokens
                .saturating_add(a.cache_read_tokens)
                .saturating_add(a.output_tokens);
            let tb = b
                .input_tokens
                .saturating_add(b.cache_read_tokens)
                .saturating_add(b.output_tokens);
            tb.cmp(&ta).then_with(|| a.model_id.cmp(&b.model_id))
        });

        let total_tokens = total_in.saturating_add(total_cr).saturating_add(total_out);
        let hit_denom = total_in.saturating_add(total_cr);
        let cache_hit_pct = if hit_denom > 0 {
            (total_cr as f64 / hit_denom as f64) * 100.0
        } else {
            0.0
        };

        let badge_override = if cycle_aligned && norm_pool != "all" {
            Some((norm_pool, event_cutoff))
        } else {
            None
        };

        let turn_details = {
            let details_cutoff = match norm_win {
                "year" => {
                    let today = Local::now().date_naive();
                    NaiveDate::from_ymd_opt(today.year(), 1, 1)
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
                        .map(|dt| dt.timestamp() as f64)
                }
                _ => event_cutoff,
            };
            let pool_opt = if norm_pool == "all" {
                None
            } else {
                Some(norm_pool)
            };
            let db_turns = turn_log::query_unified_turns(&self.data_dir, details_cutoff, pool_opt);

            type TurnDedupKey = (i64, String, String, u64, u64, u64);
            let mut dedup: HashMap<TurnDedupKey, (usize, InsightTurnRow)> = HashMap::new();

            let make_short = |sid: &str| -> String {
                let root_id = self
                    .child_to_parent
                    .get(sid)
                    .map(|s| s.as_str())
                    .unwrap_or(sid);
                let s: String = root_id.chars().take(4).collect();
                if s.is_empty() {
                    String::new()
                } else {
                    format!("#{s}")
                }
            };

            for t in db_turns {
                if t.source != "antigravity" && t.pool != "ag_gem" && t.pool != "ag_cg" {
                    continue;
                }
                let ts_ms = (t.ts * 1000.0).round() as i64;
                let key: TurnDedupKey = (
                    ts_ms,
                    t.model_id.clone(),
                    t.pool.clone(),
                    t.input_tokens,
                    t.cache_read_tokens,
                    t.output_tokens,
                );
                let hit_den = t.input_tokens.saturating_add(t.cache_read_tokens);
                let hit_pct = if hit_den > 0 {
                    (t.cache_read_tokens as f64 / hit_den as f64) * 100.0
                } else {
                    0.0
                };
                let usd = estimate_event_usd_with_pricing(
                    &self.pricing,
                    &t.model_id,
                    t.input_tokens,
                    t.cache_read_tokens,
                    t.output_tokens,
                );
                let sid_len = t.session_id.len();
                let row = InsightTurnRow {
                    ts: t.ts,
                    model_id: t.model_id,
                    pool: t.pool,
                    session_short: make_short(&t.session_id),
                    input_tokens: t.input_tokens,
                    cache_read_tokens: t.cache_read_tokens,
                    output_tokens: t.output_tokens,
                    cache_hit_pct: (hit_pct * 100.0).round() / 100.0,
                    equiv_usd: (usd * 10000.0).round() / 10000.0,
                    is_cache_drop: t.cache_read_tokens == 0
                        && t.input_tokens >= CACHE_DROP_INPUT_THRESHOLD,
                };
                match dedup.get_mut(&key) {
                    Some((old_len, old_row)) if sid_len > *old_len => {
                        *old_len = sid_len;
                        *old_row = row;
                    }
                    None => {
                        dedup.insert(key, (sid_len, row));
                    }
                    _ => {}
                }
            }

            for ev in &self.events {
                if !details_cutoff.map(|c| ev.ts >= c).unwrap_or(true) {
                    continue;
                }
                if norm_pool != "all" && ev.pool != norm_pool {
                    continue;
                }
                let ts_ms = (ev.ts * 1000.0).round() as i64;
                let key: TurnDedupKey = (
                    ts_ms,
                    ev.model.clone(),
                    ev.pool.clone(),
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                let sid_len = ev.session_id.len();
                let should_insert = match dedup.get(&key) {
                    None => true,
                    Some((old_len, _)) => sid_len > *old_len,
                };
                if should_insert {
                    let hit_den = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    let hit_pct = if hit_den > 0 {
                        (ev.cache_read_tokens as f64 / hit_den as f64) * 100.0
                    } else {
                        0.0
                    };
                    let usd = estimate_event_usd_with_pricing(
                        &self.pricing,
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                    dedup.insert(
                        key,
                        (
                            sid_len,
                            InsightTurnRow {
                                ts: ev.ts,
                                model_id: ev.model.clone(),
                                pool: ev.pool.clone(),
                                session_short: make_short(&ev.session_id),
                                input_tokens: ev.input_tokens,
                                cache_read_tokens: ev.cache_read_tokens,
                                output_tokens: ev.output_tokens,
                                cache_hit_pct: (hit_pct * 100.0).round() / 100.0,
                                equiv_usd: (usd * 10000.0).round() / 10000.0,
                                is_cache_drop: ev.is_cache_drop,
                            },
                        ),
                    );
                }
            }

            let mut rows: Vec<InsightTurnRow> =
                dedup.into_values().map(|(_, row)| row).collect();
            rows.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
            rows
        };

        InsightsPayload {
            pool: norm_pool.to_string(),
            window: norm_win.to_string(),
            granularity: resolved_granularity.to_string(),
            cycle_aligned,
            has_data: total_turns > 0,
            input_tokens: total_in,
            cache_read_tokens: total_cr,
            output_tokens: total_out,
            total_tokens,
            cache_hit_pct,
            cache_drop_count: total_drops,
            turns: total_turns,
            active_secs,
            equiv_usd: total_usd,
            task_count,
            series,
            sessions,
            models,
            pool_caps,
            pool_caps_weekly,
            pool_badges: self.build_pool_badges_for_window_with_override(norm_win, badge_override),
            turn_details,
        }
    }

    fn build_trend_series(
        &self,
        norm_pool: &str,
        norm_win: &str,
        granularity: &str,
        use_fine_events: bool,
        event_cutoff: Option<f64>,
        ymd_cutoff: Option<&str>,
    ) -> Vec<TrendBucket> {
        let mut buckets: BTreeMap<i64, TrendBucket> = BTreeMap::new();

        if matches!(granularity, "minute" | "hour") || (use_fine_events && granularity == "day") {
            let cut = event_cutoff.unwrap_or_else(|| now_unix_secs() - FOURTEEN_DAYS_SECS);
            let step_secs: i64 = match granularity {
                "minute" => {
                    if norm_win == "5h" || norm_win == "cycle_5h" {
                        900
                    } else {
                        1800
                    }
                }
                "hour" => 3600,
                _ => 86_400,
            };

            for ev in &self.events {
                if ev.ts < cut || (norm_pool != "all" && ev.pool != norm_pool) {
                    continue;
                }
                let key = if granularity == "day" {
                    let ymd = unix_secs_to_ymd(ev.ts);
                    NaiveDate::parse_from_str(&ymd, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
                        .map(|dt| dt.timestamp())
                        .unwrap_or((ev.ts as i64 / 86_400) * 86_400)
                } else {
                    (ev.ts as i64 / step_secs) * step_secs
                };

                let (label, full_label) = DateTime::<Utc>::from_timestamp(key, 0)
                    .map(|dt| {
                        let ldt = dt.with_timezone(&Local);
                        match granularity {
                            "minute" | "hour" => (
                                ldt.format("%H:%M").to_string(),
                                ldt.format("%m-%d %H:%M").to_string(),
                            ),
                            _ => (
                                ldt.format("%m-%d").to_string(),
                                ldt.format("%Y-%m-%d").to_string(),
                            ),
                        }
                    })
                    .unwrap_or_default();

                let b = buckets.entry(key).or_insert_with(|| TrendBucket {
                    label,
                    full_label,
                    ts: key as f64,
                    ..Default::default()
                });
                b.input_tokens = b.input_tokens.saturating_add(ev.input_tokens);
                b.cache_read_tokens = b.cache_read_tokens.saturating_add(ev.cache_read_tokens);
                b.output_tokens = b.output_tokens.saturating_add(ev.output_tokens);
                b.total_tokens = b
                    .input_tokens
                    .saturating_add(b.cache_read_tokens)
                    .saturating_add(b.output_tokens);
                b.equiv_usd += estimate_event_usd_with_pricing(
                    &self.pricing,
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
            }
        } else {
            let mut str_buckets: BTreeMap<String, TrendBucket> = BTreeMap::new();
            for rec in &self.history.daily_records {
                if norm_pool != "all" && rec.pool != norm_pool {
                    continue;
                }
                if let Some(c_ymd) = ymd_cutoff {
                    if rec.date_ymd.as_str() < c_ymd {
                        continue;
                    }
                }
                let (key, label, full_label) = if granularity == "month" {
                    let ym: String = rec.date_ymd.chars().take(7).collect();
                    (ym.clone(), ym.clone(), ym)
                } else {
                    let lbl = rec
                        .date_ymd
                        .get(5..)
                        .unwrap_or(&rec.date_ymd)
                        .to_string();
                    (rec.date_ymd.clone(), lbl, rec.date_ymd.clone())
                };
                let b = str_buckets.entry(key).or_insert_with(|| TrendBucket {
                    label,
                    full_label,
                    ts: 0.0,
                    ..Default::default()
                });
                b.input_tokens = b.input_tokens.saturating_add(rec.input_tokens);
                b.cache_read_tokens = b.cache_read_tokens.saturating_add(rec.cache_read_tokens);
                b.output_tokens = b.output_tokens.saturating_add(rec.output_tokens);
                b.total_tokens = b
                    .input_tokens
                    .saturating_add(b.cache_read_tokens)
                    .saturating_add(b.output_tokens);
                b.equiv_usd += rec.equiv_usd;
            }
            return str_buckets
                .into_values()
                .map(|mut b| {
                    let den = b.input_tokens.saturating_add(b.cache_read_tokens);
                    b.cache_hit_pct = if den > 0 {
                        (b.cache_read_tokens as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    b
                })
                .collect();
        }

        buckets
            .into_values()
            .map(|mut b| {
                let den = b.input_tokens.saturating_add(b.cache_read_tokens);
                b.cache_hit_pct = if den > 0 {
                    (b.cache_read_tokens as f64 / den as f64) * 100.0
                } else {
                    0.0
                };
                b
            })
            .collect()
    }

    pub fn export_data(&self, format: &str) -> Result<String, String> {
        let exports_dir = self.data_dir.join("exports");
        fs::create_dir_all(&exports_dir)
            .map_err(|e| format!("创建导出目录失败: {e}"))?;
        let ts_id = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let fmt = format.trim().to_ascii_lowercase();

        if fmt == "json" {
            let out_path = exports_dir.join(format!("telemetry_{ts_id}.json"));
            let payload = serde_json::json!({
                "exported_at": now_unix_secs(),
                "daily_records": self.history.daily_records,
                "daily_pool_caps": self.history.daily_pool_caps,
            });
            atomic_write_json(&out_path, &payload)?;
            return Ok(out_path.to_string_lossy().to_string());
        }

        let out_path = exports_dir.join(format!("telemetry_{ts_id}.csv"));
        let mut csv = String::from(
            "date_ymd,tool,pool,model,turns,input_tokens,cache_read_tokens,output_tokens,active_secs,cache_drop_count,equiv_usd\n",
        );
        let mut sorted = self.history.daily_records.clone();
        sorted.sort_by(|a, b| {
            a.date_ymd
                .cmp(&b.date_ymd)
                .then_with(|| a.pool.cmp(&b.pool))
                .then_with(|| a.model.cmp(&b.model))
        });
        for r in sorted {
            let safe_model = r.model.replace(',', "_");
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{:.4}\n",
                r.date_ymd,
                r.tool,
                r.pool,
                safe_model,
                r.turns,
                r.input_tokens,
                r.cache_read_tokens,
                r.output_tokens,
                r.active_secs,
                r.cache_drop_count,
                r.equiv_usd
            ));
        }
        fs::write(&out_path, csv.as_bytes()).map_err(|e| format!("写入 CSV 失败: {e}"))?;
        Ok(out_path.to_string_lossy().to_string())
    }
}

fn simplify_model_short_name(model_id: &str) -> String {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "system-aux" {
        return String::new();
    }
    if lower.contains("neon") {
        "Neon".to_string()
    } else if lower.contains("hydrogen") {
        "Hydrogen".to_string()
    } else if lower.contains("opus") {
        "Opus".to_string()
    } else if lower.contains("sonnet") {
        "Sonnet".to_string()
    } else if lower.contains("haiku") {
        "Haiku".to_string()
    } else if lower.contains("flash") {
        "Flash".to_string()
    } else if lower.contains("gemini") && lower.contains("pro") {
        "Pro".to_string()
    } else if lower.contains("gpt") {
        "GPT".to_string()
    } else if lower.contains("o4") {
        "o4".to_string()
    } else if lower.contains("o3") {
        "o3".to_string()
    } else if lower.contains("o1") {
        "o1".to_string()
    } else {
        format_model_display_name(model_id)
    }
}

fn map_tool_action_label(tools: &[String]) -> &'static str {
    if tools.iter().any(|t| t == "invoke_subagent") {
        "等子代理"
    } else if tools
        .iter()
        .any(|t| matches!(t.as_str(), "run_command" | "send_command_input" | "command_status"))
    {
        "执行命令"
    } else if tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "edit_file"
                | "write_file"
                | "write_to_file"
                | "replace_file_content"
                | "multi_replace_file_content"
        )
    }) {
        "修改代码"
    } else if tools.iter().any(|t| t == "browser" || t.starts_with("browser_")) {
        "网页检索"
    } else if tools
        .iter()
        .any(|t| matches!(t.as_str(), "read_file" | "view_file" | "find_by_name" | "grep_search"))
    {
        "检索代码"
    } else {
        "执行工具"
    }
}

fn work_state_priority(state: &str) -> u8 {
    match state {
        "stalled" => 7,
        "waiting_input" => 6,
        "waiting_approval" => 5,
        "possibly_stalled" => 4,
        "running" => 3,
        "just_done" => 2,
        _ => 0,
    }
}

fn thinking_or_stall_state(idle_secs: f64, state_secs: u64) -> (String, String, u64) {
    if idle_secs >= 120.0 {
        ("stalled".to_string(), "响应卡顿".to_string(), state_secs)
    } else if idle_secs >= 60.0 {
        (
            "possibly_stalled".to_string(),
            "可能卡顿".to_string(),
            state_secs,
        )
    } else {
        ("running".to_string(), "思考输出".to_string(), state_secs)
    }
}

fn derive_instance_work_state(
    rt: Option<&SessionRuntimeState>,
    not_fully_idle: bool,
    is_blocked_for_user: bool,
    ev_last_ts: f64,
    now: f64,
) -> (String, String, u64) {
    let last_activity_ts = rt
        .map(|r| r.last_ts.max(r.last_file_mtime))
        .unwrap_or(ev_last_ts)
        .max(ev_last_ts);
    if last_activity_ts <= 0.0 {
        if is_blocked_for_user {
            return ("waiting_approval".to_string(), "等待审批".to_string(), 0);
        }
        return ("idle".to_string(), "已静默".to_string(), 0);
    }
    let idle_secs = (now - last_activity_ts).max(0.0);
    let state_secs = idle_secs.floor() as u64;

    if idle_secs > ZOMBIE_IDLE_SECS {
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    if is_blocked_for_user {
        return (
            "waiting_approval".to_string(),
            "等待审批".to_string(),
            state_secs,
        );
    }

    let Some(r) = rt else {
        if not_fully_idle || idle_secs <= 15.0 {
            return thinking_or_stall_state(idle_secs, state_secs);
        }
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    };

    if r.last_event_type == "PLANNER_RESPONSE" && r.last_tool_names.is_empty() {
        if idle_secs <= 60.0 {
            return ("just_done".to_string(), "已完成".to_string(), state_secs);
        }
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    if !(not_fully_idle || idle_secs <= 15.0) {
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    let has_pending_tools = r.last_event_type == "PLANNER_RESPONSE"
        || (r.last_event_type == "GENERIC"
            && r.pending_tool_count > 0
            && !r.last_tool_names.is_empty());

    if has_pending_tools {
        if r.last_tool_names.iter().any(|t| t == "ask_question") {
            ("waiting_input".to_string(), "等待答复".to_string(), state_secs)
        } else if r.last_tool_bypass_sandbox && idle_secs >= 2.0 {
            ("waiting_approval".to_string(), "等待审批".to_string(), state_secs)
        } else {
            let approval_threshold = r
                .last_tool_names
                .iter()
                .filter_map(|t| match t.as_str() {
                    "read_file"
                    | "list_dir"
                    | "find_by_name"
                    | "grep_search"
                    | "write_file"
                    | "edit_file"
                    | "view_file"
                    | "write_to_file"
                    | "replace_file_content"
                    | "multi_replace_file_content" => Some(4.0_f64),
                    "run_command"
                    | "browser"
                    | "call_mcp_tool"
                    | "send_command_input"
                    | "command_status" => Some(15.0_f64),
                    _ => None,
                })
                .fold(None, |acc: Option<f64>, th| {
                    Some(acc.map_or(th, |cur| cur.min(th)))
                });
            if let Some(th) = approval_threshold {
                if idle_secs >= th {
                    return (
                        "waiting_approval".to_string(),
                        "等待审批".to_string(),
                        state_secs,
                    );
                }
            }
            (
                "running".to_string(),
                map_tool_action_label(&r.last_tool_names).to_string(),
                state_secs,
            )
        }
    } else {
        thinking_or_stall_state(idle_secs, state_secs)
    }
}

fn truncate_short_title(title: &str, max_chars: usize) -> String {
    let trimmed = title.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

fn format_compact_tpm(tpm: f64) -> String {
    if !tpm.is_finite() || tpm < 1.0 {
        String::new()
    } else if tpm >= 1_000_000.0 {
        format!("{:.1}M/m", tpm / 1_000_000.0)
    } else if tpm >= 1_000.0 {
        format!("{}K/m", (tpm / 1_000.0).round() as u64)
    } else {
        format!("{}/m", tpm.round() as u64)
    }
}

fn memchr_contains_conv_id(haystack: &[u8]) -> bool {
    let needle = b"conversationId";
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn trim_line_bytes(raw: &[u8]) -> &[u8] {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{builtin_fallback_pricing, default_model_rates, is_dated_snapshot_suffix};
    use std::io::Write;

    #[test]
    fn test_classify_model_pool() {
        assert_eq!(classify_model_pool("claude-sonnet-4-5"), "ag_cg");
        assert_eq!(classify_model_pool("models/claude-3-7-opus"), "ag_cg");
        assert_eq!(classify_model_pool("gpt-4o"), "ag_cg");
        assert_eq!(classify_model_pool("o3-mini"), "ag_cg");
        assert_eq!(classify_model_pool("gemini-2.5-pro"), "ag_gem");
        assert_eq!(classify_model_pool("4-neon"), "ag_gem");
    }

    #[test]
    fn test_incremental_scan_and_strict_threshold() {
        let tmp_root =
            std::env::temp_dir().join(format!("gem_quota_tel_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        let brain_dir = tmp_root.join("brain");
        let log_dir = brain_dir.join("sess-1").join(".system_generated").join("logs");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();

        let t_path = log_dir.join("transcript.jsonl");
        let now = now_unix_secs();
        let u1 = serde_json::json!({
            "type": "USER_INPUT",
            "content": "<USER_REQUEST>测试第一句标题提取</USER_REQUEST>"
        });
        let l1 = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "model": "claude-sonnet-4-5",
            "created_at": now - 60.0,
            "input_tokens": 25000,
            "cache_read_tokens": 0,
            "output_tokens": 1000
        });
        {
            let mut f = File::create(&t_path).unwrap();
            writeln!(f, "{}", u1).unwrap();
            writeln!(f, "{}", l1).unwrap();
        }

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir.clone()));
        let d1 = tel.scan_incremental();
        assert_eq!(d1.new_turns, 1);
        assert!(d1.had_cache_drop);

        tel.record_quota_observation(&data_dir, "ag_cg", 10.0, None, now - 100.0);
        let recorded = tel.record_quota_observation(&data_dir, "ag_cg", 11.25, None, now);
        assert!(recorded);

        let ins = tel.build_insights("ag_cg", "5h", "auto");
        assert!(ins.has_data);
        assert_eq!(ins.models[0].sample_count, 1);
        assert_eq!(ins.models[0].est_multiplier, None);
        assert_eq!(ins.sessions[0].title, "测试第一句标题提取");

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_dual_track_calib_and_snapshot_filter() {
        assert!(is_calib_ready(5, 3.0));
        assert!(!is_calib_ready(4, 3.0));
        assert!(is_calib_ready(3, 5.0));
        assert!(!is_calib_ready(3, 4.9));
        assert!(!is_calib_ready(2, 10.0));

        assert!(is_dated_snapshot_suffix("claude-3-5-sonnet-20240229"));
        assert!(is_dated_snapshot_suffix("gpt-4o-20250101"));
        assert!(is_dated_snapshot_suffix("gpt-4-0125"));
        assert!(is_dated_snapshot_suffix("gpt-4-0613"));
        assert!(is_dated_snapshot_suffix("gemini-2.5-pro-preview-05-06"));
        assert!(is_dated_snapshot_suffix("gpt-4o-2024-08-06"));
        assert!(!is_dated_snapshot_suffix("gemini-2.5-pro"));
        assert!(!is_dated_snapshot_suffix("claude-sonnet-4"));
        assert!(!is_dated_snapshot_suffix("gpt-4.1"));
        assert!(!is_dated_snapshot_suffix("o4-mini"));
    }

    #[test]
    fn test_work_state_derivation_and_error_streak() {
        let now = now_unix_secs();
        let mut rt = SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["ask_question".to_string()],
            last_ts: now - 30.0,
            last_file_mtime: now - 30.0,
            ..Default::default()
        };
        let (st, act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(st, "waiting_input");
        assert_eq!(act, "等待答复");
        // is_blocked_for_user = true -> 0 秒直接判为 waiting_approval
        let mut rt_now = rt.clone();
        rt_now.last_ts = now;
        rt_now.last_file_mtime = now;
        assert_eq!(
            derive_instance_work_state(Some(&rt_now), true, true, 0.0, now).0,
            "waiting_approval"
        );
        // 超过 15 分钟僵尸锁降级为 idle
        rt.last_ts = now - 950.0;
        rt.last_file_mtime = now - 950.0;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "idle"
        );

        // 长耗时工具 (run_command / browser / call_mcp_tool) >= 15s -> waiting_approval (< 15s 为 running)
        rt.last_tool_names = vec!["run_command".to_string()];
        rt.last_tool_bypass_sandbox = false;
        rt.last_ts = now - 12.0;
        rt.last_file_mtime = now - 12.0;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "running"
        );
        rt.last_ts = now - 15.5;
        rt.last_file_mtime = now - 15.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );

        // run_command 携带 BypassSandbox: true/"true" 时，2 秒即判 waiting_approval
        let parsed_bypass: RawTranscriptLine = serde_json::from_str(
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"BypassSandbox":"true","CommandLine":"echo hi"}}]}"#,
        )
        .unwrap();
        assert_eq!(parsed_bypass.tool_calls.0, vec!["run_command".to_string()]);
        assert!(parsed_bypass.tool_calls.1);
        let parsed_bypass_bool: RawTranscriptLine = serde_json::from_str(
            r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"BypassSandbox":true}}]}"#,
        )
        .unwrap();
        assert!(parsed_bypass_bool.tool_calls.1);
        rt.last_tool_bypass_sandbox = true;
        rt.last_ts = now - 1.5;
        rt.last_file_mtime = now - 1.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "running"
        );
        rt.last_ts = now - 2.1;
        rt.last_file_mtime = now - 2.1;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );
        rt.last_tool_bypass_sandbox = false;

        rt.last_tool_names = vec!["browser".to_string()];
        rt.last_ts = now - 12.0;
        rt.last_file_mtime = now - 12.0;
        let (br_st, br_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(br_st, "running");
        assert_eq!(br_act, "网页检索");
        rt.last_ts = now - 15.5;
        rt.last_file_mtime = now - 15.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );

        rt.last_tool_names = vec!["call_mcp_tool".to_string()];
        rt.last_ts = now - 12.0;
        rt.last_file_mtime = now - 12.0;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "running"
        );
        rt.last_ts = now - 15.5;
        rt.last_file_mtime = now - 15.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );

        // 纯瞬间本地文件工具 >= 4s -> waiting_approval (< 4s 为 running)
        rt.last_tool_names = vec!["read_file".to_string()];
        rt.last_ts = now - 3.5;
        rt.last_file_mtime = now - 3.5;
        let (rf_st, rf_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(rf_st, "running");
        assert_eq!(rf_act, "检索代码");
        rt.last_ts = now - 4.5;
        rt.last_file_mtime = now - 4.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );

        // 连续审批：GENERIC 扣减 pending_tool_count，未清零前仍可触发审批，清零后转思考输出
        rt.last_event_type = "GENERIC".to_string();
        rt.last_tool_names = vec!["read_file".to_string(), "edit_file".to_string()];
        rt.pending_tool_count = 1;
        rt.last_ts = now - 4.5;
        rt.last_file_mtime = now - 4.5;
        assert_eq!(
            derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
            "waiting_approval"
        );
        rt.pending_tool_count = 0;
        let (clr_st, clr_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(clr_st, "running");
        assert_eq!(clr_act, "思考输出");

        // 卡顿分级：0~59s running("思考输出")，60~119s possibly_stalled("可能卡顿")，>=120s stalled("响应卡顿")
        rt.last_event_type = "USER_INPUT".to_string();
        rt.last_tool_names.clear();
        rt.last_ts = now - 30.0;
        rt.last_file_mtime = now - 30.0;
        let (t0_st, t0_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(t0_st, "running");
        assert_eq!(t0_act, "思考输出");

        rt.last_ts = now - 65.0;
        rt.last_file_mtime = now - 65.0;
        let (t1_st, t1_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(t1_st, "possibly_stalled");
        assert_eq!(t1_act, "可能卡顿");

        rt.last_ts = now - 125.0;
        rt.last_file_mtime = now - 125.0;
        let (t2_st, t2_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(t2_st, "stalled");
        assert_eq!(t2_act, "响应卡顿");

        // PLANNER_RESPONSE 无工具且 <= 60s -> 即使 not_fully_idle=true 也判 just_done ("已完成")
        rt.last_event_type = "PLANNER_RESPONSE".to_string();
        rt.last_ts = now - 30.0;
        rt.last_file_mtime = now - 30.0;
        let (done_st, done_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
        assert_eq!(done_st, "just_done");
        assert_eq!(done_act, "已完成");

        // > 60s 回到 idle
        rt.last_ts = now - 65.0;
        rt.last_file_mtime = now - 65.0;
        assert_eq!(
            derive_instance_work_state(Some(&rt), false, false, 0.0, now).0,
            "idle"
        );

        // stalled 优先级高于 waiting_input
        assert!(work_state_priority("stalled") > work_state_priority("waiting_input"));
        assert!(work_state_priority("waiting_input") > work_state_priority("waiting_approval"));
        assert!(work_state_priority("waiting_approval") > work_state_priority("running"));
        assert_eq!(simplify_model_short_name("claude-sonnet-4-5"), "Sonnet");
        assert_eq!(simplify_model_short_name("4-neon"), "Neon");
    }

    #[test]
    fn test_pool_live_state_active_only_burn_rate_and_badges() {
        let tmp_root =
            std::env::temp_dir().join(format!("gem_quota_pool_live_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        let brain_dir = tmp_root.join("brain");
        let log_dir = brain_dir.join("sess-gem").join(".system_generated").join("logs");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();

        let now = now_unix_secs();
        let t_path = log_dir.join("transcript.jsonl");
        let l1 = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "model": "gemini-4-neon",
            "created_at": now - 20.0,
            "input_tokens": 5000,
            "cache_read_tokens": 5000,
            "output_tokens": 500
        });
        {
            let mut f = File::create(&t_path).unwrap();
            writeln!(f, "{}", l1).unwrap();
        }

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir));
        tel.scan_incremental();

        // PLANNER_RESPONSE 无工具且 not_fully_idle=false -> just_done，running_count=0 => 烧速必须为 0
        let summary = tel.live_work_summary();
        assert_eq!(summary.running_count, 0);
        assert_eq!(summary.just_done_count, 1);
        assert_eq!(summary.total_burn_rate_tpm, 0.0);
        let gem_live = summary.by_source.get("ag_gem").unwrap();
        assert_eq!(gem_live.top_state, "just_done");
        assert_eq!(gem_live.top_action, "已完成");
        assert_eq!(gem_live.burn_rate_tpm, 0.0);
        assert_eq!(gem_live.active_model, "");

        let badges = tel.build_pool_badges_for_window("5h");
        assert_eq!(badges["ag_gem"].total_tokens, 10500);
        assert_eq!(badges["ag_gem"].burn_rate_tpm, 0.0);
        assert_eq!(badges["ag_cg"].total_tokens, 0);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_weekly_pool_capacity_multi_model_composite() {
        assert!(is_weekly_calib_ready(5, 1.5));
        assert!(!is_weekly_calib_ready(4, 1.5));
        assert!(is_weekly_calib_ready(3, 2.5));
        assert!(!is_weekly_calib_ready(3, 2.4));

        let tmp_root =
            std::env::temp_dir().join(format!("gem_quota_weekly_cap_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        // 5 次跳变分散在 2 个模型上，累计仅 2.0%，单模型均未达 7d 准入门槛
        tel.calib.weekly_models.insert(
            "gemini-2.5-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 120_000.0,
                sum_usd: 0.0,
                sum_pct: 1.2,
                sum_pct_usd: 0.0,
                samples: 3,
                raw_obs: Vec::new(),
            },
        );
        tel.calib.weekly_models.insert(
            "gemini-2.5-flash".to_string(),
            ModelCalibEntry {
                sum_weighted: 80_000.0,
                sum_usd: 0.0,
                sum_pct: 0.8,
                sum_pct_usd: 0.0,
                samples: 2,
                raw_obs: Vec::new(),
            },
        );

        let caps = tel.build_pool_caps_map(true);
        let gem = caps.get("ag_gem").unwrap();
        assert_eq!(gem.total_samples, 5);
        assert_eq!(gem.baseline_model.as_deref(), Some("多模型综合估算"));
        let est = gem.est_capacity_tokens.expect("should estimate weekly pool capacity");
        assert!((est - 10_000_000.0).abs() < 1e-6);
        // 无事件/记录时，多模型综合估算兜底按 ag_gem 默认单价 $1.25/M 估值
        let usd = gem.est_capacity_usd.expect("should fallback usd estimate for composite");
        assert!((usd - 12.5).abs() < 1e-6);

        // 5h 轨道在同样样本数下（< 3.0%）仍不放行
        let gem_5h = &tel.build_pool_caps_map(false)["ag_gem"];
        assert!(gem_5h.est_capacity_tokens.is_none());
        assert!(gem_5h.est_capacity_usd.is_none());

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_pool_capacity_usd_single_and_composite() {
        let tmp_root =
            std::env::temp_dir().join(format!("gem_quota_cap_usd_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        // 1) 单模型基准：claude-sonnet-4 ($3.00/M input)，cap = 5_000_000 -> $15.00
        tel.calib.models.insert(
            "claude-sonnet-4-6".to_string(),
            ModelCalibEntry {
                sum_weighted: 250_000.0,
                sum_usd: 0.0,
                sum_pct: 5.0,
                sum_pct_usd: 0.0,
                samples: 4,
                raw_obs: Vec::new(),
            },
        );
        // 2) 多模型综合估算（ag_gem 5h）：总样本=5, 总跳变=4.0% 达标，但单模型均未达 5h 门槛；cap = 10_000_000
        tel.calib.models.insert(
            "gemini-2.5-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 200_000.0,
                sum_usd: 0.0,
                sum_pct: 2.0,
                sum_pct_usd: 0.0,
                samples: 3,
                raw_obs: Vec::new(),
            },
        );
        tel.calib.models.insert(
            "gemini-2.5-flash".to_string(),
            ModelCalibEntry {
                sum_weighted: 200_000.0,
                sum_usd: 0.0,
                sum_pct: 2.0,
                sum_pct_usd: 0.0,
                samples: 2,
                raw_obs: Vec::new(),
            },
        );
        // 添加 2 条近期事件：1M pro ($1.25) + 1M flash ($0.15) => 平均 $0.70 / 1M weighted tokens
        tel.events.push(TokenEvent {
            ts: now_unix_secs() - 60.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            session_id: "s1".to_string(),
            input_tokens: 1_000_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            is_cache_drop: false,
        });
        tel.events.push(TokenEvent {
            ts: now_unix_secs() - 30.0,
            model: "gemini-2.5-flash".to_string(),
            pool: "ag_gem".to_string(),
            session_id: "s2".to_string(),
            input_tokens: 1_000_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            is_cache_drop: false,
        });

        let caps = tel.build_pool_caps_map(false);
        let cg = &caps["ag_cg"];
        assert!((cg.est_capacity_tokens.unwrap() - 5_000_000.0).abs() < 1e-6);
        assert!((cg.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

        let gem = &caps["ag_gem"];
        assert_eq!(gem.baseline_model.as_deref(), Some("多模型综合估算"));
        assert!((gem.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);
        assert!((gem.est_capacity_usd.unwrap() - 7.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_summary_db_blocked_column_pragma_probe() {
        let tmp_root =
            std::env::temp_dir().join(format!("gem_quota_db_probe_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        fs::create_dir_all(&tmp_root).unwrap();
        let db_path = tmp_root.join("conversation_summaries.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    agent_name TEXT,
                    not_fully_idle INTEGER,
                    waiting_for_approval INTEGER
                );
                INSERT INTO conversation_summaries VALUES ('s1', '测试', '', '', 0, '', 1, 1);
                INSERT INTO conversation_summaries VALUES ('s2', '测试2', '', '', 0, '', 1, 0);",
            )
            .unwrap();
        }

        let mut cache = SummaryMetaCache::new(Some(tmp_root.clone()));
        assert!(cache.refresh_if_needed());
        assert_eq!(cache.blocked_col, Some(Some("waiting_for_approval".to_string())));
        assert!(cache.rows.get("s1").unwrap().is_blocked_for_user);
        assert!(!cache.rows.get("s2").unwrap().is_blocked_for_user);

        let now = now_unix_secs();
        let (st, act, _) = derive_instance_work_state(None, true, true, now, now);
        assert_eq!(st, "waiting_approval");
        assert_eq!(act, "等待审批");

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_hydrogen_pricing_and_quota_anchor_outlier_rejection() {
        assert_eq!(classify_model_pool("gemini-4-hydrogen"), "ag_gem");
        assert_eq!(simplify_model_short_name("gemini-4-hydrogen"), "Hydrogen");
        let fallback = builtin_fallback_pricing();
        assert_eq!(
            model_rates_with_pricing(&fallback, "gemini-4-hydrogen"),
            (1.50, 0.15, 6.00)
        );
        assert_eq!(default_model_rates("4-hydrogen"), (1.50, 0.15, 6.00));
        assert_eq!(infer_context_limit("gemini-4-hydrogen", &fallback), 1_000_000);

        let tmp_root = std::env::temp_dir()
            .join(format!("gem_quota_anchor_outlier_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let push_ev = |tel: &mut LocalTelemetry, ts: f64, in_tok: u64| {
            tel.events.push(TokenEvent {
                ts,
                model: "claude-sonnet-4".to_string(),
                pool: "ag_cg".to_string(),
                input_tokens: in_tok,
                cache_read_tokens: 0,
                output_tokens: 0,
                session_id: "s-anchor".to_string(),
                is_cache_drop: false,
            });
        };

        // 1) 冷启动整数跳变过滤：10.0 -> 11.0 跳过，清除 cold_anchor 后 11.0 -> 12.0 才入账
        let reset_a = now + 10_000.0;
        assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 10.0, Some(reset_a), now - 500.0));
        push_ev(&mut tel, now - 490.0, 50_000);
        assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 11.0, Some(reset_a), now - 480.0));
        assert!(!tel.calib.pool_anchors["ag_cg"].cold_anchor);

        // 连续 3 个正常样本：每 1% 对应 50k input ($0.15) => 满池 $15.00
        push_ev(&mut tel, now - 400.0, 50_000);
        assert!(tel.record_quota_observation(&data_dir, "ag_cg", 12.0, Some(reset_a), now - 390.0));
        push_ev(&mut tel, now - 300.0, 100_000);
        assert!(tel.record_quota_observation(&data_dir, "ag_cg", 14.0, Some(reset_a), now - 290.0));
        push_ev(&mut tel, now - 200.0, 150_000);
        assert!(tel.record_quota_observation(&data_dir, "ag_cg", 17.0, Some(reset_a), now - 190.0));

        // 2) 离群剔除（> 中位数 3.5 倍）：0.5% 对应 500k ($1.50 -> 推算 $300 >> $15*3.5) 应被剔除
        push_ev(&mut tel, now - 100.0, 500_000);
        assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 17.5, Some(reset_a), now - 90.0));
        assert_eq!(tel.calib.recent_samples["ag_cg"].len(), 3);

        // 3) reset_ts 变化 (>120s) 视为新一轮重置，重建 cold_anchor 并跳过计入
        let reset_b = reset_a + 18_000.0;
        push_ev(&mut tel, now - 50.0, 50_000);
        assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 18.5, Some(reset_b), now - 40.0));
        assert!(tel.calib.pool_anchors["ag_cg"].cold_anchor);
        assert_eq!(tel.calib.pool_anchors["ag_cg"].reset_ts, Some(reset_b));

        // 验证美元容量直推：$15.00
        let caps = tel.build_pool_caps_map(false);
        let cg = &caps["ag_cg"];
        assert!((cg.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_insights_cycle_aligned_with_reset_ts() {
        let tmp_root = std::env::temp_dir()
            .join(format!("gem_quota_cycle_align_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();

        // 7d 测试：reset_ts = now + 2d => 周期起点 = now - 5d
        // now - 6d 的事件在滑动 7d 内但在本重置周期外；now - 1d 在本周期内
        tel.events.push(TokenEvent {
            ts: now - 6.0 * 86_400.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 100_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-old".to_string(),
            is_cache_drop: false,
        });
        tel.events.push(TokenEvent {
            ts: now - 1.0 * 86_400.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 40_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-cur".to_string(),
            is_cache_drop: false,
        });
        // 5h 测试：reset_ts = now + 2h => 周期起点 = now - 3h
        // now - 4h 的事件在滑动 5h 内但在 5h 重置周期外；now - 1h 在本周期内
        tel.events.push(TokenEvent {
            ts: now - 4.0 * 3_600.0,
            model: "claude-sonnet-4".to_string(),
            pool: "ag_cg".to_string(),
            input_tokens: 25_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "cg-old".to_string(),
            is_cache_drop: false,
        });
        tel.events.push(TokenEvent {
            ts: now - 1.0 * 3_600.0,
            model: "claude-sonnet-4".to_string(),
            pool: "ag_cg".to_string(),
            input_tokens: 12_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "cg-cur".to_string(),
            is_cache_drop: false,
        });

        let resets = HashMap::from([
            ("ag_gem", (Some(now + 3_600.0), Some(now + 2.0 * 86_400.0))),
            ("ag_cg", (Some(now + 2.0 * 3_600.0), Some(now + 4.0 * 86_400.0))),
        ]);

        // 单池 cycle_7d：按 reset_ts - 7d 截断，cycle_aligned = true
        let gem_cyc_7d = tel.build_insights_payload("ag_gem", "cycle_7d", "auto", &resets);
        assert!(gem_cyc_7d.cycle_aligned);
        assert_eq!(gem_cyc_7d.window, "cycle_7d");
        assert_eq!(gem_cyc_7d.input_tokens, 40_000);
        assert_eq!(gem_cyc_7d.pool_badges["ag_gem"].total_tokens, 40_000);

        // 单池 7d / week：始终滑动近 7 天，cycle_aligned = false，包含 6 天前事件
        let gem_slide_7d = tel.build_insights_payload("ag_gem", "7d", "auto", &resets);
        assert!(!gem_slide_7d.cycle_aligned);
        assert_eq!(gem_slide_7d.window, "week");
        assert_eq!(gem_slide_7d.input_tokens, 140_000);

        // 单池 cycle_5h：按 reset_ts - 5h 截断，cycle_aligned = true
        let cg_cyc_5h = tel.build_insights_payload("ag_cg", "cycle_5h", "auto", &resets);
        assert!(cg_cyc_5h.cycle_aligned);
        assert_eq!(cg_cyc_5h.window, "cycle_5h");
        assert_eq!(cg_cyc_5h.input_tokens, 12_000);
        assert_eq!(cg_cyc_5h.pool_badges["ag_cg"].total_tokens, 12_000);

        // 单池 5h：始终滑动近 5 小时，cycle_aligned = false，包含 4 小时前事件
        let cg_slide_5h = tel.build_insights_payload("ag_cg", "5h", "auto", &resets);
        assert!(!cg_slide_5h.cycle_aligned);
        assert_eq!(cg_slide_5h.window, "5h");
        assert_eq!(cg_slide_5h.input_tokens, 37_000);

        // all 视图即便传入 cycle_7d 也回退滑动 7d，cycle_aligned = false，包含全部事件
        let all_7d = tel.build_insights_payload("all", "cycle_7d", "auto", &resets);
        assert!(!all_7d.cycle_aligned);
        assert_eq!(all_7d.input_tokens, 177_000);

        // 已过期 reset_ts <= now 时 cycle_7d 回退滑动窗口，cycle_aligned = false
        let expired_resets = HashMap::from([("ag_gem", (None, Some(now - 60.0)))]);
        let gem_fallback = tel.build_insights_payload("ag_gem", "cycle_7d", "auto", &expired_resets);
        assert!(!gem_fallback.cycle_aligned);
        assert_eq!(gem_fallback.input_tokens, 140_000);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_quota_step_threshold_trimmed_cap_and_huber_irls() {
        let tmp_root = std::env::temp_dir()
            .join(format!("gem_quota_robust_upgrade_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();

        // 1) 5h >= 0.5% 与 7d >= 0.3% 最小步长门槛 + 小步长不推进锚点累积
        assert!(!tel.record_quota_observation(&data_dir, "ag_gem", 10.0, None, now - 500.0));
        tel.events.push(TokenEvent {
            ts: now - 490.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 40_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-step".to_string(),
            is_cache_drop: false,
        });
        // +0.4% < 0.5% -> 拒绝且锚点停留在 10.0
        assert!(!tel.record_quota_observation(&data_dir, "ag_gem", 10.4, None, now - 480.0));
        assert!((tel.calib.pool_anchors["ag_gem"].pct - 10.0).abs() < 1e-6);
        // 累积跨过 0.5% (10.0 -> 10.6) -> 采纳并推进锚点至 10.6
        tel.events.push(TokenEvent {
            ts: now - 470.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 20_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-step".to_string(),
            is_cache_drop: false,
        });
        assert!(tel.record_quota_observation(&data_dir, "ag_gem", 10.6, None, now - 460.0));
        assert!((tel.calib.pool_anchors["ag_gem"].pct - 10.6).abs() < 1e-6);

        // 7d (_wk) 门槛 0.3%: +0.2% 拒绝不推进锚点，+0.35% 采纳
        assert!(!tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.0, None, now - 450.0));
        tel.events.push(TokenEvent {
            ts: now - 440.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 100_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-step".to_string(),
            is_cache_drop: false,
        });
        assert!(!tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.2, None, now - 430.0));
        assert!((tel.calib.pool_anchors["ag_gem_wk"].pct - 20.0).abs() < 1e-6);
        assert!(tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.35, None, now - 420.0));

        // 混模型窗口：保留池级 recent_samples 与 daily_pool_caps，但不写入单模型校准
        let prev_recent_len = tel.calib.recent_samples.get("ag_gem").map(|v| v.len()).unwrap_or(0);
        let prev_pro_samples = tel.calib.models.get("gemini-2.5-pro").map(|m| m.samples).unwrap_or(0);
        tel.events.push(TokenEvent {
            ts: now - 410.0,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 30_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-mix".to_string(),
            is_cache_drop: false,
        });
        tel.events.push(TokenEvent {
            ts: now - 405.0,
            model: "gemini-2.5-flash".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 30_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-mix".to_string(),
            is_cache_drop: false,
        });
        assert!(tel.record_quota_observation(&data_dir, "ag_gem", 11.2, None, now - 400.0));
        assert_eq!(
            tel.calib.recent_samples["ag_gem"].len(),
            prev_recent_len + 1
        );
        assert_eq!(
            tel.calib.models.get("gemini-2.5-pro").map(|m| m.samples).unwrap_or(0),
            prev_pro_samples
        );
        assert!(!tel.calib.models.contains_key("gemini-2.5-flash"));

        // 2) recent_samples 未满 (samples >= 3 && sum_pct >= 2.0) 时回退沿用 weekly_models 多天基准
        let mut tel_cap = LocalTelemetry::with_brain_dir(&data_dir, None);
        tel_cap.calib.weekly_models.insert(
            "claude-sonnet-4-6".to_string(),
            ModelCalibEntry {
                sum_weighted: 500_000.0,
                sum_usd: 1.5,
                sum_pct: 5.0,
                sum_pct_usd: 5.0,
                samples: 5,
                raw_obs: Vec::new(),
            },
        );
        // 只有 1 条 recent_samples（估算成 $500）不应覆盖老的 $30 基准
        tel_cap.calib.recent_samples.insert(
            "ag_cg_wk".to_string(),
            vec![PoolCapSample {
                ts: now - 60.0,
                date_ymd: unix_secs_to_ymd(now),
                delta_pct: 0.5,
                delta_usd: 2.5,
                delta_weighted: 800_000.0,
                plan: String::new(),
            }],
        );
        let fallback_cap = &tel_cap.build_pool_caps_map(true)["ag_cg"];
        assert!((fallback_cap.est_capacity_usd.unwrap() - 30.0).abs() < 1e-6);

        // 3) 截尾加权抗离群：5 条正常 ($20) + 1 条极端偏低 ($4) + 1 条极端偏高 ($90) -> 剔除高低各 1 条后精确落在 $20
        let today = unix_secs_to_ymd(now);
        let d1 = unix_secs_to_ymd(now - 2.0 * 86_400.0);
        let d2 = unix_secs_to_ymd(now - 1.0 * 86_400.0);
        tel_cap.calib.recent_samples.insert(
            "ag_cg_wk".to_string(),
            vec![
                PoolCapSample { ts: now - 700.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.04, delta_weighted: 13_333.0, plan: String::new() },
                PoolCapSample { ts: now - 600.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
                PoolCapSample { ts: now - 500.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
                PoolCapSample { ts: now - 400.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
                PoolCapSample { ts: now - 300.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
                PoolCapSample { ts: now - 200.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
                PoolCapSample { ts: now - 100.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.90, delta_weighted: 300_000.0, plan: String::new() },
            ],
        );
        // 历史有效天保留：2 天历史 + 今天 1 条稀疏 (samples=1, sum_pct=0.2 < 0.3) -> 历史 2 天必须完整保留
        tel_cap.history.daily_pool_caps = vec![
            DailyPoolCap { date_ymd: d1.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 20_000.0, sum_usd: 0.06, sum_pct: 0.3, samples: 1, plan: String::new() },
            DailyPoolCap { date_ymd: d2.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 40_000.0, sum_usd: 0.12, sum_pct: 0.6, samples: 2, plan: String::new() },
            DailyPoolCap { date_ymd: today.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 15_000.0, sum_usd: 0.05, sum_pct: 0.2, samples: 1, plan: String::new() },
        ];
        let trimmed_cap = &tel_cap.build_pool_caps_map(true)["ag_cg"];
        assert!((trimmed_cap.est_capacity_usd.unwrap() - 20.0).abs() < 1e-6);
        assert!(trimmed_cap.daily_series.iter().any(|p| p.date_ymd == d1));
        assert!(trimmed_cap.daily_series.iter().any(|p| p.date_ymd == d2));

        // 4) Huber IRLS 对极端异常 raw_obs 的鲁棒性：真实权重 (in=1.0, cr=0.1, out=4.0)
        let mut obs = Vec::new();
        for i in 0..16 {
            let d_in = (100_000 + (i % 4) * 50_000) as f64;
            let d_cr = (500_000 + ((i * 3) % 5) * 200_000) as f64;
            let d_out = (20_000 + ((i * 2) % 3) * 15_000) as f64;
            let d_pct = (d_in * 1.0 + d_cr * 0.1 + d_out * 4.0) / 100_000.0;
            obs.push(RawCalibObs { d_in, d_cr, d_out, d_pct });
        }
        // 注入 2 条异常污染观测（普通 OLS 会被拉偏，Huber IRLS 应自动降权保持贴近 0.1 / 4.0）
        obs.push(RawCalibObs { d_in: 50_000.0, d_cr: 100_000.0, d_out: 30_000.0, d_pct: 6.5 });
        obs.push(RawCalibObs { d_in: 80_000.0, d_cr: 1_200_000.0, d_out: 10_000.0, d_pct: 5.5 });
        let (_, cr_w, out_w) = solve_three_weights(&obs).expect("Huber IRLS should solve");
        assert!((cr_w - 0.1).abs() < 0.05, "cr_w={}", cr_w);
        assert!((out_w - 4.0).abs() < 0.25, "out_w={}", out_w);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_weekly_usd_dilution_guard() {
        let tmp_root = std::env::temp_dir()
            .join(format!("gem_quota_usd_dilution_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        // 老样本含大量 sum_pct=10.0 但 sum_usd=0.0，新样本仅 1.0% 带 sum_usd=0.125 (<2.0%)
        let mut tel_dil = LocalTelemetry::with_brain_dir(&data_dir, None);
        tel_dil.calib.weekly_models.insert(
            "gemini-2.5-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 1_100_000.0,
                sum_usd: 0.125,
                sum_pct: 11.0,
                sum_pct_usd: 1.0,
                samples: 11,
                raw_obs: Vec::new(),
            },
        );
        let dil_cap = &tel_dil.build_pool_caps_map(true)["ag_gem"];
        // sum_pct_usd=1.0 < 2.0，回退用 cap_tok (10M) * $1.25/M = $12.50，绝不被稀释成 0.125/11*100=$1.14
        assert!((dil_cap.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);
        assert!((dil_cap.est_capacity_usd.unwrap() - 12.5).abs() < 1e-6);

        // 当 sum_pct_usd >= 2.0 时按 total_sum_usd / total_sum_pct_usd 直推（不被老 10% 稀释）
        let mut tel_usd_ready = LocalTelemetry::with_brain_dir(&data_dir, None);
        tel_usd_ready.calib.weekly_models.insert(
            "gemini-2.5-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 1_200_000.0,
                sum_usd: 0.30,
                sum_pct: 12.0,
                sum_pct_usd: 2.0,
                samples: 12,
                raw_obs: Vec::new(),
            },
        );
        let usd_ready_cap = &tel_usd_ready.build_pool_caps_map(true)["ag_gem"];
        assert!((usd_ready_cap.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_plan_epoch_change_resets_calibration_and_tags_series() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_plan_epoch_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let reset = now + 10_000.0;

        let push_pro_ev = |tel: &mut LocalTelemetry, ts: f64| {
            tel.events.push(TokenEvent {
                ts,
                model: "gemini-2.5-pro".to_string(),
                pool: "ag_gem".to_string(),
                input_tokens: 50_000,
                cache_read_tokens: 0,
                output_tokens: 0,
                session_id: "s-plan".to_string(),
                is_cache_drop: false,
            });
        };
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 10.0, Some(reset), now - 500.0, "Pro"
        ));
        push_pro_ev(&mut tel, now - 495.0);
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 11.0, Some(reset), now - 490.0, "PRO"
        ));
        push_pro_ev(&mut tel, now - 450.0);
        assert!(tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 12.0, Some(reset), now - 400.0, "Pro"
        ));
        let pro_epoch = tel.calib.pool_plans.get("ag_gem").cloned().unwrap();
        assert_eq!(pro_epoch.plan, "PRO");
        assert_eq!(pro_epoch.epoch, 1);
        assert!(!tel.calib.recent_samples.get("ag_gem").unwrap().is_empty());
        assert!(tel.calib.pool_anchors.contains_key("ag_gem"));
        // 预置一份模型倍率校准，验证套餐切换后历史倍率仍保留展示
        tel.calib.models.insert(
            "gemini-2.5-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 100_000.0,
                sum_usd: 0.125,
                sum_pct: 1.0,
                sum_pct_usd: 1.0,
                samples: 3,
                raw_obs: Vec::new(),
            },
        );

        // 切到 Ultra：开启新纪元，清空额度锚点与容量样本；模型倍率校准保留
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 5.0, Some(reset), now - 300.0, "Ultra"
        ));
        let ultra_epoch = tel.calib.pool_plans.get("ag_gem").cloned().unwrap();
        assert_eq!(ultra_epoch.plan, "ULTRA");
        assert_eq!(ultra_epoch.epoch, 2);
        assert!(ultra_epoch.history.len() == 1);
        assert!(tel.calib.recent_samples.get("ag_gem").is_none());
        assert!(tel.calib.models.contains_key("gemini-2.5-pro"));
        assert_eq!(tel.calib.models["gemini-2.5-pro"].samples, 3);
        assert!(tel.calib.pool_anchors.get("ag_gem").unwrap().cold_anchor);
        // 新纪元尚未采够样本时：当前容量显示采集中，但旧套餐历史额度线必须仍然返回并可绘制
        let caps_mid = tel.build_pool_caps_map(false);
        let cap_mid = caps_mid.get("ag_gem").unwrap();
        assert!(cap_mid.est_capacity_tokens.is_none());
        assert_eq!(cap_mid.plan, "ULTRA");
        assert!(cap_mid.daily_series.iter().any(|p| p.plan == "PRO"));
        push_pro_ev(&mut tel, now - 250.0);
        // 新纪元首跳为整数跳变，按冷启动过滤仅推进锚点
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 6.0, Some(reset), now - 200.0, "Ultra"
        ));
        push_pro_ev(&mut tel, now - 150.0);
        assert!(tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 7.0, Some(reset), now - 100.0, "Ultra"
        ));
        push_pro_ev(&mut tel, now - 75.0);
        assert!(tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 9.0, Some(reset), now - 50.0, "Ultra"
        ));
        push_pro_ev(&mut tel, now - 30.0);
        assert!(tel.record_quota_observation_with_plan(
            &data_dir, "ag_gem", 11.0, Some(reset), now - 10.0, "Ultra"
        ));

        let caps = tel.build_pool_caps_map(false);
        let cap = caps.get("ag_gem").unwrap();
        assert_eq!(cap.plan, "ULTRA");
        assert_eq!(cap.plan_epoch, 2);
        assert_eq!(cap.plan_history.len(), 1);
        let last = cap.daily_series.last().unwrap();
        assert_eq!(last.plan, "ULTRA");

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_startup_backfills_empty_plan_records_to_disk() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_startup_backfill_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let now = now_unix_secs();
        let d1 = unix_secs_to_ymd(now - 2.0 * 86_400.0);

        let mut calib = TelemetryCalib::default();
        calib.pool_plans.insert(
            "ag_gem".to_string(),
            PoolPlanEpoch {
                plan: "PRO".to_string(),
                epoch: 1,
                since_ts: now - 10_000.0,
                history: Vec::new(),
            },
        );
        calib.recent_samples.insert(
            "ag_gem".to_string(),
            vec![PoolCapSample {
                ts: now - 500.0,
                date_ymd: d1.clone(),
                delta_pct: 1.0,
                delta_usd: 0.1,
                delta_weighted: 100_000.0,
                plan: String::new(),
            }],
        );
        calib.recent_samples.insert(
            "ag_gem_wk".to_string(),
            vec![PoolCapSample {
                ts: now - 500.0,
                date_ymd: d1.clone(),
                delta_pct: 0.5,
                delta_usd: 0.1,
                delta_weighted: 100_000.0,
                plan: " ".to_string(),
            }],
        );
        calib.recent_samples.insert(
            "ag_cg".to_string(),
            vec![PoolCapSample {
                ts: now - 500.0,
                date_ymd: d1.clone(),
                delta_pct: 1.0,
                delta_usd: 0.1,
                delta_weighted: 100_000.0,
                plan: String::new(),
            }],
        );
        atomic_write_json(&data_dir.join("telemetry_calib.json"), &calib).unwrap();

        let history = TelemetryHistory {
            daily_pool_caps: vec![
                DailyPoolCap {
                    date_ymd: d1.clone(),
                    pool: "ag_gem".to_string(),
                    sum_weighted: 100_000.0,
                    sum_usd: 0.1,
                    sum_pct: 1.0,
                    samples: 1,
                    plan: String::new(),
                },
                DailyPoolCap {
                    date_ymd: d1.clone(),
                    pool: "ag_gem_wk".to_string(),
                    sum_weighted: 100_000.0,
                    sum_usd: 0.1,
                    sum_pct: 0.5,
                    samples: 1,
                    plan: String::new(),
                },
                DailyPoolCap {
                    date_ymd: d1.clone(),
                    pool: "ag_cg".to_string(),
                    sum_weighted: 50_000.0,
                    sum_usd: 0.15,
                    sum_pct: 1.0,
                    samples: 1,
                    plan: String::new(),
                },
            ],
            ..Default::default()
        };
        atomic_write_json(&data_dir.join("telemetry_history.json"), &history).unwrap();

        // 启动加载即自清洗并落盘
        let mut tel = LocalTelemetry::new(&data_dir);
        assert_eq!(tel.calib.recent_samples["ag_gem"][0].plan, "PRO");
        assert_eq!(tel.calib.recent_samples["ag_gem_wk"][0].plan, "PRO");
        assert_eq!(tel.calib.recent_samples["ag_cg"][0].plan, "");
        assert_eq!(tel.history.daily_pool_caps[0].plan, "PRO");
        assert_eq!(tel.history.daily_pool_caps[1].plan, "PRO");
        assert_eq!(tel.history.daily_pool_caps[2].plan, "");

        let disk_calib = load_calib(&data_dir);
        let disk_hist = load_history(&data_dir);
        assert_eq!(disk_calib.recent_samples["ag_gem"][0].plan, "PRO");
        assert_eq!(disk_calib.recent_samples["ag_gem_wk"][0].plan, "PRO");
        assert_eq!(disk_hist.daily_pool_caps[0].plan, "PRO");
        assert_eq!(disk_hist.daily_pool_caps[1].plan, "PRO");
        assert_eq!(disk_hist.daily_pool_caps[2].plan, "");

        // 即使 ag_cg 首次观测在冷锚点提前返回，也必须把档案与历史空 plan 回填落盘
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir,
            "ag_cg",
            10.0,
            None,
            now - 10.0,
            "Pro"
        ));
        let disk_calib2 = load_calib(&data_dir);
        let disk_hist2 = load_history(&data_dir);
        assert_eq!(disk_calib2.pool_plans["ag_cg"].plan, "PRO");
        assert_eq!(disk_calib2.pool_plans["ag_cg"].epoch, 1);
        assert_eq!(disk_calib2.recent_samples["ag_cg"][0].plan, "PRO");
        assert_eq!(disk_hist2.daily_pool_caps[2].plan, "PRO");

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_backfill_merges_same_day_empty_and_pro_caps_without_loss() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_merge_backfill_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let now = now_unix_secs();
        let d_same = unix_secs_to_ymd(now - 86_400.0);
        let d_old = unix_secs_to_ymd(now - 2.0 * 86_400.0);

        let history = TelemetryHistory {
            daily_pool_caps: vec![
                DailyPoolCap {
                    date_ymd: d_old.clone(),
                    pool: "ag_gem".to_string(),
                    sum_weighted: 80_000.0,
                    sum_usd: 0.10,
                    sum_pct: 1.0,
                    samples: 1,
                    plan: String::new(),
                },
                DailyPoolCap {
                    date_ymd: d_same.clone(),
                    pool: "ag_gem".to_string(),
                    sum_weighted: 100_000.0,
                    sum_usd: 0.12,
                    sum_pct: 1.0,
                    samples: 2,
                    plan: String::new(),
                },
                DailyPoolCap {
                    date_ymd: d_same.clone(),
                    pool: "ag_gem".to_string(),
                    sum_weighted: 200_000.0,
                    sum_usd: 0.24,
                    sum_pct: 2.0,
                    samples: 3,
                    plan: "PRO".to_string(),
                },
            ],
            ..Default::default()
        };
        atomic_write_json(&data_dir.join("telemetry_history.json"), &history).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        // 先建立冷锚点再紧接着以 dt < 5s 触发提前返回，仍应触发同日合并与落盘
        assert!(!tel.record_quota_observation_with_plan(
            &data_dir,
            "ag_gem",
            10.0,
            None,
            now - 10.0,
            "PRO"
        ));
        let disk_hist = load_history(&data_dir);
        let same_day_caps: Vec<&DailyPoolCap> = disk_hist
            .daily_pool_caps
            .iter()
            .filter(|c| c.pool == "ag_gem" && c.date_ymd == d_same)
            .collect();
        assert_eq!(same_day_caps.len(), 1);
        assert_eq!(same_day_caps[0].plan, "PRO");
        assert_eq!(same_day_caps[0].samples, 5);
        assert!((same_day_caps[0].sum_weighted - 300_000.0).abs() < 1e-6);
        assert!((same_day_caps[0].sum_usd - 0.36).abs() < 1e-6);
        assert!((same_day_caps[0].sum_pct - 3.0).abs() < 1e-6);

        let caps = tel.build_pool_caps_map(false);
        let pt_same = caps["ag_gem"]
            .daily_series
            .iter()
            .find(|p| p.date_ymd == d_same)
            .unwrap();
        assert_eq!(pt_same.plan, "PRO");
        assert_eq!(pt_same.samples, 5);
        // 7 天滚动窗口内聚合 d_old (80k/1%) 与 d_same (300k/3%) => 380k/4% * 100 = 9_500_000.0，samples 仍为当日合并样本数 5
        assert!((pt_same.est_capacity_tokens.unwrap() - 9_500_000.0).abs() < 1e-6);
        assert!((pt_same.est_capacity_usd.unwrap() - 11.5).abs() < 1e-6);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_epoch2_ultra_never_absorbs_legacy_empty_plan_samples_or_days() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_epoch2_guard_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let now = now_unix_secs();
        let d_legacy = unix_secs_to_ymd(now - 3.0 * 86_400.0);
        let d_pro = unix_secs_to_ymd(now - 2.0 * 86_400.0);

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        tel.calib.pool_plans.insert(
            "ag_gem".to_string(),
            PoolPlanEpoch {
                plan: "ULTRA".to_string(),
                epoch: 2,
                since_ts: now - 500.0,
                history: vec![PlanChangePoint {
                    ts: now - 500.0,
                    plan: "ULTRA".to_string(),
                }],
            },
        );
        // 故意注入残余空 plan 样本（甚至时间戳在 since_ts 之后）与 2 条 ULTRA 样本（不足 3 条）
        tel.calib.recent_samples.insert(
            "ag_gem".to_string(),
            vec![
                PoolCapSample {
                    ts: now - 300.0,
                    date_ymd: d_legacy.clone(),
                    delta_pct: 2.0,
                    delta_usd: 0.2,
                    delta_weighted: 200_000.0,
                    plan: String::new(),
                },
                PoolCapSample {
                    ts: now - 200.0,
                    date_ymd: unix_secs_to_ymd(now),
                    delta_pct: 1.0,
                    delta_usd: 0.5,
                    delta_weighted: 500_000.0,
                    plan: "ULTRA".to_string(),
                },
                PoolCapSample {
                    ts: now - 100.0,
                    date_ymd: unix_secs_to_ymd(now),
                    delta_pct: 1.0,
                    delta_usd: 0.5,
                    delta_weighted: 500_000.0,
                    plan: "ULTRA".to_string(),
                },
            ],
        );
        // 历史日点中意外残留的空 plan 与旧 PRO 记录（且 d_legacy 有两条同日空 plan 应累加）
        tel.history.daily_pool_caps = vec![
            DailyPoolCap {
                date_ymd: d_legacy.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 100_000.0,
                sum_usd: 0.1,
                sum_pct: 1.0,
                samples: 1,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d_legacy.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 200_000.0,
                sum_usd: 0.2,
                sum_pct: 2.0,
                samples: 2,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d_pro.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 150_000.0,
                sum_usd: 0.15,
                sum_pct: 1.5,
                samples: 2,
                plan: "PRO".to_string(),
            },
        ];

        // epoch >= 2 时 backfill_empty_plan_for_pool 绝不把空 plan 改成 ULTRA
        assert!(!tel.backfill_empty_plan_for_pool(&data_dir, "ag_gem", "ULTRA"));
        assert_eq!(tel.calib.recent_samples["ag_gem"][0].plan, "");

        let caps = tel.build_pool_caps_map(false);
        let cap = &caps["ag_gem"];
        // 空 plan 样本被排除，仅 2 条 ULTRA 样本 -> 采集中（None），绝不混入空 plan 凑满 3 条
        assert_eq!(cap.total_samples, 2);
        assert!(cap.est_capacity_tokens.is_none());

        // 历史日点中的空 plan 归为 "历史" 且同日累加，绝不归入 "ULTRA"
        assert!(cap.daily_series.iter().all(|p| p.plan != "ULTRA"));
        let legacy_pt = cap
            .daily_series
            .iter()
            .find(|p| p.date_ymd == d_legacy)
            .unwrap();
        assert_eq!(legacy_pt.plan, "历史");
        assert_eq!(legacy_pt.samples, 3);
        assert!((legacy_pt.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);

        let pro_pt = cap
            .daily_series
            .iter()
            .find(|p| p.date_ymd == d_pro)
            .unwrap();
        assert_eq!(pro_pt.plan, "PRO");

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_5h_7d_ratio_fusion_and_model_three_rate_fit() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_5h7d_fusion_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let reset_5h = now + 10_000.0;
        let reset_7d = now + 500_000.0;

        // 5h 与 7d 初始锚点 + 越过冷启整点跳变（0.0 -> 1.0）清除 cold_anchor
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_5h), now - 5_200.0, "PRO"));
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 1.0, Some(reset_5h), now - 5_000.0, "PRO"));
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 0.0, Some(reset_7d), now - 5_000.0, "PRO"));

        // 注入 6 条带线性可解关系的事件并同步推进 5h 与 7d (d5 / d7 = 10.0) => K = 10.0
        let mut p5 = 1.0_f64;
        let mut p7 = 0.0_f64;
        for i in 0..6 {
            let t0 = now - 4_500.0 + (i as f64) * 600.0;
            let in_tok = 40_000 + (i % 3) * 20_000;
            let cr_tok = 200_000 + ((i * 2) % 4) * 100_000;
            let out_tok = 5_000 + (i % 2) * 5_000;
            tel.events.push(TokenEvent {
                ts: t0 + 10.0,
                model: "gemini-4-neon".to_string(),
                pool: "ag_gem".to_string(),
                input_tokens: in_tok,
                cache_read_tokens: cr_tok,
                output_tokens: out_tok,
                session_id: "s-fit".to_string(),
                is_cache_drop: false,
            });
            let d5 = (in_tok as f64 * 40.0 + cr_tok as f64 * 4.0 + out_tok as f64 * 200.0)
                / 1_000_000.0;
            p5 += d5;
            p7 += d5 / 10.0;
            assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", p5, Some(reset_5h), t0 + 100.0, "PRO"));
            assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", p7, Some(reset_7d), t0 + 100.0, "PRO"));
        }

        let caps_wk = tel.build_pool_caps_map(true);
        let gem_wk = &caps_wk["ag_gem"];
        assert!(gem_wk.ratio_5h_7d_k.is_some());
        assert!((gem_wk.ratio_5h_7d_k.unwrap() - 10.0).abs() < 0.2, "k={:?}", gem_wk.ratio_5h_7d_k);
        assert!(gem_wk.est_capacity_tokens.is_some());

        let ins = tel.build_insights("ag_gem", "5h", "auto");
        let row = ins.models.iter().find(|m| m.model_id == "gemini-4-neon").unwrap();
        assert_eq!(row.fit_mode, "three_rate");
        assert!(row.in_per_m.is_some());
        assert!(row.cache_per_m.is_some());
        assert!(row.out_per_m.is_some());
        assert!(row.composite_per_m.is_some());
        assert!(row.r_squared.is_some());
        assert_eq!(row.fit_samples, 6);
        let expected_cap_5h_tok = (100.0 / row.composite_per_m.unwrap()) * 1_000_000.0;
        assert!(
            (row.cap_5h_tokens.unwrap() - expected_cap_5h_tok).abs() < 1.0,
            "cap_5h_tokens={:?} expected={expected_cap_5h_tok}",
            row.cap_5h_tokens
        );
        let (in_r, cr_r, out_r) = model_rates_with_pricing(&tel.pricing, "gemini-4-neon");
        let blended = compute_composite_per_m(in_r, cr_r, out_r);
        let expected_cap_5h_usd = (expected_cap_5h_tok / 1_000_000.0) * blended;
        assert!(
            (row.cap_5h_usd.unwrap() - expected_cap_5h_usd).abs() < 1e-4,
            "cap_5h_usd={:?} expected={expected_cap_5h_usd}",
            row.cap_5h_usd
        );
        assert!(row.cap_7d_tokens.unwrap() > row.cap_5h_tokens.unwrap() * 5.0);
        assert!(row.cap_7d_usd.unwrap() > row.cap_5h_usd.unwrap() * 5.0);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_rolling_7d_pool_cap_and_daily_series_sync() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_rolling_7d_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let today = unix_secs_to_ymd(now);
        let d_ago_2 = unix_secs_to_ymd(now - 2.0 * 86_400.0);
        let d_ago_9 = unix_secs_to_ymd(now - 9.0 * 86_400.0);

        let mut samples = Vec::new();
        // 9 天前的老样本（估值 $100），不应进入近 7 天窗口
        for i in 0..4 {
            samples.push(PoolCapSample {
                ts: now - 9.0 * 86_400.0 + (i as f64) * 60.0,
                date_ymd: d_ago_9.clone(),
                delta_pct: 1.0,
                delta_usd: 1.0,
                delta_weighted: 100_000.0,
                plan: "PRO".to_string(),
            });
        }
        // 近 2 天前共 25 条样本（超过原 20 条上限，全部保留，每条估值 $20 -> 500k tok）
        for i in 0..25 {
            samples.push(PoolCapSample {
                ts: now - 2.0 * 86_400.0 + (i as f64) * 60.0,
                date_ymd: d_ago_2.clone(),
                delta_pct: 1.0,
                delta_usd: 0.20,
                delta_weighted: 50_000.0,
                plan: "PRO".to_string(),
            });
        }
        // 今天 2 条样本：1 条正常 ($20)，1 条极端离群 ($90 -> 被 15% 修剪剔除)
        samples.push(PoolCapSample {
            ts: now - 120.0,
            date_ymd: today.clone(),
            delta_pct: 1.0,
            delta_usd: 0.20,
            delta_weighted: 50_000.0,
            plan: "PRO".to_string(),
        });
        samples.push(PoolCapSample {
            ts: now - 60.0,
            date_ymd: today.clone(),
            delta_pct: 1.0,
            delta_usd: 0.90,
            delta_weighted: 300_000.0,
            plan: "PRO".to_string(),
        });
        tel.calib.recent_samples.insert("ag_gem".to_string(), samples);
        tel.calib.pool_plans.insert(
            "ag_gem".to_string(),
            PoolPlanEpoch {
                plan: "PRO".to_string(),
                epoch: 1,
                since_ts: now - 10.0 * 86_400.0,
                history: Vec::new(),
            },
        );
        tel.history.daily_pool_caps = vec![
            DailyPoolCap {
                date_ymd: d_ago_9.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 400_000.0,
                sum_usd: 4.0,
                sum_pct: 4.0,
                samples: 4,
                plan: "PRO".to_string(),
            },
            DailyPoolCap {
                date_ymd: d_ago_2.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 1_250_000.0,
                sum_usd: 5.0,
                sum_pct: 25.0,
                samples: 25,
                plan: "PRO".to_string(),
            },
            DailyPoolCap {
                date_ymd: today.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 350_000.0,
                sum_usd: 1.1,
                sum_pct: 2.0,
                samples: 2,
                plan: "PRO".to_string(),
            },
        ];

        let caps = tel.build_pool_caps_map(false);
        let cap = &caps["ag_gem"];
        // 近 7 天窗口内最早一条有效样本为 d_ago_2
        assert_eq!(cap.window_start_ymd.as_deref(), Some(d_ago_2.as_str()));
        // 近 7 天共 27 条样本（未截断为 20 条），修剪极端离群后精确收敛至 $20.0 / 5.0M
        assert!((cap.est_capacity_usd.unwrap() - 20.0).abs() < 1e-4, "usd={:?}", cap.est_capacity_usd);
        assert!((cap.est_capacity_tokens.unwrap() - 5_000_000.0).abs() < 1.0, "tok={:?}", cap.est_capacity_tokens);

        // 今天点与顶部估计 100% 一致，且 samples 仍记录当日新增样本数 2、window_samples 为 7 天窗口样本数 27
        let pt_today = cap.daily_series.iter().find(|p| p.date_ymd == today).unwrap();
        assert_eq!(pt_today.samples, 2);
        assert_eq!(pt_today.window_samples, 27);
        let pt_d2 = cap.daily_series.iter().find(|p| p.date_ymd == d_ago_2).unwrap();
        assert_eq!(pt_d2.samples, 25);
        assert_eq!(pt_d2.window_samples, 25);
        let pt_d9 = cap.daily_series.iter().find(|p| p.date_ymd == d_ago_9).unwrap();
        assert_eq!(pt_d9.samples, 4);
        assert_eq!(pt_d9.window_samples, 4);
        assert!((pt_today.est_capacity_usd.unwrap() - cap.est_capacity_usd.unwrap()).abs() < 1e-6);
        assert!((pt_today.est_capacity_tokens.unwrap() - cap.est_capacity_tokens.unwrap()).abs() < 1e-6);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_pool_caps_pair_and_daily_window_samples_fallback() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_caps_pair_fallback_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let today = unix_secs_to_ymd(now);
        let d_ago_3 = unix_secs_to_ymd(now - 3.0 * 86_400.0);

        tel.calib.models.insert(
            "gemini-3-pro".to_string(),
            ModelCalibEntry {
                sum_weighted: 500_000.0,
                sum_usd: 2.0,
                sum_pct: 10.0,
                sum_pct_usd: 10.0,
                samples: 5,
                raw_obs: Vec::new(),
            },
        );
        tel.calib
            .ratio_5h_7d_samples
            .insert("ag_gem".to_string(), vec![(10.0, 1.0, now - 100.0), (20.0, 2.0, now - 50.0)]);
        tel.history.daily_pool_caps = vec![
            DailyPoolCap {
                date_ymd: d_ago_3.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 300_000.0,
                sum_usd: 1.2,
                sum_pct: 6.0,
                samples: 3,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: today.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 200_000.0,
                sum_usd: 0.8,
                sum_pct: 4.0,
                samples: 2,
                plan: String::new(),
            },
        ];

        let (pair_5h, pair_wk) = tel.build_pool_caps_pair();
        let legacy_5h = tel.build_pool_caps_map(false);
        let legacy_wk = tel.build_pool_caps_map(true);

        assert_eq!(
            pair_5h["ag_gem"].est_capacity_tokens,
            legacy_5h["ag_gem"].est_capacity_tokens
        );
        assert_eq!(
            pair_wk["ag_gem"].est_capacity_tokens,
            legacy_wk["ag_gem"].est_capacity_tokens
        );
        let pt_d3 = pair_5h["ag_gem"]
            .daily_series
            .iter()
            .find(|p| p.date_ymd == d_ago_3)
            .unwrap();
        assert_eq!(pt_d3.samples, 3);
        assert_eq!(pt_d3.window_samples, 3);
        let pt_today = pair_5h["ag_gem"]
            .daily_series
            .iter()
            .find(|p| p.date_ymd == today)
            .unwrap();
        assert_eq!(pt_today.samples, 2);
        assert_eq!(pt_today.window_samples, 5);

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_collinear_model_fit_degrades_honestly_without_fake_three_rates() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_collinear_honest_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();

        // 注入 1 条当前事件使模型进入主表
        tel.events.push(TokenEvent {
            ts: now - 60.0,
            model: "claude-opus-4-6-thinking".to_string(),
            pool: "ag_cg".to_string(),
            input_tokens: 50_000,
            cache_read_tokens: 200_000,
            output_tokens: 10_000,
            session_id: "sess-col".to_string(),
            is_cache_drop: false,
        });

        // 注入三元 R² < 0.50 的共线/固定步长观测 -> 方法 2 采用官方比例先验中心岭回归，产出 prior_ratio 正三项且拟合度不为 0
        let raw_obs: Vec<RawCalibObs> = (0..6)
            .map(|i| RawCalibObs {
                d_in: (40_000 + (i % 3) * 20_000) as f64,
                d_cr: (200_000 + ((i * 2) % 4) * 100_000) as f64,
                d_out: (5_000 + (i % 2) * 5_000) as f64,
                d_pct: 2.0,
            })
            .collect();
        tel.calib.models.insert(
            "claude-opus-4-6-thinking".to_string(),
            ModelCalibEntry {
                sum_weighted: 500_000.0,
                sum_usd: 1.5,
                sum_pct: 12.0,
                sum_pct_usd: 12.0,
                samples: 6,
                raw_obs,
            },
        );

        let ins = tel.build_insights("ag_cg", "5h", "auto");
        let row = ins
            .models
            .iter()
            .find(|m| m.model_id == "claude-opus-4-6-thinking")
            .unwrap();
        assert_eq!(row.fit_mode, "prior_ratio");
        assert!(row.in_per_m.unwrap_or(0.0) > 0.0);
        assert!(row.cache_per_m.unwrap_or(-1.0) >= 0.0);
        assert!(row.out_per_m.unwrap_or(0.0) > 0.0);
        assert!(row.r_squared.unwrap_or(0.0) > 0.5);
        assert!(row.composite_per_m.is_some());
        assert!(row.cap_5h_tokens.is_some());
        assert!(row.cap_5h_usd.is_some());

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_turns_db_backfill_and_turn_details_no_missing_or_truncation() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_turns_db_backfill_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        let brain_dir = tmp_root.join("brain");
        fs::create_dir_all(&data_dir).unwrap();

        let sess_id = "sess-backfill-1234";
        let log_dir = brain_dir
            .join(sess_id)
            .join(".system_generated")
            .join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let now = now_unix_secs();

        // 写入 650 轮历史记录（包含 20 天前的历史轮次，验证既不被 600 截断也不受 14 天 events 裁剪影响）
        let mut transcript = String::new();
        for i in 0..650_u64 {
            let ts = if i < 14 {
                now - 20.0 * 86_400.0 + (i as f64) * 10.0
            } else {
                now - 3600.0 + (i as f64) * 2.0
            };
            let model = if i < 14 {
                "gemini-3-pro"
            } else {
                "gemini-4-neon"
            };
            let line = serde_json::json!({
                "type": "PLANNER_RESPONSE",
                "model": model,
                "input_tokens": 100 + i,
                "cache_read_tokens": 500,
                "output_tokens": 20,
                "created_at": ts,
            });
            transcript.push_str(&line.to_string());
            transcript.push('\n');
        }
        fs::write(log_dir.join("transcript.jsonl"), transcript).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir.clone()));
        tel.scan_incremental();
        // 再次扫描幂等，不产生重复行
        tel.scan_incremental();

        let db_all = turn_log::query_unified_turns(&data_dir, None, Some("ag_gem"));
        assert_eq!(db_all.len(), 650);

        // 即使内存 events 清空，all 窗口下 turn_details 依然完整返回全部 650 轮（含 20 天前那 14 轮）
        tel.events.clear();
        let ins_all = tel.build_insights("ag_gem", "all", "auto");
        assert_eq!(ins_all.turn_details.len(), 650);
        let old_model_turns = ins_all
            .turn_details
            .iter()
            .filter(|t| t.model_id == "gemini-3-pro")
            .count();
        assert_eq!(old_model_turns, 14);
        assert!(ins_all
            .turn_details
            .iter()
            .all(|t| t.session_short == "#sess"));

        // 如果有仅存在于内存 events 的新轮次，也会兜底合并且去重
        tel.events.push(TokenEvent {
            ts: now - 10.0,
            model: "gemini-4-neon".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 999,
            cache_read_tokens: 1000,
            output_tokens: 50,
            session_id: sess_id.to_string(),
            is_cache_drop: false,
        });
        let ins_5h = tel.build_insights("ag_gem", "5h", "auto");
        assert!(ins_5h.turn_details.iter().any(|t| t.input_tokens == 999));

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn test_window_ratio_samples_and_antidistortion_safeguards() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_window_ratio_safeguard_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        let data_dir = tmp_root.join("data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
        let now = now_unix_secs();
        let reset_w1 = now - 20_000.0;
        let reset_w2 = now + 10_000.0;
        let reset_7d = now + 500_000.0;

        let push_ev = |tel: &mut LocalTelemetry, ts: f64, in_tok: u64| {
            tel.events.push(TokenEvent {
                ts,
                model: "gemini-4-neon".to_string(),
                pool: "ag_gem".to_string(),
                input_tokens: in_tok,
                cache_read_tokens: 0,
                output_tokens: 0,
                session_id: "s-win".to_string(),
                is_cache_drop: false,
            });
        };

        // 注入一条早期的失真小步长样本（k = 30x），验证窗口样本达 2 条后优先使用窗口样本而非它
        tel.calib
            .ratio_5h_7d_samples
            .entry("ag_gem".to_string())
            .or_default()
            .push((30.0, 1.0, now - 40_000.0));

        // 窗口 1（5h = 0 -> 11.2 -> 16.0 -> 24.0，7d = 0 -> 1.12 -> 1.6 -> 2.4，真实倍率 K = 10）
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_w1), now - 35_000.0, "PRO"));
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 0.0, Some(reset_7d), now - 35_000.0, "PRO"));
        push_ev(&mut tel, now - 34_500.0, 100_000);
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 11.2, Some(reset_w1), now - 34_000.0, "PRO"));
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.12, Some(reset_7d), now - 34_000.0, "PRO"));
        assert!(tel.calib.ratio_window_samples.get("ag_gem").map_or(0, |v| v.len()) == 0);

        // 同一 5h 窗口内两次跨过 15% 门槛，应持续刷新最后一条记录而非重复追加
        push_ev(&mut tel, now - 33_500.0, 100_000);
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 16.0, Some(reset_w1), now - 33_000.0, "PRO"));
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.6, Some(reset_7d), now - 33_000.0, "PRO"));
        assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 1);

        push_ev(&mut tel, now - 32_500.0, 100_000);
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 24.0, Some(reset_w1), now - 32_000.0, "PRO"));
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 2.4, Some(reset_7d), now - 32_000.0, "PRO"));
        assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 1);
        assert!((tel.calib.ratio_window_samples["ag_gem"][0].0 - 24.0).abs() < 1e-6);

        // 轻微短暂回弹（24.0 -> 22.5 <= 2.0，reset_ts 未变）保持单调最大包络，不重置锚点
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 22.5, Some(reset_w1), now - 31_000.0, "PRO"));
        assert!((tel.calib.pool_anchors["ag_gem"].pct - 24.0).abs() < 1e-6);
        assert!(!tel.calib.pool_anchors["ag_gem"].cold_anchor);

        // 仅有 1 条窗口样本时，回退使用小步长样本（此时受失真小步长样本影响）
        let caps_1 = tel.build_pool_caps_map(true);
        assert!(caps_1["ag_gem"].ratio_5h_7d_k.is_some());

        // 窗口 2（reset_ts 切换为 reset_w2，5h = 0 -> 20.2，7d = 2.4 -> 4.42，真实倍率 K = 10）
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_w2), now - 5_000.0, "PRO"));
        push_ev(&mut tel, now - 4_500.0, 200_000);
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 20.2, Some(reset_w2), now - 4_000.0, "PRO"));
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 4.42, Some(reset_7d), now - 4_000.0, "PRO"));
        assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 2);

        // >= 2 条窗口样本时，优先使用高精度窗口样本，精准收敛到 K = 10.0
        let caps_2 = tel.build_pool_caps_map(true);
        let k2 = caps_2["ag_gem"].ratio_5h_7d_k.unwrap();
        assert!((k2 - 10.0).abs() < 0.1, "expected k≈10.0, got {k2}");

        // 额度耗尽 >= 99.9%：更新锚点后停止该周期后续样本累计
        let samples_before_exh = tel.calib.recent_samples["ag_gem"].len();
        push_ev(&mut tel, now - 3_500.0, 5_000_000);
        assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 100.0, Some(reset_w2), now - 3_000.0, "PRO"));
        assert!((tel.calib.pool_anchors["ag_gem"].pct - 100.0).abs() < 1e-6);
        assert!(!tel.calib.pool_anchors["ag_gem"].cold_anchor);
        assert_eq!(tel.calib.recent_samples["ag_gem"].len(), samples_before_exh);

        let _ = fs::remove_dir_all(&tmp_root);
    }
}
