use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex as StdMutex;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ReqMeta {
    pub(super) model: String,
    pub(super) routed_model: Option<String>,
    pub(super) thought_level: String,
    pub(super) session_id: String,
    pub(super) workspace_fallback: String,
    pub(super) first_ts_ms: i64,
    pub(super) last_ts_ms: i64,
    pub(super) last_type: String,
    pub(super) terminal: bool,
    pub(super) prompt_tokens: u64,
    pub(super) cache_hit_tokens: u64,
    pub(super) completion_tokens: u64,
    pub(super) steps: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SessionMeta {
    pub(super) title: String,
    pub(super) workspace_name: String,
    pub(super) context_window: u64,
    pub(super) context_used: u64,
    pub(super) context_size: u64,
    pub(super) thought_level: String,
    pub(super) is_automation: bool,
    pub(super) status: String,
    pub(super) last_ts_ms: i64,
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
pub(super) struct CreditEntry {
    pub(super) credits: f64,
    pub(super) updated_ms: i64,
    pub(super) session_id: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ModelConfigEntry {
    pub(super) display_name: String,
    pub(super) vendor: String,
    pub(super) nominal_multiplier: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SessionRow {
    pub(super) id: String,
    pub(super) status: String,
    pub(super) last_activity_ms: i64,
    pub(super) updated_ms: i64,
    pub(super) deleted_at: i64,
    pub(super) model: String,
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
    #[serde(default)]
    pub validation_error: Option<f64>,
    #[serde(default)]
    pub validation_tested: usize,
    #[serde(default)]
    pub validation_min_samples: usize,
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
    pub done_until: Option<f64>,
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
    pub(super) root: Option<PathBuf>,
    pub(super) data_dir: Option<PathBuf>,
    pub(super) requests: HashMap<String, ReqMeta>,
    pub(super) file_offsets: HashMap<PathBuf, u64>,
    pub(super) credits: HashMap<String, CreditEntry>,
    pub(super) sessions: Vec<SessionRow>,
    pub(super) session_meta: HashMap<String, SessionMeta>,
    pub(super) interrupted_sessions: HashMap<String, Option<i64>>,
    pub(super) model_cfg: HashMap<String, ModelConfigEntry>,
    pub(super) model_cfg_aliases: HashMap<String, ModelConfigEntry>,
    pub(super) config_stamps: HashMap<PathBuf, (u64, u128)>,
    pub(super) last_db_stamp: (u64, u128),
    pub(super) last_wal_stamp: (u64, u128),
    pub(super) has_scanned: bool,
    pub(super) persisted_wb_sigs: HashMap<String, String>,
    pub(super) persisted_wb_nominals: HashMap<String, Option<f64>>,
    pub(super) persisted_wb_models: HashMap<String, String>,
    pub(super) updated_at: f64,
    pub(super) cached_summary: StdMutex<Option<WorkbuddySummary>>,
}

