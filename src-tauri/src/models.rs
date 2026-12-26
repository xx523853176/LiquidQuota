//! 全项目统一数据契约（供多数据源归一化、联合拟合与跨源聚合使用）。

use serde::{Deserialize, Serialize};

/// 跨源归一化的单轮 / 单请求用量记录
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct UnifiedTurn {
    pub ts: f64,
    pub source: String,
    pub pool: String,
    pub session_id: String,
    pub session_title: String,
    pub workspace_name: String,
    pub model_id: String,
    pub display_name: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub credits: Option<f64>,
    pub steps: u32,
    pub nominal_multiplier: Option<f64>,
    #[serde(default)]
    pub routed_model: Option<String>,
}
