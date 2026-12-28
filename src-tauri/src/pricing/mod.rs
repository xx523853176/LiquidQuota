//! 公开模型费率表：内置兜底单价、LiteLLM 远程同步、本地缓存与 USD 估值。

mod cache;
mod fallback;
mod official;
mod parse;
mod sync;
#[cfg(test)]
mod tests;

pub use cache::{load_pricing, save_pricing};
pub use fallback::{builtin_fallback_pricing, default_model_rates};
#[cfg(test)]
pub use fallback::classify_vendor;
#[cfg(test)]
pub use parse::parse_google_ai_studio_pricing_md;
#[cfg(test)]
pub(crate) use parse::{is_dated_snapshot_suffix, parse_litellm_pricing_map};
use parse::{extract_html_blocks, extract_table_cells};
pub use sync::sync_pricing_with_prev;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

pub const GOOGLE_AI_STUDIO_PRICING_URL: &str = "https://aistudio.google.com/docs/pricing";
pub const LITELLM_PRICING_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
pub const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";
pub const FX_RATES_URL: &str = "https://open.er-api.com/v6/latest/USD";
pub const PRICING_REFRESH_SECS: f64 = 86_400.0;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CreditPackRef {
    pub platform: String,
    pub name: String,
    pub credits: f64,
    pub price_cny: f64,
    pub unit_price_cny: f64,
    pub is_default_ruler: bool,
    pub note: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub updated_at: String,
}

pub fn default_fx_rates() -> HashMap<String, f64> {
    let mut m = HashMap::new();
    m.insert("USD".to_string(), 1.0);
    m.insert("CNY".to_string(), 7.25);
    m.insert("JPY".to_string(), 155.0);
    m
}

pub fn default_credit_packs() -> Vec<CreditPackRef> {
    vec![CreditPackRef {
        platform: "WorkBuddy".to_string(),
        name: "标准加量包".to_string(),
        credits: 2000.0,
        price_cny: 100.0,
        unit_price_cny: 0.05,
        is_default_ruler: true,
        note: "20 积分 = ¥1".to_string(),
        source_url: "https://www.workbuddy.ai/".to_string(),
        updated_at: "2026-12-23".to_string(),
    }]
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModelPriceEntry {
    pub model_key: String,
    pub display_name: String,
    pub pool: String,
    pub input_per_m: f64,
    pub cache_read_per_m: f64,
    pub output_per_m: f64,
    pub max_input_tokens: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OfficialPricingSourceStatus {
    pub provider: String,
    pub name: String,
    pub url: String,
    pub ok: bool,
    pub models_count: usize,
    pub fallback_note: String,
    #[serde(default)]
    pub status_kind: String,
    #[serde(default)]
    pub http_status: u16,
    #[serde(default)]
    pub effective_url: String,
    #[serde(default)]
    pub healed_via: String,
    #[serde(default)]
    pub needs_attention: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PricingCache {
    pub tables: HashMap<String, official::Table>,
    #[serde(default)]
    pub resolved_urls: HashMap<String, String>,
    #[serde(default)]
    pub qwen_region: String,
    #[serde(default)]
    pub qwen_region_tables: HashMap<String, official::QwenRegionTable>,
    #[serde(skip)]
    pub snapshots: Vec<(f64, std::sync::Arc<PricingCache>)>,
    pub source: String,
    pub source_url: String,
    pub updated_at: f64,
    pub is_fallback: bool,
    pub prices: Vec<ModelPriceEntry>,
    #[serde(default)]
    pub official_sources: Vec<OfficialPricingSourceStatus>,
    #[serde(default = "default_fx_rates")]
    pub fx_rates: HashMap<String, f64>,
    #[serde(default)]
    pub fx_updated_at: f64,
    #[serde(default)]
    pub fx_source: String,
    #[serde(default = "default_credit_packs")]
    pub credit_packs: Vec<CreditPackRef>,
}

impl PricingCache {
    // Each boundary carries the last price sheet BEFORE the observed change.
    pub fn at(&self, ts: f64) -> &Self {
        if ts <= 0. {
            return self;
        }
        self.snapshots
            .iter()
            .find(|(end, _)| ts < *end)
            .map_or(self, |(_, table)| table.as_ref())
    }
    pub fn since<T: PartialEq>(&self, until: f64, rate: impl Fn(&Self) -> T) -> f64 {
        let value = rate(self.at(until));
        self.snapshots
            .iter()
            .rev()
            .find(|(ts, p)| *ts <= until && rate(p) != value)
            .map_or(0., |(t, _)| *t)
    }
    pub fn model_since(&self, model: &str, ts: f64) -> f64 {
        self.since(ts, |p| {
            if let Some(v) = p
                .tables
                .get("bigmodel")
                .and_then(|t| t.rates.get(&model.to_lowercase()))
            {
                return (v[0], v[1], v[2]);
            }
            model_rates_with_pricing(p, model)
        })
    }
    pub(super) fn keep_previous(&mut self, old: &Self) {
        self.snapshots = old.snapshots.clone();
        let same = self.prices.len() == old.prices.len()
            && self.prices.iter().zip(&old.prices).all(|(a, b)| {
                a.model_key == b.model_key
                    && (a.input_per_m, a.cache_read_per_m, a.output_per_m)
                        == (b.input_per_m, b.cache_read_per_m, b.output_per_m)
            })
            && self
                .tables
                .iter()
                .all(|(key, t)| old.tables.get(key).is_some_and(|x| x.rates == t.rates));
        if !same {
            let mut copy = old.clone();
            copy.snapshots.clear();
            self.snapshots
                .push((self.updated_at, std::sync::Arc::new(copy)));
        }
    }

    pub fn ensure_fx_and_packs(&mut self) {
        let defaults = default_fx_rates();
        for (k, v) in defaults {
            self.fx_rates
                .entry(k)
                .and_modify(|cur| {
                    if !cur.is_finite() || *cur <= 0.0 {
                        *cur = v;
                    }
                })
                .or_insert(v);
        }
        if self.fx_source.trim().is_empty() {
            self.fx_source = "内置参考汇率".to_string();
        }
        if self.credit_packs.is_empty()
            || self.credit_packs.iter().any(|p| {
                (p.platform == "WorkBuddy" && p.name != "标准加量包")
                    || p.source_url.trim().is_empty()
                    || p.updated_at.trim().is_empty()
                    || p.note.contains("官方标准加量包")
            })
        {
            self.credit_packs = default_credit_packs();
        }
    }

    pub fn apply_qwen_region(&mut self, region: &str) {
        let req = region.trim().to_ascii_lowercase();
        let chosen_key = if self.qwen_region_tables.contains_key(&req) {
            req
        } else if self.qwen_region_tables.contains_key(official::DEFAULT_QWEN_REGION) {
            official::DEFAULT_QWEN_REGION.to_string()
        } else if let Some(first) = self.qwen_region_tables.keys().min() {
            first.clone()
        } else {
            self.qwen_region = if req.is_empty() {
                official::DEFAULT_QWEN_REGION.to_string()
            } else {
                req
            };
            return;
        };
        let Some(rt) = self.qwen_region_tables.get(&chosen_key).cloned() else {
            return;
        };
        let cny = self
            .fx_rates
            .get("CNY")
            .copied()
            .filter(|v| *v > 0.0)
            .unwrap_or(7.25);
        let scale = if rt.currency == "CNY" { 1.0 / cny } else { 1.0 };

        self.prices.retain(|p| !p.model_key.starts_with("qwen/"));
        for (key, r) in &rt.rates {
            self.prices.push(ModelPriceEntry {
                model_key: key.clone(),
                display_name: key.clone(),
                pool: classify_model_pool(key).to_string(),
                input_per_m: r[0] * scale,
                cache_read_per_m: r[1] * scale,
                output_per_m: r[2] * scale,
                max_input_tokens: None,
            });
        }
        self.prices.sort_by(|a, b| a.model_key.cmp(&b.model_key));
        self.tables.insert(
            "qwen".to_string(),
            official::Table {
                fetched: self.updated_at,
                rates: rt.rates.clone(),
            },
        );
        self.qwen_region = chosen_key;
        if let Some(src) = self.official_sources.iter_mut().find(|s| s.provider == "qwen") {
            src.name = format!("千问({})", rt.label);
            src.models_count = rt.rates.len();
        }
    }

    pub fn merge_external_models(&mut self, models: &[(String, String, bool)]) {
        for (model_id, display_name, is_free) in models {
            let trimmed = model_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            let exists = self.prices.iter().any(|p| {
                p.model_key.eq_ignore_ascii_case(trimmed)
                    || lower == p.model_key.to_ascii_lowercase()
            });
            if exists {
                continue;
            }
            let (inp, cr, out) = if *is_free {
                (0.0, 0.0, 0.0)
            } else {
                lookup_model_rates(self, trimmed).unwrap_or((0.0, 0.0, 0.0))
            };
            let disp = if display_name.trim().is_empty() {
                trimmed.to_string()
            } else {
                display_name.clone()
            };
            self.prices.push(ModelPriceEntry {
                model_key: trimmed.to_string(),
                display_name: disp,
                pool: if *is_free {
                    "free".to_string()
                } else {
                    classify_model_pool(trimmed).to_string()
                },
                input_per_m: inp,
                cache_read_per_m: cr,
                output_per_m: out,
                max_input_tokens: None,
            });
        }
    }
}

pub fn classify_model_pool(model: &str) -> &'static str {
    let lower = model.to_ascii_lowercase();
    if ["claude", "gpt", "o1", "o3", "o4", "sonnet", "opus", "haiku"]
        .iter()
        .any(|kw| lower.contains(kw))
    {
        "ag_cg"
    } else {
        "ag_gem"
    }
}

pub fn infer_context_limit(model_id: &str, pricing: &PricingCache) -> u64 {
    let lower = model_id.to_ascii_lowercase();
    // Antigravity 客户端内部系列模型的实际可用窗口固定为 512K，
    // 避免被云端定价缓存中的模型理论上限（如 1,048,576）覆盖导致占比减半。
    if lower.contains("neon")
        || lower.contains("hydrogen")
        || lower.contains("helium")
        || lower.contains("carbon")
    {
        return 512_000;
    }
    for p in &pricing.prices {
        if let Some(lim) = p.max_input_tokens {
            if lim > 0 && lower.contains(&p.model_key.to_ascii_lowercase()) {
                return lim;
            }
        }
    }
    if lower.contains("claude")
        || lower.contains("sonnet")
        || lower.contains("opus")
        || lower.contains("haiku")
    {
        200_000
    } else if lower.contains("gpt")
        || lower.contains("o1")
        || lower.contains("o3")
        || lower.contains("o4")
    {
        128_000
    } else if lower.contains("flash")
        || lower.contains("gemini-2.5")
        || lower.contains("gemini-2.0")
        || lower.contains("gemini-1.5")
    {
        1_000_000
    } else {
        512_000
    }
}

/// 按公开费率表匹配模型单价；未匹配返回 None（不套用内置兜底价，避免伪造换算）。
pub(crate) fn lookup_model_rates(pricing: &PricingCache, model: &str) -> Option<(f64, f64, f64)> {
    let lower = model.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return None;
    }
    let mut matched: Option<&ModelPriceEntry> = None;
    let mut best_len = 0usize;
    for entry in &pricing.prices {
        let ek = entry.model_key.to_ascii_lowercase();
        if !ek.is_empty() && lower.contains(&ek) && ek.len() > best_len {
            best_len = ek.len();
            matched = Some(entry);
        }
    }
    matched.map(|m| (m.input_per_m, m.cache_read_per_m, m.output_per_m))
}

pub fn model_rates_with_pricing(pricing: &PricingCache, model: &str) -> (f64, f64, f64) {
    let lower = model.to_ascii_lowercase();
    let mut matched: Option<&ModelPriceEntry> = None;
    let mut best_len = 0usize;
    for entry in &pricing.prices {
        let ek = entry.model_key.to_ascii_lowercase();
        if !ek.is_empty() && lower.contains(&ek) && ek.len() > best_len {
            best_len = ek.len();
            matched = Some(entry);
        }
    }
    if let Some(m) = matched {
        (m.input_per_m, m.cache_read_per_m, m.output_per_m)
    } else {
        default_model_rates(model)
    }
}

pub fn estimate_event_usd_with_pricing(
    pricing: &PricingCache,
    model: &str,
    input: u64,
    cache_read: u64,
    output: u64,
) -> f64 {
    let (in_rate, cr_rate, out_rate) = model_rates_with_pricing(pricing, model);
    (input as f64 * in_rate + cache_read as f64 * cr_rate + output as f64 * out_rate) / 1_000_000.0
}
