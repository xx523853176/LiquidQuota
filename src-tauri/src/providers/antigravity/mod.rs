mod calibration;
pub(crate) use calibration::{estimate_trimmed_pool_cap,assess_fees};
mod insights;
pub(crate) mod joint;
pub(crate) mod proc_tree;
mod session_flow;
mod telemetry;

#[cfg(test)]
mod tests;

use crate::analytics::RawCalibObs;
use crate::pricing::PricingCache;
use crate::providers::google_web::now_unix_secs;
use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
const FOURTEEN_DAYS_SECS: f64 = 14.0 * 86_400.0;
const FIVE_HOURS_SECS: f64 = 5.0 * 3_600.0;
const CACHE_DROP_INPUT_THRESHOLD: u64 = 20_000;
const ACTIVE_GAP_SECS: f64 = 600.0;
pub(crate) const WORK_DONE_SECS: f64 = 60.0;
const MIN_CALIB_SAMPLES: u32 = 5;
const MIN_CALIB_SUM_PCT: f64 = 3.0;
const FAST_CALIB_SAMPLES: u32 = 3;
const FAST_CALIB_SUM_PCT: f64 = 5.0;
const MAX_RAW_OBS_PER_MODEL: usize = 500;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineChange {
    ts: f64,
    epoch: u32,
    from: Option<String>,
    to: String,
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
    pub price_models: HashMap<String,std::collections::BTreeSet<String>>,
    // 按额度池和周期隔离。切换套餐时清除该池两个周期的联合样本与基准。
    joint_samples: HashMap<String, Vec<joint::Sample>>,
    baseline_ids: HashMap<String, String>,
    baseline_history: HashMap<String, Vec<BaselineChange>>,
    pub models: HashMap<String, ModelCalibEntry>,
    pub weekly_models: HashMap<String, ModelCalibEntry>,
    #[serde(default)]
    pub plan_models: HashMap<String, HashMap<String, ModelCalibEntry>>,
    #[serde(default)]
    pub plan_weekly_models: HashMap<String, HashMap<String, ModelCalibEntry>>,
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
    #[serde(default)]
    pub equiv_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SessionInstanceNode {
    pub kind: String,
    pub label: String,
    #[serde(default)]
    pub agent_type: String,
    pub session_id: String,
    pub short_id: String,
    pub pool: String,
    pub is_active: bool,
    pub work_state: String,
    pub action_label: String,
    #[serde(default)]
    pub action_detail: String,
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
    #[serde(default)]
    pub compact_count: u32,
    #[serde(default)]
    pub equiv_usd: f64,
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
    #[serde(default)]
    pub active_subagent_count: u32,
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
    #[serde(default)]
    pub compact_count: u32,
    #[serde(default)]
    pub equiv_usd: f64,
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
    #[serde(default)]
    pub display_r_squared: Option<f64>,
    pub fit_confidence: String,
    pub fit_samples: u32,
    pub fit_mode: String,
    #[serde(default)]
    pub validation_error: Option<f64>,
    #[serde(default)]
    pub validation_tested: usize,
    #[serde(default)]
    pub validation_min_samples: usize,
    pub cap_5h_tokens: Option<f64>,
    pub cap_5h_usd: Option<f64>,
    pub cap_7d_tokens: Option<f64>,
    pub cap_7d_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cap_7d_source: Option<String>,
    pub cap_7d_samples: u32,
    pub daily_series:Vec<DailyCapPoint>,
    pub weekly_series:Vec<DailyCapPoint>,
    #[serde(default)]
    pub latest_obs_ts: Option<f64>,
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
    pub price_since:f64,
    pub priced_samples:usize,
    pub fee_check:serde_json::Value,
    pub pool: String,
    pub reference_id: Option<String>,
    pub reference_options: Vec<String>,
    pub reference_history: Vec<BaselineChange>,
    pub est_capacity_tokens: Option<f64>,
    pub est_capacity_usd: Option<f64>,
    pub baseline_model: Option<String>,
    pub total_samples: u32,
    pub total_sum_pct: f64,
    #[serde(default)]
    pub window_samples: u32,
    pub window_ratio_sample_count: u32,
    pub daily_series: Vec<DailyCapPoint>,
    /// 当前套餐标识（如 PRO / ULTRA）与纪元信息
    pub plan: String,
    pub plan_epoch: u32,
    pub plan_since_ts: Option<f64>,
    pub plan_history: Vec<PlanChangePoint>,
    pub ratio_5h_7d_k: Option<f64>,
    pub window_start_ymd: Option<String>,
    #[serde(default)]
    pub latest_sample_ts: Option<f64>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorKind {
    RateLimited,
    StreamRetry,
    NetworkRetry,
    ServiceRetry,
    Aborted,
    ToolError,
    GenericError,
}

#[derive(Debug, Default, Clone)]
pub(super) struct ToolCallsMeta {
    pub names: Vec<String>,
    pub has_bypass: bool,
    pub hint: Option<String>,
    pub subagent_roles: Vec<String>,
    pub subagent_types: Vec<String>,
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

fn parse_args_object(args: Option<&Value>) -> Option<std::borrow::Cow<'_, Value>> {
    let val = args?;
    match val {
        Value::Object(_) => Some(std::borrow::Cow::Borrowed(val)),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(|v| v.is_object())
            .map(std::borrow::Cow::Owned),
        _ => None,
    }
}

fn args_has_bypass_sandbox(args: Option<&Value>) -> bool {
    let Some(obj) = parse_args_object(args) else {
        return false;
    };
    obj.get("BypassSandbox")
        .or_else(|| obj.get("bypassSandbox"))
        .is_some_and(value_is_truthy)
}

fn is_suspicious_secret_hint(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("bearer")
        || lower.contains("apikey")
        || lower.contains("api_key")
        || lower.contains("api-key")
    {
        return true;
    }
    if lower.contains("--") && s.len() > 18 {
        return true;
    }
    // 过滤含 key= 或 key: 或单独 "key" 长串
    if lower.contains("key=") || lower.contains("key:") || lower.split_whitespace().any(|w| w == "key") {
        return true;
    }
    false
}

fn sanitize_short_hint(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() || is_suspicious_secret_hint(trimmed) {
        return None;
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        Some(trimmed.to_string())
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        Some(out)
    }
}

fn extract_path_basename(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return None;
    }
    let seg = trimmed
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())?;
    if seg.is_empty() || (seg.len() == 2 && seg.ends_with(':')) {
        return None;
    }
    sanitize_short_hint(seg, 28)
}

fn extract_cmd_first_word(raw: &str) -> Option<String> {
    let first = raw.split_whitespace().next()?;
    let trimmed = first.trim_matches('"').trim_matches('\'');
    let base = trimmed
        .rsplit(['/', '\\'])
        .find(|s| !s.is_empty())
        .unwrap_or(trimmed);
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
    if base.is_empty()
        || base.len() > 24
        || !base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    if is_suspicious_secret_hint(base) {
        return None;
    }
    Some(base.to_string())
}

fn extract_tool_hint(tool_name: &str, args: Option<&Value>) -> Option<String> {
    let obj = parse_args_object(args);
    match tool_name {
        "run_command" | "send_command_input" | "command_status" => {
            let map = obj.as_deref()?.as_object()?;
            if let Some(summary) = map
                .get("toolSummary")
                .or_else(|| map.get("tool_summary"))
                .and_then(|v| v.as_str())
            {
                if let Some(h) = sanitize_short_hint(summary, 28) {
                    return Some(h);
                }
            }
            if let Some(cmd) = map
                .get("CommandLine")
                .or_else(|| map.get("command"))
                .and_then(|v| v.as_str())
            {
                return extract_cmd_first_word(cmd);
            }
            None
        }
        "read_file"
        | "view_file"
        | "edit_file"
        | "write_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content" => {
            let map = obj.as_deref()?.as_object()?;
            let path_val = map
                .get("Path")
                .or_else(|| map.get("path"))
                .or_else(|| map.get("TargetFile"))
                .or_else(|| map.get("AbsolutePath"))
                .and_then(|v| v.as_str())?;
            extract_path_basename(path_val)
        }
        "call_mcp_tool" => {
            let map = obj.as_deref()?.as_object()?;
            let name = map
                .get("tool")
                .or_else(|| map.get("name"))
                .or_else(|| map.get("tool_name"))
                .and_then(|v| v.as_str())?;
            let short = name.rsplit([':', '/', '.']).next().unwrap_or(name);
            sanitize_short_hint(short, 24)
        }
        other if other.starts_with("mcp_") => {
            let trimmed = other.strip_prefix("mcp_").unwrap_or(other);
            let short = trimmed.rsplit("__").next().unwrap_or(trimmed);
            sanitize_short_hint(short, 24)
        }
        _ => None,
    }
}

fn tool_hint_priority(tool_name: &str) -> u8 {
    match tool_name {
        "ask_question" => 4,
        "run_command" | "send_command_input" | "command_status" => 3,
        "browser" | "call_mcp_tool" => 2,
        other if other.starts_with("browser_") || other.starts_with("mcp_") => 2,
        "read_file"
        | "view_file"
        | "list_dir"
        | "find_by_name"
        | "grep_search"
        | "edit_file"
        | "write_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content" => 1,
        _ => 0,
    }
}

fn deserialize_tool_calls_meta<'de, D>(deserializer: D) -> Result<ToolCallsMeta, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct ToolCallsVisitor;
    impl<'de> serde::de::Visitor<'de> for ToolCallsVisitor {
        type Value = ToolCallsMeta;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("optional array of tool call objects")
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(ToolCallsMeta::default())
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(ToolCallsMeta::default())
        }
        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut meta = ToolCallsMeta::default();
            let mut best_hint_prio: u8 = 0;
            while let Some(item) = seq.next_element::<RawToolCallMeta>()? {
                if let Some(n) = item.name {
                    let trimmed = n.trim();
                    if !trimmed.is_empty() {
                        meta.names.push(trimmed.to_string());
                        let prio = tool_hint_priority(trimmed);
                        if meta.hint.is_none() || prio > best_hint_prio {
                            if let Some(h) = extract_tool_hint(trimmed, item.args.as_ref()) {
                                meta.hint = Some(h);
                                best_hint_prio = prio;
                            }
                        }
                        if trimmed == "invoke_subagent" {
                            if let Some(obj) = parse_args_object(item.args.as_ref()) {
                                if let Some(role) = obj
                                    .get("Role")
                                    .or_else(|| obj.get("role"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().trim_matches('"').trim())
                                    .filter(|s| !s.is_empty())
                                {
                                    meta.subagent_roles.push(role.to_string());
                                }
                                if let Some(tn) = obj
                                    .get("TypeName")
                                    .or_else(|| obj.get("typeName"))
                                    .or_else(|| obj.get("type_name"))
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.trim().trim_matches('"').trim())
                                    .filter(|s| !s.is_empty())
                                {
                                    meta.subagent_types.push(tn.to_string());
                                }
                            }
                        }
                    }
                }
                if args_has_bypass_sandbox(item.args.as_ref()) {
                    meta.has_bypass = true;
                }
            }
            Ok(meta)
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
    tool_calls: ToolCallsMeta,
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
    last_tool_hint: Option<String>,
    last_tool_bypass_sandbox: bool,
    pending_tool_count: usize,
    last_ts: f64,
    last_file_mtime: f64,
    error_streak: u32,
    last_error_kind: Option<ErrorKind>,
    last_error_ts: f64,
    last_compact_ts: f64,
    recent_cache_drop: bool,
    last_cache_drop_ts: f64,
    last_output_tps: Option<f64>,
    pending_planner_ts: Option<f64>,
    pending_planner_out_tokens: u64,
    compact_count: u32,
    pending_subagent_roles: std::collections::VecDeque<String>,
    pending_subagent_types: std::collections::VecDeque<String>,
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
    subagent_roles: HashMap<String, String>,
    subagent_types: HashMap<String, String>,
    session_last_hist_ts: HashMap<(String, String, String, String), f64>,
    summary_cache: SummaryMetaCache,
    cached_proc_probe: Option<(f64, Option<proc_tree::ActiveCommandProc>)>,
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
    today.checked_sub_days(chrono::Days::new(29))
        .unwrap_or(today)
        .format("%Y-%m-%d")
        .to_string()
}

fn calendar_start(ymd: String) -> Option<f64> {
    NaiveDate::parse_from_str(&ymd, "%Y-%m-%d").ok()?
        .and_hms_opt(0, 0, 0)
        .and_then(|t| Local.from_local_datetime(&t).earliest())
        .map(|t| t.timestamp() as f64)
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
