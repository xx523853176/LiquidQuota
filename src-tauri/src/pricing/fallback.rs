use super::{
    default_credit_packs, default_fx_rates, official, ModelPriceEntry, OfficialPricingSourceStatus,
    PricingCache, GOOGLE_AI_STUDIO_PRICING_URL, LITELLM_PRICING_URL,
};
use std::collections::HashMap;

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
