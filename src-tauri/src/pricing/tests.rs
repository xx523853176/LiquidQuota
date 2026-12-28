use super::cache::invalidate_pricing_cache;
use super::parse::wanted_pricing_prefixes;
use super::*;
use serde_json::Value;
use std::fs;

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
    let bj = cache
        .prices
        .iter()
        .find(|p| p.model_key == "qwen/qwen4-max")
        .unwrap();
    assert!((bj.input_per_m - 10.0 / 7.0).abs() < 1e-6);

    cache.apply_qwen_region("singapore");
    assert_eq!(cache.qwen_region, "singapore");
    let sg = cache
        .prices
        .iter()
        .find(|p| p.model_key == "qwen/qwen4-max")
        .unwrap();
    assert!((sg.input_per_m - 2.0).abs() < 1e-6);
    let qsrc = cache
        .official_sources
        .iter()
        .find(|s| s.provider == "qwen")
        .unwrap();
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
