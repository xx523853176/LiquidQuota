//! 全项目统一数据契约（供多数据源归一化、联合拟合与跨源聚合使用）。

use serde::{Deserialize, Serialize};

/// Three disjoint counters. Cached input and reasoning output are subsets of
/// the corresponding provider totals, never additional traffic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TokenUsage {
    pub uncached: u64,
    pub cached: u64,
    pub output: u64,
}

impl TokenUsage {
    pub fn from_prompt(prompt: u64, cached: u64, output: u64) -> Self {
        let cached = cached.min(prompt);
        Self {
            uncached: prompt - cached,
            cached,
            output,
        }
    }

    pub fn prompt(self) -> u64 {
        self.uncached.saturating_add(self.cached)
    }

    pub fn total(self) -> u64 {
        self.prompt().saturating_add(self.output)
    }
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
    /// Uncached input only. Add cache_read_tokens once to obtain the full prompt.
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub credits: Option<f64>,
    pub steps: u32,
    pub nominal_multiplier: Option<f64>,
    #[serde(default)]
    pub routed_model: Option<String>,
}
