//! 公开模型费率表：内置兜底单价、LiteLLM 远程同步、本地缓存与 USD 估值。

mod official;
use crate::config::atomic_write_json;
use crate::providers::google_web::now_unix_secs;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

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
    fn keep_previous(&mut self, old: &Self) {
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

pub fn builtin_fallback_pricing() -> PricingCache {
    PricingCache {
        tables: Default::default(),
        resolved_urls: HashMap::new(),
        qwen_region: official::DEFAULT_QWEN_REGION.to_string(),
        qwen_region_tables: HashMap::new(),
        snapshots: vec![],
        source: "内置公开参考单价 (LiteLLM 标准)".to_string(),
        source_url: LITELLM_PRICING_URL.to_string(),
        updated_at: 0.0,
        is_fallback: true,
        fx_rates: default_fx_rates(),
        fx_updated_at: 0.0,
        fx_source: "内置参考汇率".to_string(),
        credit_packs: default_credit_packs(),
        official_sources: vec![OfficialPricingSourceStatus {
            provider: "google".to_string(),
            name: "Google AI Studio 官方定价".to_string(),
            url: GOOGLE_AI_STUDIO_PRICING_URL.to_string(),
            ok: false,
            models_count: 0,
            fallback_note: "尚未同步 Google AI Studio 官方定价，当前使用内置参考价".to_string(),
            ..Default::default()
        }],
        prices: vec![
            ModelPriceEntry {
                model_key: "gemini-4-neon".to_string(),
                display_name: "Gemini 4 Neon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 2.00,
                cache_read_per_m: 0.20,
                output_per_m: 12.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-neon".to_string(),
                display_name: "Gemini Neon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 2.00,
                cache_read_per_m: 0.20,
                output_per_m: 12.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-carbon".to_string(),
                display_name: "Gemini 4 Carbon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 4.00,
                cache_read_per_m: 0.20,
                output_per_m: 20.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-carbon".to_string(),
                display_name: "Gemini Carbon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 4.00,
                cache_read_per_m: 0.20,
                output_per_m: 20.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-helium".to_string(),
                display_name: "Gemini 4 Helium".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.075,
                output_per_m: 7.50,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-helium".to_string(),
                display_name: "Gemini Helium".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.075,
                output_per_m: 7.50,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-hydrogen".to_string(),
                display_name: "Gemini 4 Hydrogen".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.075,
                output_per_m: 7.50,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-hydrogen".to_string(),
                display_name: "Gemini Hydrogen".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.075,
                output_per_m: 7.50,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-3-pro".to_string(),
                display_name: "Gemini 3 Pro".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.25,
                cache_read_per_m: 0.125,
                output_per_m: 10.0,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gemini-3-flash".to_string(),
                display_name: "Gemini 3 Flash".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.15,
                cache_read_per_m: 0.015,
                output_per_m: 0.60,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gemini-2.5-pro".to_string(),
                display_name: "Gemini 2.5 Pro".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.25,
                cache_read_per_m: 0.125,
                output_per_m: 10.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-2.5-flash".to_string(),
                display_name: "Gemini 2.5 Flash".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.15,
                cache_read_per_m: 0.015,
                output_per_m: 0.60,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "claude-sonnet-4-5".to_string(),
                display_name: "Claude Sonnet 4.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-sonnet-4".to_string(),
                display_name: "Claude Sonnet 4 / 4.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-3-7-sonnet".to_string(),
                display_name: "Claude 3.7 Sonnet".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-3-5-sonnet".to_string(),
                display_name: "Claude 3.5 Sonnet".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-sonnet-5-5".to_string(),
                display_name: "Claude Sonnet 5.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-opus-5-5".to_string(),
                display_name: "Claude Opus 5.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 5.00,
                cache_read_per_m: 0.50,
                output_per_m: 25.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-opus-4-6".to_string(),
                display_name: "Claude Opus 4.6".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 5.00,
                cache_read_per_m: 0.50,
                output_per_m: 25.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-opus-4-5".to_string(),
                display_name: "Claude Opus 4.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 5.00,
                cache_read_per_m: 0.50,
                output_per_m: 25.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-opus-4".to_string(),
                display_name: "Claude Opus 4".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 15.00,
                cache_read_per_m: 1.50,
                output_per_m: 75.0,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-3-5-haiku".to_string(),
                display_name: "Claude 3.5 Haiku".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 0.80,
                cache_read_per_m: 0.08,
                output_per_m: 4.00,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "claude-haiku".to_string(),
                display_name: "Claude Haiku".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 0.80,
                cache_read_per_m: 0.08,
                output_per_m: 4.00,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "gpt-4o".to_string(),
                display_name: "GPT-4o / o3".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 2.50,
                cache_read_per_m: 0.25,
                output_per_m: 10.0,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "gpt-4.1".to_string(),
                display_name: "GPT-4.1".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 2.00,
                cache_read_per_m: 0.50,
                output_per_m: 8.00,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gpt-5".to_string(),
                display_name: "GPT-5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 1.25,
                cache_read_per_m: 0.125,
                output_per_m: 10.0,
                max_input_tokens: Some(400_000),
            },
            ModelPriceEntry {
                model_key: "o3".to_string(),
                display_name: "OpenAI o3".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 2.00,
                cache_read_per_m: 0.50,
                output_per_m: 8.00,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "o4-mini".to_string(),
                display_name: "OpenAI o4-mini".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 1.10,
                cache_read_per_m: 0.275,
                output_per_m: 4.40,
                max_input_tokens: Some(200_000),
            },
            ModelPriceEntry {
                model_key: "deepseek-v4.1-flash".to_string(),
                display_name: "DeepSeek-V4.1-Flash".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.14,
                cache_read_per_m: 0.014,
                output_per_m: 0.28,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "deepseek-v4".to_string(),
                display_name: "DeepSeek V4".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.27,
                cache_read_per_m: 0.07,
                output_per_m: 1.10,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "deepseek-v3".to_string(),
                display_name: "DeepSeek V3".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.27,
                cache_read_per_m: 0.07,
                output_per_m: 1.10,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "deepseek-r1".to_string(),
                display_name: "DeepSeek R1".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.55,
                cache_read_per_m: 0.14,
                output_per_m: 2.19,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "qwen3".to_string(),
                display_name: "Qwen 3".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.40,
                cache_read_per_m: 0.08,
                output_per_m: 1.20,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "glm-4".to_string(),
                display_name: "GLM-4".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.50,
                cache_read_per_m: 0.10,
                output_per_m: 1.50,
                max_input_tokens: Some(128_000),
            },
            ModelPriceEntry {
                model_key: "minimax-m4".to_string(),
                display_name: "MiniMax-M4".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.80,
                cache_read_per_m: 0.05,
                output_per_m: 3.10,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "minimax-m4-highspeed".to_string(),
                display_name: "MiniMax-M4-Highspeed".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.60,
                cache_read_per_m: 0.10,
                output_per_m: 6.20,
                max_input_tokens: Some(1_000_000),
            },
        ],
    }
}

#[allow(dead_code)]
pub fn classify_vendor(model_key: &str, display_name: &str) -> &'static str {
    let combined = format!("{} {}", model_key, display_name).to_ascii_lowercase();
    if combined.contains("claude")
        || combined.contains("sonnet")
        || combined.contains("opus")
        || combined.contains("haiku")
    {
        "Anthropic"
    } else if combined.contains("gpt")
        || combined.contains("o1")
        || combined.contains("o3")
        || combined.contains("o4")
        || combined.contains("openai")
    {
        "OpenAI"
    } else if combined.contains("gemini")
        || combined.contains("neon")
        || combined.contains("carbon")
        || combined.contains("helium")
        || combined.contains("hydrogen")
    {
        "Google"
    } else if combined.contains("deepseek") {
        "DeepSeek"
    } else if combined.contains("glm") || combined.contains("zhipu") {
        "GLM"
    } else if combined.contains("minimax") {
        "MiniMax"
    } else if combined.contains("kimi") || combined.contains("moonshot") {
        "Kimi"
    } else if combined.contains("hunyuan") || combined.contains("hy4") || combined.contains("hy-") {
        "混元"
    } else if combined.contains("qwen") || combined.contains("tongyi") {
        "Qwen"
    } else if combined.contains("grok") || combined.contains("xai") {
        "xAI"
    } else if combined.contains("llama") || combined.contains("meta-") {
        "Meta"
    } else if combined.contains("mistral") || combined.contains("mixtral") {
        "Mistral"
    } else {
        "其他"
    }
}

pub fn default_model_rates(model: &str) -> (f64, f64, f64) {
    let lower = model.to_ascii_lowercase();
    if lower.contains("haiku") {
        (0.80, 0.08, 4.0)
    } else if lower.contains("opus") {
        if ["opus-3", "opus-4-0", "opus-4-1", "opus-4.1"]
            .iter()
            .any(|old| lower.contains(old))
        {
            (15.0, 1.5, 75.0)
        } else {
            (5.0, 0.5, 25.0)
        }
    } else if lower.contains("claude") || lower.contains("sonnet") {
        (3.0, 0.3, 15.0)
    } else if lower.contains("gpt-5") {
        (1.25, 0.125, 10.0)
    } else if lower.contains("gpt")
        || lower.contains("o1")
        || lower.contains("o3")
        || lower.contains("o4")
    {
        (2.5, 0.25, 10.0)
    } else if lower.contains("deepseek") && lower.contains("flash") {
        (0.14, 0.014, 0.28)
    } else if lower.contains("deepseek") && lower.contains("r1") {
        (0.55, 0.14, 2.19)
    } else if lower.contains("deepseek") {
        (0.27, 0.07, 1.10)
    } else if lower.contains("qwen") {
        (0.40, 0.08, 1.20)
    } else if lower.contains("glm") {
        (0.50, 0.10, 1.50)
    } else if lower.contains("carbon") {
        (3.00, 0.30, 15.0)
    } else if lower.contains("neon") {
        (2.00, 0.20, 12.00)
    } else if lower.contains("helium") {
        (1.50, 0.075, 7.50)
    } else if lower.contains("hydrogen") {
        (1.50, 0.075, 7.50)
    } else if lower.contains("flash") || lower.contains("lite") {
        (0.15, 0.015, 0.6)
    } else {
        (1.25, 0.125, 10.0)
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct PricingCacheSig {
    cache_meta: Option<(u64, SystemTime)>,
    history: Vec<(String, u64, SystemTime)>,
}

#[derive(Debug, Clone)]
struct CachedPricing {
    sig: PricingCacheSig,
    pricing: PricingCache,
}

#[derive(Debug, Default)]
struct PricingCacheSlot {
    gen: u64,
    cached: Option<CachedPricing>,
}

static PRICING_MEM_CACHE: OnceLock<Mutex<HashMap<PathBuf, PricingCacheSlot>>> = OnceLock::new();

fn pricing_cache_key(data_dir: &Path) -> PathBuf {
    fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf())
}

fn read_file_meta(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

fn compute_pricing_sig(data_dir: &Path) -> PricingCacheSig {
    let cache_meta = read_file_meta(&data_dir.join("pricing_cache.json"));
    let mut history = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir.join("price_history")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("json") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some((len, modified)) = read_file_meta(&path) {
                history.push((name.to_string(), len, modified));
            }
        }
    }
    history.sort_by(|a, b| a.0.cmp(&b.0));
    PricingCacheSig {
        cache_meta,
        history,
    }
}

fn invalidate_pricing_cache(data_dir: &Path) {
    let key = pricing_cache_key(data_dir);
    let cache = PRICING_MEM_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    let slot = map.entry(key).or_default();
    slot.gen = slot.gen.wrapping_add(1);
    slot.cached = None;
}

fn load_pricing_uncached(data_dir: &Path) -> PricingCache {
    let path = data_dir.join("pricing_cache.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return builtin_fallback_pricing();
    };
    let mut parsed =
        serde_json::from_str::<PricingCache>(&text).unwrap_or_else(|_| builtin_fallback_pricing());
    if parsed.is_fallback || parsed.prices.is_empty() {
        builtin_fallback_pricing()
    } else {
        // 自动升级旧缓存里过低的 helium 估算价（0.30 -> 1.50 / 0.075 / 7.50）
        for p in &mut parsed.prices {
            let kl = p.model_key.to_ascii_lowercase();
            if (kl == "gemini-helium" || kl == "gemini-4-helium") && p.input_per_m < 0.5 {
                p.input_per_m = 1.50;
                p.cache_read_per_m = 0.075;
                p.output_per_m = 7.50;
            }
        }
        if let Ok(entries) = fs::read_dir(data_dir.join("price_history")) {
            for file in entries.flatten() {
                let path = file.path();
                let Some(ms) = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|s| s.parse::<u64>().ok())
                else {
                    continue;
                };
                let time = ms as f64 / 1000.;
                if time > parsed.updated_at + 0.001 {
                    continue;
                }
                if let Some(old) = fs::read(&path)
                    .ok()
                    .and_then(|v| serde_json::from_slice::<PricingCache>(&v).ok())
                {
                    parsed.snapshots.push((time, std::sync::Arc::new(old)));
                }
            }
            parsed.snapshots.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        parsed.ensure_fx_and_packs();
        parsed
    }
}

pub fn load_pricing(data_dir: &Path) -> PricingCache {
    let key = pricing_cache_key(data_dir);
    let cache = PRICING_MEM_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let gen_before = {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).map_or(0, |s| s.gen)
    };
    let sig = compute_pricing_sig(data_dir);
    {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = map.get(&key) {
            if let Some(ref entry) = slot.cached {
                if entry.sig == sig {
                    return entry.pricing.clone();
                }
            }
        }
    }
    let loaded = load_pricing_uncached(data_dir);
    {
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        let slot = map.entry(key).or_default();
        if slot.gen == gen_before {
            slot.cached = Some(CachedPricing {
                sig,
                pricing: loaded.clone(),
            });
        }
    }
    loaded
}

pub fn save_pricing(data_dir: &Path, pricing: &PricingCache) {
    for (ts, prev) in &pricing.snapshots {
        let dir = data_dir.join("price_history");
        let path = dir.join(format!("{:.0}.json", ts * 1000.));
        if !path.exists()
            && (fs::create_dir_all(&dir).is_err()
                || atomic_write_json(&path, prev.as_ref()).is_err())
        {
            eprintln!("无法保存旧费率，保留上一版缓存");
            return;
        }
    }
    let _ = atomic_write_json(&data_dir.join("pricing_cache.json"), pricing);
    invalidate_pricing_cache(data_dir);
}

pub(crate) fn is_dated_snapshot_suffix(key: &str) -> bool {
    let bytes = key.as_bytes();
    let len = bytes.len();
    if len >= 11 && bytes[len - 11] == b'-' && bytes[len - 6] == b'-' && bytes[len - 3] == b'-' {
        let y = &bytes[len - 10..len - 6];
        let m = &bytes[len - 5..len - 3];
        let d = &bytes[len - 2..len];
        if y.iter().all(|b| b.is_ascii_digit())
            && m.iter().all(|b| b.is_ascii_digit())
            && d.iter().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    if len >= 9 && matches!(bytes[len - 9], b'-' | b'@') {
        let tail = &bytes[len - 8..len];
        if tail.iter().all(|b| b.is_ascii_digit())
            && (tail.starts_with(b"20") || tail.starts_with(b"19"))
        {
            return true;
        }
    }
    if len >= 6 && bytes[len - 6] == b'-' && bytes[len - 3] == b'-' {
        let m = &bytes[len - 5..len - 3];
        let d = &bytes[len - 2..len];
        if m.iter().all(|b| b.is_ascii_digit()) && d.iter().all(|b| b.is_ascii_digit()) {
            if let (Ok(ms), Ok(ds)) = (std::str::from_utf8(m), std::str::from_utf8(d)) {
                if let (Ok(mv), Ok(dv)) = (ms.parse::<u8>(), ds.parse::<u8>()) {
                    if (1..=12).contains(&mv) && (1..=31).contains(&dv) {
                        return true;
                    }
                }
            }
        }
    }
    if len >= 5 && bytes[len - 5] == b'-' {
        let tail = &bytes[len - 4..len];
        if tail.iter().all(|b| b.is_ascii_digit()) {
            if let (Ok(ms), Ok(ds)) = (
                std::str::from_utf8(&tail[..2]),
                std::str::from_utf8(&tail[2..]),
            ) {
                if let (Ok(mv), Ok(dv)) = (ms.parse::<u8>(), ds.parse::<u8>()) {
                    if (1..=12).contains(&mv) && (1..=31).contains(&dv) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn wanted_pricing_prefixes() -> &'static [&'static str] {
    &[
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "gemini-3",
        "gemini-4",
        "claude-sonnet-",
        "claude-opus-",
        "claude-haiku-",
        "claude-3-",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "o3",
        "o4-mini",
        "deepseek",
        "qwen",
        "kimi",
        "moonshot",
        "glm",
        "minimax",
        "hunyuan",
        "hy4",
        "grok",
        "llama",
        "mistral",
    ]
}

/// 按 3 级优先级解析 LiteLLM 模型价格（3=裸键或原厂，2=主流云厂商如 tencent/，1=其他单层前缀）
pub(crate) fn parse_litellm_pricing_map(
    obj: &serde_json::Map<String, Value>,
) -> HashMap<String, (u8, ModelPriceEntry)> {
    const FIRST_PARTY: &[&str] = &[
        "gemini",
        "anthropic",
        "openai",
        "deepseek",
        "minimax",
        "moonshot",
        "zai",
        "zhipu",
        "qwen",
        "xai",
    ];
    const MAJOR_CLOUD: &[&str] = &[
        "tencent",
        "dashscope",
        "volcengine",
        "vertex_ai",
        "bedrock",
        "azure",
    ];
    let wanted_prefixes = wanted_pricing_prefixes();
    let mut by_key: HashMap<String, (u8, ModelPriceEntry)> = HashMap::new();

    for (k, v) in obj {
        if k.contains(':') {
            continue;
        }
        if let Some(mode) = v.get("mode").and_then(|x| x.as_str()) {
            if !mode.is_empty() && !mode.eq_ignore_ascii_case("chat") {
                continue;
            }
        }
        let (prio, clean_key) = if let Some((provider, rest)) = k.split_once('/') {
            if rest.is_empty() || rest.contains('/') {
                continue;
            }
            let pl = provider.to_ascii_lowercase();
            let p = if FIRST_PARTY.contains(&pl.as_str()) {
                3u8
            } else if MAJOR_CLOUD.contains(&pl.as_str()) {
                2u8
            } else {
                1u8
            };
            (p, rest)
        } else {
            (3u8, k.as_str())
        };
        let kl = clean_key.to_ascii_lowercase();
        if !wanted_prefixes.iter().any(|p| kl.starts_with(p)) || is_dated_snapshot_suffix(&kl) {
            continue;
        }
        let Some(in_tok) = v.get("input_cost_per_token").and_then(|x| x.as_f64()) else {
            continue;
        };
        let Some(out_tok) = v.get("output_cost_per_token").and_then(|x| x.as_f64()) else {
            continue;
        };
        if in_tok <= 0.0 || out_tok <= 0.0 {
            continue;
        }
        let cr_tok = v
            .get("cache_read_input_token_cost")
            .or_else(|| v.get("input_cost_per_token_cache_hit"))
            .and_then(|x| x.as_f64())
            .unwrap_or(in_tok * 0.1);
        let max_inp = v
            .get("max_input_tokens")
            .or_else(|| v.get("max_tokens"))
            .and_then(|x| x.as_u64());
        let entry = ModelPriceEntry {
            display_name: clean_key.to_string(),
            pool: classify_model_pool(clean_key).to_string(),
            model_key: clean_key.to_string(),
            input_per_m: in_tok * 1_000_000.0,
            cache_read_per_m: cr_tok * 1_000_000.0,
            output_per_m: out_tok * 1_000_000.0,
            max_input_tokens: max_inp,
        };
        let should_insert = match by_key.get(&kl) {
            Some((prev_prio, _)) => prio > *prev_prio,
            None => true,
        };
        if should_insert {
            by_key.insert(kl, (prio, entry));
        }
    }
    by_key
}

async fn fetch_openrouter_models(client: &Client) -> Vec<ModelPriceEntry> {
    let Ok(resp) = client
        .get(OPENROUTER_MODELS_URL)
        .timeout(Duration::from_secs(8))
        .send()
        .await
    else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(root) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(arr) = root.get("data").and_then(|d| d.as_array()) else {
        return Vec::new();
    };
    let wanted_prefixes = wanted_pricing_prefixes();
    let mut out = Vec::new();
    for item in arr {
        let Some(raw_id) = item.get("id").and_then(|x| x.as_str()) else {
            continue;
        };
        if raw_id.contains(':') {
            continue;
        }
        let clean_key = raw_id
            .split_once('/')
            .map(|(_, rest)| rest)
            .unwrap_or(raw_id);
        let kl = clean_key.to_ascii_lowercase();
        if !wanted_prefixes.iter().any(|p| kl.starts_with(p)) || is_dated_snapshot_suffix(&kl) {
            continue;
        }
        let Some(pricing) = item.get("pricing") else {
            continue;
        };
        let parse_cost = |k: &str| -> Option<f64> {
            pricing.get(k).and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
            })
        };
        let (Some(in_tok), Some(out_tok)) = (parse_cost("prompt"), parse_cost("completion")) else {
            continue;
        };
        if in_tok <= 0.0 || out_tok <= 0.0 {
            continue;
        }
        let cr_tok = parse_cost("input_cache_read").unwrap_or(in_tok * 0.1);
        let max_inp = item.get("context_length").and_then(|x| x.as_u64());
        out.push(ModelPriceEntry {
            display_name: clean_key.to_string(),
            pool: classify_model_pool(clean_key).to_string(),
            model_key: clean_key.to_string(),
            input_per_m: in_tok * 1_000_000.0,
            cache_read_per_m: cr_tok * 1_000_000.0,
            output_per_m: out_tok * 1_000_000.0,
            max_input_tokens: max_inp,
        });
    }
    out
}

pub async fn sync_pricing_with_prev(
    client: &Client,
    prev: Option<&PricingCache>,
) -> Result<PricingCache, String> {
    let lite = async {
        let root = client
            .get(LITELLM_PRICING_URL)
            .timeout(Duration::from_secs(12))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Value>()
            .await
            .ok()?;
        Some(parse_litellm_pricing_map(root.as_object()?))
    };
    let prev_resolved = |id: &str| prev.and_then(|p| p.resolved_urls.get(id)).map(String::as_str);
    let desired_qwen_region = prev
        .map(|p| p.qwen_region.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| official::DEFAULT_QWEN_REGION.to_string());
    let (lite, google_res, or_models, fx, oa, claude, glm, zai, ds, mm, kimi, qwen, ark, xai) = tokio::join!(
        lite,
        official::fetch_and_parse_with_healing(
            client,
            &official::GOOGLE_FEED,
            prev_resolved("google"),
            |md| {
                let list = parse_google_ai_studio_pricing_md(md);
                (!list.is_empty()).then_some(list)
            }
        ),
        fetch_openrouter_models(client),
        fetch_fx_rates(client),
        official::fetch_official_feed(client, 0, prev_resolved("openai")),
        official::fetch_official_feed(client, 1, prev_resolved("anthropic")),
        official::fetch_official_feed(client, 2, prev_resolved("bigmodel")),
        official::fetch_official_feed(client, 3, prev_resolved("zai")),
        official::fetch_official_feed(client, 4, prev_resolved("deepseek")),
        official::fetch_official_feed(client, 5, prev_resolved("minimax")),
        official::fetch_official_feed(client, 6, prev_resolved("kimi")),
        official::fetch_qwen_feed(client, prev_resolved("qwen")),
        official::fetch_official_feed(client, 8, prev_resolved("ark")),
        official::fetch_official_feed(client, 9, prev_resolved("xai"))
    );
    let (google_outcome, google_models_opt) = google_res;
    let google_models = google_models_opt.unwrap_or_default();
    let (qwen_outcome, qwen_regions_opt) = qwen;
    let now = (now_unix_secs() * 1000.).round() / 1000.;
    let mut tables = prev.map(|p| p.tables.clone()).unwrap_or_default();
    let mut resolved_urls = prev.map(|p| p.resolved_urls.clone()).unwrap_or_default();
    let mut qwen_region_tables = prev.map(|p| p.qwen_region_tables.clone()).unwrap_or_default();
    if let Some(fresh_regions) = qwen_regions_opt {
        if let Some(canon) = qwen_outcome.resolved_canonical_url.clone() {
            resolved_urls.insert("qwen".to_string(), canon);
        }
        qwen_region_tables = fresh_regions;
    }
    let mut by_key = lite.unwrap_or_default();
    let lite_added = !by_key.is_empty();
    let or_added = !or_models.is_empty();
    for item in or_models {
        by_key
            .entry(item.model_key.to_ascii_lowercase())
            .or_insert((0, item));
    }
    if !lite_added {
        if let Some(old) = prev {
            for p in &old.prices {
                by_key
                    .entry(p.model_key.to_ascii_lowercase())
                    .or_insert((0, p.clone()));
            }
        }
    }
    for p in builtin_fallback_pricing().prices {
        by_key
            .entry(p.model_key.to_ascii_lowercase())
            .or_insert((0, p));
    }
    let google_count = google_models.len();
    let google_added = google_count > 0;
    if google_added {
        if let Some(canon) = google_outcome.resolved_canonical_url.clone() {
            resolved_urls.insert("google".to_string(), canon);
        }
    }
    let mut official_sources = vec![OfficialPricingSourceStatus {
        provider: "google".to_string(),
        name: "Google AI Studio 官方定价".to_string(),
        url: GOOGLE_AI_STUDIO_PRICING_URL.to_string(),
        ok: google_added,
        models_count: google_count,
        fallback_note: if google_added {
            String::new()
        } else {
            "Google AI Studio 官方定价获取失败，当前使用后续聚合/内置参考价".to_string()
        },
        status_kind: google_outcome.status_kind,
        http_status: google_outcome.http_status,
        effective_url: google_outcome.effective_url,
        healed_via: google_outcome.healed_via,
        needs_attention: !google_added && google_outcome.needs_attention,
    }];
    if google_added {
        let rates = google_models
            .iter()
            .map(|p| {
                (
                    p.model_key.to_ascii_lowercase(),
                    [p.input_per_m, p.cache_read_per_m, p.output_per_m],
                )
            })
            .collect();
        tables.insert(
            "google".into(),
            official::Table {
                fetched: now,
                rates,
            },
        );
    }
    if let Some(google) = tables.get("google") {
        for (key, r) in &google.rates {
            let mut p = google_models
                .iter()
                .find(|p| p.model_key.eq_ignore_ascii_case(key))
                .cloned()
                .or_else(|| by_key.get(key).map(|p| p.1.clone()))
                .unwrap_or_default();
            p.model_key = key.clone();
            [p.input_per_m, p.cache_read_per_m, p.output_per_m] = *r;
            by_key.insert(key.clone(), (255, p));
        }
    }
    if !google_added {
        if let Some(t) = tables.get("google") {
            official_sources[0].models_count = t.rates.len();
            official_sources[0].fallback_note = "暂用上次有效官方表".into();
        }
    }
    let mut valid = google_added || lite_added || or_added || !qwen_region_tables.is_empty();
    let cny = fx
        .as_ref()
        .and_then(|v| v.0.get("CNY"))
        .or_else(|| prev.and_then(|p| p.fx_rates.get("CNY")))
        .copied()
        .filter(|v| *v > 0.)
        .unwrap_or(7.25);
    let qwen_ok = qwen_outcome.http_status == 200 && !qwen_outcome.needs_attention && !qwen_region_tables.is_empty();
    let qwen_rates_opt = if qwen_ok {
        qwen_region_tables
            .get(&desired_qwen_region)
            .or_else(|| qwen_region_tables.get(official::DEFAULT_QWEN_REGION))
            .or_else(|| qwen_region_tables.values().next())
            .map(|t| t.rates.clone())
    } else {
        None
    };
    let all_results = [
        (0usize, oa),
        (1usize, claude),
        (2usize, glm),
        (3usize, zai),
        (4usize, ds),
        (5usize, mm),
        (6usize, kimi),
        (7usize, (qwen_outcome, qwen_rates_opt)),
        (8usize, ark),
        (9usize, xai),
    ];
    for (idx, (outcome, rates_opt)) in all_results {
        let feed = &official::FEEDS[idx];
        let good = rates_opt.is_some();
        valid |= good;
        if let Some(rates) = rates_opt {
            if let Some(canon) = outcome.resolved_canonical_url.clone() {
                resolved_urls.insert(feed.id.to_string(), canon);
            }
            tables.insert(
                feed.id.into(),
                official::Table {
                    fetched: now,
                    rates,
                },
            );
        }
        let table = tables.get(feed.id);
        let disp_name = if feed.id == "qwen" {
            let lbl = qwen_region_tables
                .get(&desired_qwen_region)
                .or_else(|| qwen_region_tables.get(official::DEFAULT_QWEN_REGION))
                .map(|r| r.label.as_str())
                .unwrap_or("北京");
            format!("千问({lbl})")
        } else {
            feed.label.into()
        };
        official_sources.push(OfficialPricingSourceStatus {
            provider: feed.id.into(),
            name: disp_name,
            url: feed.primary_url.into(),
            ok: good,
            models_count: table.map_or(0, |t| t.rates.len()),
            fallback_note: if good {
                String::new()
            } else if table.is_some() {
                "暂用上次有效官方表".into()
            } else {
                "暂用其他可用来源".into()
            },
            status_kind: outcome.status_kind,
            http_status: outcome.http_status,
            effective_url: outcome.effective_url,
            healed_via: outcome.healed_via,
            needs_attention: !good && outcome.needs_attention,
        });
        if let Some(t) = table {
            let scale = if feed.currency == "CNY" { 1. / cny } else { 1. };
            for (k, r) in &t.rates {
                let key = if feed.id == "openai" {
                    let Some(m) = k.strip_suffix("|standard|short") else {
                        continue;
                    };
                    m
                } else {
                    k.as_str()
                };
                let prev_max = by_key.get(key).and_then(|p| p.1.max_input_tokens);
                let row = ModelPriceEntry {
                    model_key: key.into(),
                    display_name: key.into(),
                    pool: classify_model_pool(key).into(),
                    input_per_m: r[0] * scale,
                    cache_read_per_m: r[1] * scale,
                    output_per_m: r[2] * scale,
                    max_input_tokens: prev_max,
                };
                by_key.insert(key.into(), (255, row));
            }
        }
    }
    if !valid {
        return Err("费率来源均不可用，已保留已有价格".into());
    }
    let mut prices: Vec<ModelPriceEntry> = by_key.into_values().map(|(_, e)| e).collect();
    prices.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    prices.dedup_by(|a, b| a.model_key.eq_ignore_ascii_case(&b.model_key));
    if prices.is_empty() {
        return Err("未从 LiteLLM 匹配到有效模型单价".to_string());
    }

    let (fx_rates, fx_updated_at, fx_source) = match fx {
        Some(fresh) => fresh,
        None => {
            if let Some(p) = prev.filter(|p| p.fx_updated_at > 0.0 && !p.fx_rates.is_empty()) {
                (p.fx_rates.clone(), p.fx_updated_at, p.fx_source.clone())
            } else {
                (default_fx_rates(), 0.0, "内置参考汇率".to_string())
            }
        }
    };

    let mut src_parts: Vec<&str> = Vec::new();
    if google_added {
        src_parts.push("Google AI Studio 官方");
    }
    if lite_added {
        src_parts.push("LiteLLM");
    }
    for feed in &official::FEEDS {
        if tables.contains_key(feed.id) {
            src_parts.push(feed.label);
        }
    }
    if or_added {
        src_parts.push("OpenRouter");
    }
    let source = if google_added {
        src_parts.join(" + ")
    } else {
        format!("{} 公开单价库", src_parts.join(" + "))
    };
    let source_url = if google_added {
        GOOGLE_AI_STUDIO_PRICING_URL.to_string()
    } else {
        LITELLM_PRICING_URL.to_string()
    };

    let mut next = PricingCache {
        tables,
        resolved_urls,
        qwen_region: desired_qwen_region.clone(),
        qwen_region_tables,
        snapshots: vec![],
        source,
        source_url,
        updated_at: now,
        is_fallback: false,
        prices,
        official_sources,
        fx_rates,
        fx_updated_at,
        fx_source,
        credit_packs: default_credit_packs(),
    };
    if let Some(old) = prev {
        next.keep_previous(old);
    }
    Ok(next)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            out.push(' ');
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn parse_first_usd_price(text: &str) -> Option<f64> {
    let idx = text.find('$')?;
    let rest = &text[idx + 1..];
    let num_str: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v = num_str.parse::<f64>().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn extract_html_blocks(haystack: &str, open_tag: &str, close_tag: &str) -> Vec<String> {
    let low = haystack.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel_start) = low[pos..].find(open_tag) {
        let start = pos + rel_start;
        let Some(open_end_rel) = low[start..].find('>') else {
            break;
        };
        let body_start = start + open_end_rel + 1;
        let Some(end_rel) = low[body_start..].find(close_tag) else {
            break;
        };
        let body_end = body_start + end_rel;
        out.push(haystack[body_start..body_end].to_string());
        pos = body_end + close_tag.len();
    }
    out
}

fn extract_table_cells(tr_html: &str) -> Vec<String> {
    let low = tr_html.to_ascii_lowercase();
    let mut cells = Vec::new();
    let mut pos = 0usize;
    while pos < low.len() {
        let td_pos = low[pos..].find("<td");
        let th_pos = low[pos..].find("<th");
        let next = match (td_pos, th_pos) {
            (Some(a), Some(b)) => Some((a.min(b), a <= b)),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        };
        let Some((rel, is_td)) = next else {
            break;
        };
        let start = pos + rel;
        let Some(open_end_rel) = low[start..].find('>') else {
            break;
        };
        let inner_start = start + open_end_rel + 1;
        let close = if is_td { "</td>" } else { "</th>" };
        let Some(end_rel) = low[inner_start..].find(close) else {
            break;
        };
        cells.push(strip_html_tags(
            &tr_html[inner_start..inner_start + end_rel],
        ));
        pos = inner_start + end_rel + close.len();
    }
    cells
}

fn extract_google_model_key(section: &str) -> Option<String> {
    let marker = "](/docs/models/";
    let pos = section.find(marker)?;
    let before = &section[..pos];
    let back_end = before.rfind('`')?;
    let back_start = before[..back_end].rfind('`')?;
    let id = before[back_start + 1..back_end].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_ascii_lowercase())
    }
}

/// 解析 Google AI Studio 官方 `pricing.md.txt`，仅提取每个模型章节下 `Standard` 表的 Paid Tier 单价。
pub fn parse_google_ai_studio_pricing_md(md: &str) -> Vec<ModelPriceEntry> {
    let mut entries: HashMap<String, ModelPriceEntry> = HashMap::new();
    for (idx, chunk) in md.split("\n## ").enumerate() {
        let section = if idx == 0 {
            match chunk.strip_prefix("## ") {
                Some(s) => s,
                None => continue,
            }
        } else {
            chunk
        };
        let first_line = section.lines().next().unwrap_or("").trim();
        let display_name = first_line
            .split("{#")
            .next()
            .unwrap_or(first_line)
            .trim()
            .to_string();
        let Some(model_key) = extract_google_model_key(section) else {
            continue;
        };
        let Some(std_pos) = section.find("Standard") else {
            continue;
        };
        let after_std = &section[std_pos + "Standard".len()..];
        let low_after = after_std.to_ascii_lowercase();
        let Some(tbl_rel) = low_after.find("<table") else {
            continue;
        };
        let before_tbl = &low_after[..tbl_rel];
        if before_tbl.contains("batch")
            || before_tbl.contains("flex")
            || before_tbl.contains("priority")
            || before_tbl.contains("contributor")
        {
            continue;
        }
        let tbl_slice = &after_std[tbl_rel..];
        let tbl_low = tbl_slice.to_ascii_lowercase();
        let Some(tbl_end_rel) = tbl_low.find("</table>") else {
            continue;
        };
        let table_html = &tbl_slice[..tbl_end_rel + "</table>".len()];
        let tbody_html = extract_html_blocks(table_html, "<tbody", "</tbody>")
            .into_iter()
            .next()
            .unwrap_or_else(|| table_html.to_string());

        let mut input_per_m: Option<f64> = None;
        let mut output_per_m: Option<f64> = None;
        let mut cache_per_m: Option<f64> = None;

        for tr in extract_html_blocks(&tbody_html, "<tr", "</tr>") {
            let cells = extract_table_cells(&tr);
            if cells.len() < 2 {
                continue;
            }
            let label = cells[0].to_ascii_lowercase();
            let paid_col = cells.last().map(|s| s.as_str()).unwrap_or("");
            if label.contains("input price") && input_per_m.is_none() {
                input_per_m = parse_first_usd_price(paid_col);
            } else if label.contains("output price") && output_per_m.is_none() {
                output_per_m = parse_first_usd_price(paid_col);
            } else if label.contains("context caching price") && cache_per_m.is_none() {
                cache_per_m = parse_first_usd_price(paid_col);
            }
        }

        let (Some(in_p), Some(out_p)) = (input_per_m, output_per_m) else {
            continue;
        };
        if !(in_p > 0.0 && out_p >= in_p) {
            continue;
        }
        let cr_p = cache_per_m.unwrap_or(in_p * 0.05);
        let max_input_tokens = Some(
            if model_key.contains("neon")
                || model_key.contains("hydrogen")
                || model_key.contains("helium")
                || model_key.contains("carbon")
            {
                512_000
            } else {
                1_000_000
            },
        );
        let base_entry = ModelPriceEntry {
            model_key: model_key.clone(),
            display_name: if display_name.is_empty() {
                model_key.clone()
            } else {
                display_name
            },
            pool: classify_model_pool(&model_key).to_string(),
            input_per_m: in_p,
            cache_read_per_m: cr_p,
            output_per_m: out_p,
            max_input_tokens,
        };
        entries.insert(model_key.clone(), base_entry.clone());

        let alias = match model_key.as_str() {
            "gemini-helium" => Some("gemini-4-helium"),
            "gemini-4-helium" => Some("gemini-helium"),
            "gemini-neon" => Some("gemini-4-neon"),
            "gemini-4-neon" => Some("gemini-neon"),
            "gemini-hydrogen" => Some("gemini-4-hydrogen"),
            "gemini-4-hydrogen" => Some("gemini-hydrogen"),
            "gemini-carbon" => Some("gemini-4-carbon"),
            "gemini-4-carbon" => Some("gemini-carbon"),
            _ => None,
        };
        if let Some(ak) = alias {
            entries
                .entry(ak.to_string())
                .or_insert_with(|| ModelPriceEntry {
                    model_key: ak.to_string(),
                    ..base_entry
                });
        }
    }
    let mut out: Vec<ModelPriceEntry> = entries.into_values().collect();
    out.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    out
}

pub async fn fetch_fx_rates(client: &Client) -> Option<(HashMap<String, f64>, f64, String)> {
    let resp = client
        .get(FX_RATES_URL)
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let root: Value = resp.json().await.ok()?;
    let rates_obj = root.get("rates")?.as_object()?;
    let cny = rates_obj.get("CNY").and_then(|v| v.as_f64())?;
    let jpy = rates_obj.get("JPY").and_then(|v| v.as_f64())?;
    if !cny.is_finite() || cny <= 0.0 || !jpy.is_finite() || jpy <= 0.0 {
        return None;
    }
    let mut rates = default_fx_rates();
    rates.insert("CNY".to_string(), cny);
    rates.insert("JPY".to_string(), jpy);
    Some((
        rates,
        now_unix_secs(),
        "open.er-api.com 实时汇率".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pricing_lookup_and_snapshot_filter() {
        assert_eq!(classify_model_pool("claude-sonnet-4-5"), "ag_cg");
        assert_eq!(classify_model_pool("gemini-4-hydrogen"), "ag_gem");
        assert!(is_dated_snapshot_suffix("claude-3-5-sonnet-20240229"));
        assert!(!is_dated_snapshot_suffix("gemini-2.5-pro"));

        let fallback = builtin_fallback_pricing();
        assert!(fallback.is_fallback);
        assert_eq!(
            model_rates_with_pricing(&fallback, "gemini-4-hydrogen"),
            (1.50, 0.075, 7.50)
        );
        assert_eq!(
            model_rates_with_pricing(&fallback, "gemini-4-neon"),
            (2.00, 0.20, 12.00)
        );
        assert_eq!(
            model_rates_with_pricing(&fallback, "claude-opus-5-5"),
            (5.00, 0.50, 25.00)
        );
        assert_eq!(default_model_rates("gemini-helium"), (1.50, 0.075, 7.50));
        assert_eq!(default_model_rates("gemini-neon"), (2.00, 0.20, 12.00));
        assert_eq!(default_model_rates("claude-opus-4-1"), (15.0, 1.5, 75.0));
        assert_eq!(default_model_rates("claude-opus-4-6"), (5.0, 0.5, 25.0));
        assert!(wanted_pricing_prefixes().contains(&"claude-opus-"));
        assert!(wanted_pricing_prefixes().contains(&"claude-sonnet-"));
        assert!(wanted_pricing_prefixes().contains(&"claude-haiku-"));
        assert_eq!(lookup_model_rates(&fallback, "unknown-custom-model"), None);
        assert_eq!(
            lookup_model_rates(&fallback, "claude-sonnet-4-6"),
            Some((3.00, 0.30, 15.0))
        );
        assert_eq!(infer_context_limit("gemini-4-neon", &fallback), 512_000);
        assert_eq!(infer_context_limit("gemini-4-hydrogen", &fallback), 512_000);
        assert_eq!(infer_context_limit("gemini-4-helium", &fallback), 512_000);
        assert_eq!(infer_context_limit("gemini-4-carbon", &fallback), 512_000);
        assert_eq!(
            infer_context_limit("gemini-2.5-flash", &fallback),
            1_000_000
        );
        let usd = estimate_event_usd_with_pricing(&fallback, "claude-sonnet-4", 1_000_000, 0, 0);
        assert!((usd - 3.0).abs() < 1e-9);

        assert_eq!(classify_vendor("gemini-4-neon-high", ""), "Google");
        assert_eq!(classify_vendor("claude-sonnet-4-5", ""), "Anthropic");
        assert_eq!(classify_vendor("gpt-5", ""), "OpenAI");
        assert_eq!(classify_vendor("deepseek-v4", ""), "DeepSeek");
        assert_eq!(classify_vendor("glm-4", ""), "GLM");
        assert_eq!(classify_vendor("minimax-m3", ""), "MiniMax");
        assert_eq!(classify_vendor("kimi-k3", ""), "Kimi");
        assert_eq!(classify_vendor("hy4-flash-free", ""), "混元");
        assert_eq!(classify_vendor("qwen3", ""), "Qwen");
        assert_eq!(classify_vendor("grok-3", ""), "xAI");
        assert_eq!(classify_vendor("llama-3.3-70b", ""), "Meta");
        assert_eq!(classify_vendor("mistral-large", ""), "Mistral");
        assert_eq!(classify_vendor("unknown-custom-x", ""), "其他");

        let sample_litellm: Value = serde_json::json!({
            "tencent/minimax-m4": {
                "input_cost_per_token": 8e-7,
                "output_cost_per_token": 3.1e-6,
                "input_cost_per_token_cache_hit": 5e-8,
                "mode": "chat",
                "max_input_tokens": 1000000
            },
            "minimax/minimax-m4": {
                "input_cost_per_token": 8e-7,
                "output_cost_per_token": 3.1e-6,
                "cache_read_input_token_cost": 5e-8,
                "mode": "chat"
            },
            "other/minimax-m4": {
                "input_cost_per_token": 9e-6,
                "output_cost_per_token": 9e-5,
                "mode": "chat"
            }
        });
        let parsed = parse_litellm_pricing_map(sample_litellm.as_object().unwrap());
        let (prio, entry) = parsed.get("minimax-m4").expect("minimax-m4 parsed");
        assert_eq!(*prio, 3);
        assert!((entry.input_per_m - 0.80).abs() < 1e-6);
        assert!((entry.cache_read_per_m - 0.05).abs() < 1e-6);
        assert!((entry.output_per_m - 3.10).abs() < 1e-6);

        let tencent_only: Value = serde_json::json!({
            "tencent/minimax-m4-highspeed": {
                "input_cost_per_token": 1.6e-6,
                "output_cost_per_token": 6.2e-6,
                "input_cost_per_token_cache_hit": 1e-7,
                "mode": "chat"
            }
        });
        let parsed_tc = parse_litellm_pricing_map(tencent_only.as_object().unwrap());
        let (prio_tc, entry_tc) = parsed_tc
            .get("minimax-m4-highspeed")
            .expect("tencent fallback parsed");
        assert_eq!(*prio_tc, 2);
        assert!((entry_tc.cache_read_per_m - 0.10).abs() < 1e-6);
        assert!(lookup_model_rates(&fallback, "deepseek-v4.1-flash").is_some());
        assert!(lookup_model_rates(&fallback, "qwen3").is_some());
        assert!(lookup_model_rates(&fallback, "gemini-4-carbon").is_some());
        assert!(lookup_model_rates(&fallback, "gemini-4-helium").is_some());
    }

    #[test]
    fn prior_sheets_survive_and_identical_prices_do_not_split() {
        let dir = std::env::temp_dir().join(format!("lq-rates-{}", std::process::id()));
        let old = builtin_fallback_pricing();
        let key = old.prices[0].model_key.clone();
        let mut new = old.clone();
        new.updated_at = 200.;
        new.is_fallback = false;
        new.prices[0].input_per_m += 1.;
        new.keep_previous(&old);
        let mut same = new.clone();
        same.updated_at = 300.;
        same.fx_rates.insert("CNY".to_string(), 9.);
        same.keep_previous(&new);
        save_pricing(&dir, &same);
        let sheet = load_pricing(&dir);
        assert_eq!(sheet.snapshots.len(), 1);
        assert_eq!(sheet.model_since(&key, 350.), 200.);
        assert_eq!(sheet.model_since(&key, 199.), 0.);
        assert_eq!(
            sheet.at(199.).prices[0].input_per_m,
            old.prices[0].input_per_m
        );
        assert_eq!(
            sheet.at(200.).prices[0].input_per_m,
            new.prices[0].input_per_m
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn test_pricing_load_save_roundtrip() {
        let dir = std::env::temp_dir().join(format!("pricing_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        assert!(load_pricing(&dir).is_fallback);

        let mut custom = builtin_fallback_pricing();
        custom.is_fallback = false;
        custom.updated_at = 1_700_000_000.0;
        save_pricing(&dir, &custom);

        let loaded = load_pricing(&dir);
        assert!(!loaded.is_fallback);
        assert_eq!(loaded.prices.len(), custom.prices.len());
        assert!((loaded.fx_rates.get("CNY").copied().unwrap_or(0.0) - 7.25).abs() < 1e-6);
        assert!(loaded
            .credit_packs
            .iter()
            .any(|p| p.is_default_ruler && (p.unit_price_cny - 0.05).abs() < 1e-6));

        let mut merged = loaded.clone();
        merged.merge_external_models(&[
            (
                "hy4-flash-free".to_string(),
                "Hunyuan 4 Flash".to_string(),
                true,
            ),
            ("minimax-m3".to_string(), "MiniMax M3".to_string(), false),
        ]);
        let hy4 = merged
            .prices
            .iter()
            .find(|p| p.model_key == "hy4-flash-free")
            .unwrap();
        assert_eq!(hy4.pool, "free");
        assert_eq!(hy4.input_per_m, 0.0);
        assert!(merged.prices.iter().any(|p| p.model_key == "minimax-m3"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_parse_google_ai_studio_pricing_md_standard_only() {
        let md = r#"
## Gemini Helium {#gemini-helium}

*[`gemini-helium`](/docs/models/gemini-helium)*

### Standard
<table>
  <tbody>
    <tr><td>Input price</td><td>Free</td><td>$1.50 per 1M tokens</td></tr>
    <tr><td>Output price</td><td>Free</td><td>$7.50 per 1M tokens</td></tr>
    <tr><td>Context caching price</td><td>Not available</td><td>$0.075 per 1M tokens</td></tr>
  </tbody>
</table>

### Batch
<table>
  <tbody>
    <tr><td>Input price</td><td>Not available</td><td>$0.75 per 1M tokens</td></tr>
    <tr><td>Output price</td><td>Not available</td><td>$3.75 per 1M tokens</td></tr>
    <tr><td>Context caching price</td><td>Not available</td><td>$0.0375 per 1M tokens</td></tr>
  </tbody>
</table>
"#;
        let parsed = parse_google_ai_studio_pricing_md(md);
        let h = parsed
            .iter()
            .find(|e| e.model_key == "gemini-helium")
            .expect("gemini-helium parsed");
        assert!((h.input_per_m - 1.50).abs() < 1e-6);
        assert!((h.output_per_m - 7.50).abs() < 1e-6);
        assert!((h.cache_read_per_m - 0.075).abs() < 1e-6);
        assert_eq!(h.max_input_tokens, Some(512_000));

        let h4 = parsed
            .iter()
            .find(|e| e.model_key == "gemini-4-helium")
            .expect("gemini-4-helium alias synced");
        assert!((h4.input_per_m - 1.50).abs() < 1e-6);
    }

    #[test]
    fn test_qwen_region_switching_converts_without_refetch() {
        let mut cache = builtin_fallback_pricing();
        cache.fx_rates.insert("CNY".to_string(), 7.0);
        cache.official_sources.push(OfficialPricingSourceStatus {
            provider: "qwen".to_string(),
            name: "千问(北京)".to_string(),
            url: "https://platform.qianwenai.com/docs/developer-guides/getting-started/model-prices".to_string(),
            ok: true,
            models_count: 1,
            ..Default::default()
        });
        cache.qwen_region_tables.insert(
            "beijing".to_string(),
            official::QwenRegionTable {
                label: "北京".to_string(),
                currency: "CNY".to_string(),
                rates: HashMap::from([("qwen/qwen4-max".to_string(), [10.0, 1.0, 30.0])]),
            },
        );
        cache.qwen_region_tables.insert(
            "singapore".to_string(),
            official::QwenRegionTable {
                label: "新加坡".to_string(),
                currency: "CNY".to_string(),
                rates: HashMap::from([("qwen/qwen4-max".to_string(), [14.0, 1.4, 42.0])]),
            },
        );
        cache.apply_qwen_region("beijing");
        let bj = cache.prices.iter().find(|p| p.model_key == "qwen/qwen4-max").unwrap();
        assert!((bj.input_per_m - 10.0 / 7.0).abs() < 1e-6);

        cache.apply_qwen_region("singapore");
        assert_eq!(cache.qwen_region, "singapore");
        let sg = cache.prices.iter().find(|p| p.model_key == "qwen/qwen4-max").unwrap();
        assert!((sg.input_per_m - 2.0).abs() < 1e-6);
        let qsrc = cache.official_sources.iter().find(|s| s.provider == "qwen").unwrap();
        assert_eq!(qsrc.name, "千问(新加坡)");
    }

    #[test]
    fn test_pricing_mem_cache_hit_invalidate_and_external_change() {
        let dir = std::env::temp_dir().join(format!(
            "lq_pricing_mem_cache_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 4) 缺失文件回退，随后创建文件能自动恢复
        assert!(load_pricing(&dir).is_fallback);
        let old = builtin_fallback_pricing();
        let key = old.prices[0].model_key.clone();
        let mut v1 = old.clone();
        v1.is_fallback = false;
        v1.updated_at = 200.0;
        v1.prices[0].input_per_m += 1.0;
        v1.keep_previous(&old);
        save_pricing(&dir, &v1);

        // 1) 连续 load_pricing 命中缓存且结果一致（快照 Arc 指针相同）
        let c1 = load_pricing(&dir);
        let c2 = load_pricing(&dir);
        assert!(!c1.is_fallback);
        assert_eq!(c1.snapshots.len(), 1);
        assert_eq!(c2.snapshots.len(), 1);
        assert!(std::sync::Arc::ptr_eq(&c1.snapshots[0].1, &c2.snapshots[0].1));
        assert_eq!(c1.prices[0].input_per_m, c2.prices[0].input_per_m);

        // 2) save_pricing 后立刻 load_pricing 能读到最新费率与新快照（不依赖 mtime 粒度）
        let mut v2 = v1.clone();
        v2.updated_at = 300.0;
        v2.prices[0].input_per_m += 2.0;
        v2.keep_previous(&v1);
        save_pricing(&dir, &v2);
        let c3 = load_pricing(&dir);
        assert_eq!(c3.snapshots.len(), 2);
        assert!((c3.prices[0].input_per_m - v2.prices[0].input_per_m).abs() < 1e-9);
        assert_eq!(c3.model_since(&key, 350.0), 300.0);

        // 3a) 外部直接修改 pricing_cache.json 后自动失效重读
        let mut ext = c3.clone();
        ext.source = "external-direct-edit-marker".to_string();
        ext.prices[0].input_per_m = 42.125;
        let json = serde_json::to_string_pretty(&ext).unwrap();
        fs::write(dir.join("pricing_cache.json"), json).unwrap();
        let c4 = load_pricing(&dir);
        assert_eq!(c4.source, "external-direct-edit-marker");
        assert!((c4.prices[0].input_per_m - 42.125).abs() < 1e-9);

        // 3b) 外部新增 price_history/*.json 后自动失效重读
        let mut snap = old.clone();
        snap.source = "external-history-snap".to_string();
        let snap_path = dir.join("price_history").join("150000.json");
        fs::write(&snap_path, serde_json::to_vec(&snap).unwrap()).unwrap();
        let c5 = load_pricing(&dir);
        assert_eq!(c5.snapshots.len(), 3);
        assert_eq!(c5.snapshots[0].0, 150.0);
        assert_eq!(c5.snapshots[0].1.source, "external-history-snap");

        invalidate_pricing_cache(&dir);
        let _ = fs::remove_dir_all(&dir);
    }
}
