//! 全项目统一数据契约（供多数据源归一化、联合拟合与跨源聚合使用）。

use serde::{Deserialize, Serialize};

/// 额度池计量口径
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PoolKind {
    /// 百分比剩余池（如 Antigravity 的 ag_gem / ag_cg）
    #[default]
    QuotaPct,
    /// 积分余额池（如 WorkBuddy 的包月/赠送积分）
    CreditBalance,
}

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

/// 跨源归一化的额度池当前状态
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct UnifiedPoolState {
    pub pool: String,
    pub kind: PoolKind,
    pub plan: String,
    pub remaining: Option<f64>,
    pub total: Option<f64>,
    pub used_pct: Option<f64>,
    pub reset_or_expire_ts: Option<f64>,
}

/// 跨源统一的模型费率 / 倍率拟合结果
#[allow(dead_code)]
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct UnifiedModelFit {
    pub model_id: String,
    pub pool: String,
    pub in_per_m: Option<f64>,
    pub cache_per_m: Option<f64>,
    pub out_per_m: Option<f64>,
    pub composite_per_m: Option<f64>,
    pub est_multiplier: Option<f64>,
    pub nominal_multiplier: Option<f64>,
    pub r_squared: Option<f64>,
    pub sample_count: u32,
}
