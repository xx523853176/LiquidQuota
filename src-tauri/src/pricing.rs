//! 公开模型费率表：内置兜底单价、LiteLLM 远程同步、本地缓存与 USD 估值。

use crate::config::atomic_write_json;
use crate::providers::google_web::now_unix_secs;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

pub const LITELLM_PRICING_URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
pub const PRICING_REFRESH_SECS: f64 = 86_400.0;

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
pub struct PricingCache {
    pub source: String,
    pub source_url: String,
    pub updated_at: f64,
    pub is_fallback: bool,
    pub prices: Vec<ModelPriceEntry>,
}

pub fn classify_model_pool(model: &str) -> &'static str {
    let lower = model.to_ascii_lowercase();
    if [
        "claude", "gpt", "o1", "o3", "o4", "sonnet", "opus", "haiku",
    ]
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
    } else if lower.contains("flash") || lower.contains("hydrogen") {
        1_000_000
    } else {
        512_000
    }
}

pub fn builtin_fallback_pricing() -> PricingCache {
    PricingCache {
        source: "内置公开参考单价 (LiteLLM 标准)".to_string(),
        source_url: LITELLM_PRICING_URL.to_string(),
        updated_at: 0.0,
        is_fallback: true,
        prices: vec![
            ModelPriceEntry {
                model_key: "gemini-4-neon".to_string(),
                display_name: "Gemini 4 Neon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.25,
                cache_read_per_m: 0.125,
                output_per_m: 10.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-neon".to_string(),
                display_name: "Gemini Neon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.25,
                cache_read_per_m: 0.125,
                output_per_m: 10.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-carbon".to_string(),
                display_name: "Gemini 4 Carbon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-carbon".to_string(),
                display_name: "Gemini Carbon".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 3.00,
                cache_read_per_m: 0.30,
                output_per_m: 15.0,
                max_input_tokens: Some(512_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-helium".to_string(),
                display_name: "Gemini 4 Helium".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.30,
                cache_read_per_m: 0.03,
                output_per_m: 1.20,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gemini-helium".to_string(),
                display_name: "Gemini Helium".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 0.30,
                cache_read_per_m: 0.03,
                output_per_m: 1.20,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gemini-4-hydrogen".to_string(),
                display_name: "Gemini 4 Hydrogen".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.15,
                output_per_m: 6.00,
                max_input_tokens: Some(1_000_000),
            },
            ModelPriceEntry {
                model_key: "gemini-hydrogen".to_string(),
                display_name: "Gemini Hydrogen".to_string(),
                pool: "ag_gem".to_string(),
                input_per_m: 1.50,
                cache_read_per_m: 0.15,
                output_per_m: 6.00,
                max_input_tokens: Some(1_000_000),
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
                model_key: "claude-opus-4-5".to_string(),
                display_name: "Claude Opus 4.5".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 15.00,
                cache_read_per_m: 1.50,
                output_per_m: 75.0,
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
        ],
    }
}

#[allow(dead_code)]
pub fn classify_vendor(model_key: &str, display_name: &str) -> &'static str {
    let combined = format!("{} {}", model_key, display_name).to_ascii_lowercase();
    if combined.contains("gemini")
        || combined.contains("neon")
        || combined.contains("carbon")
        || combined.contains("helium")
        || combined.contains("hydrogen")
    {
        "Gemini"
    } else if combined.contains("claude")
        || combined.contains("sonnet")
        || combined.contains("opus")
        || combined.contains("haiku")
    {
        "Claude"
    } else if combined.contains("gpt")
        || combined.contains("o1")
        || combined.contains("o3")
        || combined.contains("o4")
        || combined.contains("openai")
    {
        "GPT"
    } else if combined.contains("deepseek") {
        "DeepSeek"
    } else {
        "其他"
    }
}

pub fn default_model_rates(model: &str) -> (f64, f64, f64) {
    let lower = model.to_ascii_lowercase();
    if lower.contains("haiku") {
        (0.80, 0.08, 4.0)
    } else if lower.contains("opus") {
        (15.0, 1.5, 75.0)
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
    } else if lower.contains("helium") {
        (0.30, 0.03, 1.20)
    } else if lower.contains("hydrogen") {
        (1.50, 0.15, 6.00)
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

pub fn load_pricing(data_dir: &Path) -> PricingCache {
    let path = data_dir.join("pricing_cache.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return builtin_fallback_pricing();
    };
    let parsed =
        serde_json::from_str::<PricingCache>(&text).unwrap_or_else(|_| builtin_fallback_pricing());
    if parsed.is_fallback || parsed.prices.is_empty() {
        builtin_fallback_pricing()
    } else {
        parsed
    }
}

pub fn save_pricing(data_dir: &Path, pricing: &PricingCache) {
    let _ = atomic_write_json(&data_dir.join("pricing_cache.json"), pricing);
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

pub async fn sync_pricing_from_litellm(client: &Client) -> Result<PricingCache, String> {
    let resp = client
        .get(LITELLM_PRICING_URL)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("拉取 LiteLLM 费率失败: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("LiteLLM HTTP {}", resp.status().as_u16()));
    }
    let root: Value = resp
        .json()
        .await
        .map_err(|e| format!("解析 LiteLLM JSON 失败: {e}"))?;
    let Some(obj) = root.as_object() else {
        return Err("LiteLLM 费率格式异常".to_string());
    };

    let wanted_prefixes = [
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "gemini-3",
        "gemini-4",
        "claude-sonnet-4",
        "claude-opus-4",
        "claude-3-7-sonnet",
        "claude-3-5-sonnet",
        "claude-3-5-haiku",
        "gpt-4o",
        "gpt-4.1",
        "o3",
        "o4-mini",
        "deepseek",
        "qwen",
        "kimi",
        "moonshot",
        "glm",
        "minimax",
        "grok",
        "llama",
        "mistral",
    ];

    let mut by_key: HashMap<String, (bool, ModelPriceEntry)> = HashMap::new();
    for (k, v) in obj {
        let (is_gemini_official, clean_key) = if let Some(stripped) = k.strip_prefix("gemini/") {
            if stripped.contains('/') || stripped.contains(':') {
                continue;
            }
            (true, stripped)
        } else {
            if k.contains('/') || k.contains(':') {
                continue;
            }
            (false, k.as_str())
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
            Some((prev_gem_pref, _)) => is_gemini_official && !*prev_gem_pref,
            None => true,
        };
        if should_insert {
            by_key.insert(kl, (is_gemini_official, entry));
        }
    }

    for fallback in builtin_fallback_pricing().prices {
        let fl = fallback.model_key.to_ascii_lowercase();
        by_key.entry(fl).or_insert((false, fallback));
    }

    let mut gem_prices: Vec<ModelPriceEntry> = Vec::new();
    let mut cg_prices: Vec<ModelPriceEntry> = Vec::new();
    for (_, (_, e)) in by_key {
        if e.pool == "ag_cg" {
            cg_prices.push(e);
        } else {
            gem_prices.push(e);
        }
    }
    gem_prices.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    gem_prices.dedup_by(|a, b| a.model_key.eq_ignore_ascii_case(&b.model_key));
    gem_prices.truncate(24);

    cg_prices.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    cg_prices.dedup_by(|a, b| a.model_key.eq_ignore_ascii_case(&b.model_key));
    cg_prices.truncate(24);

    let mut prices = Vec::with_capacity(cg_prices.len() + gem_prices.len());
    prices.extend(cg_prices);
    prices.extend(gem_prices);
    if prices.is_empty() {
        return Err("未从 LiteLLM 匹配到有效模型单价".to_string());
    }

    Ok(PricingCache {
        source: "LiteLLM 公开单价库".to_string(),
        source_url: LITELLM_PRICING_URL.to_string(),
        updated_at: now_unix_secs(),
        is_fallback: false,
        prices,
    })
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
            (1.50, 0.15, 6.00)
        );
        assert_eq!(
            lookup_model_rates(&fallback, "unknown-custom-model"),
            None
        );
        assert_eq!(
            lookup_model_rates(&fallback, "claude-sonnet-4-6"),
            Some((3.00, 0.30, 15.0))
        );
        assert_eq!(infer_context_limit("gemini-4-hydrogen", &fallback), 1_000_000);
        let usd = estimate_event_usd_with_pricing(&fallback, "claude-sonnet-4", 1_000_000, 0, 0);
        assert!((usd - 3.0).abs() < 1e-9);

        assert_eq!(classify_vendor("gemini-4-neon-high", ""), "Gemini");
        assert_eq!(classify_vendor("claude-sonnet-4-5", ""), "Claude");
        assert_eq!(classify_vendor("gpt-5", ""), "GPT");
        assert_eq!(classify_vendor("deepseek-v4", ""), "DeepSeek");
        assert_eq!(classify_vendor("glm-4", ""), "其他");
        assert!(lookup_model_rates(&fallback, "deepseek-v4.1-flash").is_some());
        assert!(lookup_model_rates(&fallback, "qwen3").is_some());
        assert!(lookup_model_rates(&fallback, "gemini-4-carbon").is_some());
        assert!(lookup_model_rates(&fallback, "gemini-4-helium").is_some());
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

        let _ = fs::remove_dir_all(&dir);
    }
}
