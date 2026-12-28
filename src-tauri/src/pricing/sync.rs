use super::parse::{
    is_dated_snapshot_suffix, parse_google_ai_studio_pricing_md, parse_litellm_pricing_map,
    wanted_pricing_prefixes,
};
use super::{
    builtin_fallback_pricing, classify_model_pool, default_credit_packs, default_fx_rates,
    official, ModelPriceEntry, OfficialPricingSourceStatus, PricingCache, FX_RATES_URL,
    GOOGLE_AI_STUDIO_PRICING_URL, LITELLM_PRICING_URL, OPENROUTER_MODELS_URL,
};
use crate::util::now_unix_secs;
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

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
    let qwen_ok = qwen_outcome.http_status == 200
        && !qwen_outcome.needs_attention
        && !qwen_region_tables.is_empty();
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
