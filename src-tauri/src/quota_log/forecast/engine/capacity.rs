//! Causal replay. An observation contributes to its own day and later days
//! only. Pricing uses the applicable locally recorded version for each endpoint.
use super::*;
use chrono::{Local, TimeZone};

fn review(id: &str) -> bool {
    crate::providers::codex::local::is_review(id.split(" · ").next().unwrap_or(id))
}

// Construct the observed mix without dropping review tokens or assuming a
// public price. Use the same recency weights as the personal mix.
fn reviewed_mix(rows: &[Row], end: f64) -> Mix {
    let mut m = Mix::default();
    let mut parts = Map::<String, Part>::new();
    for row in rows {
        let weight = ((row.ts - end) / (5. * DAY)).exp();
        for p in &row.mix.parts {
            let part = parts.entry(p.id.clone()).or_insert_with(|| Part {
                id: p.id.clone(),
                ..Default::default()
            });
            for (v, t) in part.qty.iter_mut().zip(p.qty) {
                *v += t * weight;
            }
            part.w += p.w * weight;
        }
    }
    m.parts = parts.into_values().collect();
    m.mass = m.parts.iter().map(Part::total).sum();
    m
}

fn snapshot(m: &Measured, method: Method<'_>, end: f64, baseline: &mut Option<String>) -> Value {
    let cut = end - 14. * DAY;
    let rows =
        &m.rows[m.rows.partition_point(|r| r.ts < cut)..m.rows.partition_point(|r| r.ts <= end)];
    let fee_since = method.price_boundary(rows, end);
    let latest = method;
    let method = Method {
        pricing: method.pricing.map(|p| p.at(end)),
        ..method
    };
    let gaps = m.gaps.partition_point(|t| *t <= end) - m.gaps.partition_point(|t| *t < cut);
    let n = rows.len();
    let mut counts = Map::<&str, usize>::new();
    let mut pure_counts = Map::<&str, usize>::new();
    for row in rows {
        if let [p] = row.mix.parts.as_slice() {
            *pure_counts.entry(&p.id).or_default() += 1;
        }
        for p in &row.mix.parts {
            *counts.entry(&p.id).or_default() += 1;
        }
    }
    let has_review = counts.keys().any(|id| review(id));
    let mut out = json!({"hasReview":has_review,"ts":end,"count":n,"counts":counts,"pureCounts":pure_counts,"models":[],"gaps":gaps});
    if gaps * 100 > 15 * (n + gaps) {
        out["reason"] = json!("存在未配对用量");
        return out;
    }
    // An unpriced request makes the whole interval unusable for USD, not
    // the rest of the window. Never apportion its quota to the known calls.
    let priced: Vec<_> = rows
        .iter()
        .filter(|r| r.mix.parts.iter().all(|p| p.usd.is_some()))
        .cloned()
        .collect();
    out["excluded"] = json!(n - priced.len());
    out["beforePrice"] = json!(priced.partition_point(|r| r.start < fee_since));
    let priced = &priced[priced.partition_point(|r| r.start < fee_since)..];
    out["priceSince"] = json!(fee_since);
    let k = priced.len();
    out["pricedCount"] = json!(k);
    let amounts: Vec<_> = priced
        .iter()
        .map(|r| PoolCapSample {
            ts: r.ts,
            delta_pct: r.delta,
            delta_usd: r.mix.parts.iter().filter_map(|p| p.usd).sum(),
            ..Default::default()
        })
        .collect();
    let check = crate::quota_log::forecast::solver::assess_fees(&amounts.iter().collect::<Vec<_>>());
    let fee_error = check["error"].as_f64();
    let fee = check["usd"].as_f64();
    out["feeCheck"] = check;
    out["feeError"] = json!(fee_error);
    out["provisional"] = json!(fee_error.is_none());
    if fee_error.is_some_and(|e| e > 0.35) {
        out["reason"] = json!("费用回测偏差大");
    } else if let Some(usd) = fee {
        out["usd"] = json!(usd)
    } else if k < 2 {
        out["reason"] = json!("采集中，至少需 2 个可定价区间")
    } else {
        out["reason"] = json!("累计变化不足")
    }
    // A separate reference is useful when an internal reviewer lacks a
    // public price. The denominator remains the WHOLE interval. Do not use
    // this number in the validated series or infer a price for the reviewer.
    if k < 3 && n > k && fee_since <= cut {
        let mut covered = rows.to_vec();
        for row in &mut covered {
            row.mix.parts.retain(|p| p.usd.is_some());
        }
        if covered.iter().all(|r| !r.mix.parts.is_empty()) {
            out["knownOnly"] = json!(method.fees(&covered));
        }
        let missing: BTreeSet<_> = rows
            .iter()
            .flat_map(|r| &r.mix.parts)
            .filter(|p| p.usd.is_none())
            .map(|p| &p.id)
            .collect();
        out["missingPrices"] = json!(missing);
    }
    if n < 5 {
        return out;
    }
    let validation = method.validate(rows);
    let mut selected = Map::<String, Rate>::new();
    // A good prediction for a fixed combination cannot validate individual
    // rates. Check that the training fit also separated the models.
    let train = method.fit(&rows[..n - n.div_ceil(5).max(2)]);
    if let Some(f) = method.fit(rows) {
        if has_review && counts.keys().any(|id| !review(id)) {
            if let Some((_, err)) = validation.filter(|(_, err)| *err <= 0.35) {
                let mix = reviewed_mix(rows, end);
                if let Some(tokens) = f.capacity(&mix) {
                    out["reviewMix"] =
                        json!({"tokens":tokens,"error":err,"pooled":f.pooled.is_some()});
                }
            }
        }
        selected = f.rates;
    }
    // A rare model can block the full fit. Retain independently verified
    // pure observations for the other models, without splitting mixed rows.
    let mut pure = Map::<&str, Vec<Row>>::new();
    for row in rows {
        if let [p] = row.mix.parts.as_slice() {
            pure.entry(&p.id).or_default().push(row.clone());
        }
    }
    let mut checks = Map::new();
    let mut observed_usd = Map::new();
    for (id, single) in pure {
        // Like AGY, value the actual workload against the measured quota drop.
        // A partial price table cannot value the full denominator.
        let boundary = latest.price_boundary(&single, end);
        let eligible = &single[single.partition_point(|r| r.start < boundary)..];
        let delta = eligible.iter().map(|r| r.delta).sum::<f64>();
        if delta >= 2. {
            if let Some(usd) = eligible
                .iter()
                .map(|r| r.mix.parts[0].usd)
                .sum::<Option<f64>>()
                .filter(|v| *v > 0.)
            {
                observed_usd.insert(id, method.fees(eligible).unwrap_or(usd * 100. / delta));
            }
        }
        if let Some((_, error)) = method.validate(&single) {
            checks.insert(id.to_string(), error);
            if let Some(rate) = method.fit(&single).and_then(|mut f| f.rates.remove(id)) {
                selected.insert(id.into(), rate);
            }
        }
    }
    let mut models = Vec::new();
    for (id, r) in selected {
        if review(&id) {
            continue;
        }
        let error = if r.mode == "联合推断" {
            if !train.as_ref().is_some_and(|f| f.rates.contains_key(&id)) {
                continue;
            }
            validation.map(|v| v.1)
        } else {
            checks.get(&id).copied()
        };
        if !error.is_some_and(|e| e <= 0.35) {
            continue;
        }
        let [i, c, o] = r.coeff;
        let rate = math::compute_composite_per_m(i, c, o);
        if rate <= 0. {
            continue;
        }
        let tokens = M * 100. / rate;
        let observed = observed_usd
            .get(id.as_str())
            .copied()
            .filter(|_| r.mode != "联合推断");
        let usd = observed.or_else(|| {
            if fee_since > cut {
                return None;
            }
            method
                .price(&id)
                .map(|[a, b, c]| math::compute_composite_per_m(a, b, c) * tokens / M)
        });
        models.push(
            json!({"id":id,"tokens":tokens,"usd":usd,"rate":rate,"n":r.n,
          "rates":(r.r2.is_some() || r.mode == "按价折算").then_some(r.coeff),"mode":r.mode,"r2":r.r2,"error":error,
          "displayR2":r.display_r2,"confidence":r.confidence,"observedUsd":observed.is_some()}),
        );
    }
    if baseline.is_none() {
        *baseline = models
            .iter()
            .max_by_key(|v| v["n"].as_u64())
            .and_then(|v| v["id"].as_str())
            .map(str::to_owned);
    }
    if let Some(base) = models
        .iter()
        .find(|v| v["id"].as_str() == baseline.as_deref())
        .and_then(|v| v["rate"].as_f64())
    {
        for v in &mut models {
            v["multiple"] = json!(v["rate"].as_f64().unwrap() / base);
        }
    }
    out["base"] = json!(baseline);
    out["models"] = Value::Array(models);
    out
}
pub(super) fn replay(
    data: &[Option<Measured>],
    combined: &[Option<Measured>],
    current: &Current,
    pricing: Option<&PricingCache>,
    now: f64,
) -> Value {
    let mut windows = Vec::new();
    for (idx, item) in data.iter().enumerate() {
        let Some(m) = item else { continue };
        let Some(w) = current.windows[idx].as_ref() else {
            continue;
        };
        let method = Method {
            web: false,
            week: idx == 1,
            codex: true,
            pricing,
        };
        let mut dates = Map::new();
        let end = current.ts.min(now);
        for ts in m
            .rows
            .iter()
            .map(|r| r.ts)
            .chain(m.gaps.iter().copied())
            .filter(|t| *t <= end)
        {
            if let Some(day) = Local.timestamp_opt(ts as i64, 0).single() {
                let slot = dates
                    .entry(day.format("%Y-%m-%d").to_string())
                    .or_insert(ts);
                *slot = slot.max(ts);
            }
        }
        let mut base = None;
        let mut combined_base = None;
        let mut evaluate = |ts: f64| {
            let mut raw = snapshot(m, method, ts, &mut base);
            let Some(alt) = combined.get(idx).and_then(Option::as_ref) else {
                return raw;
            };
            if raw["hasReview"] != true || raw["pricedCount"].is_null() {
                return raw;
            }
            let mut proxy = snapshot(alt, method, ts, &mut combined_base);
            // If any reviewer is unattributed, never assume a price for it.
            if proxy["hasReview"] == true
                || proxy["count"] != raw["count"]
                || proxy["pricedCount"].is_null()
            {
                return raw;
            }
            let models_empty = raw["models"].as_array().is_none_or(Vec::is_empty);
            if models_empty && proxy["models"].as_array().is_some_and(|v| !v.is_empty()) {
                raw["models"] = proxy["models"].take();
                raw["base"] = proxy["base"].take();
                raw["combinedModels"] = json!(true);
            }
            // Only substitute when directly priced intervals cannot supply a
            // verified result. A failed backtest must not be bypassed.
            if raw["pricedCount"].as_u64().unwrap_or(0) < 5
                && proxy["usd"].is_number()
                && proxy["pricedCount"].as_u64() > raw["pricedCount"].as_u64()
            {
                raw["directCount"] = raw["pricedCount"].take();
                for k in [
                    "usd",
                    "priceSince",
                    "beforePrice",
                    "feeCheck",
                    "provisional",
                    "feeError",
                    "pricedCount",
                    "excluded",
                    "reason",
                    "missingPrices",
                ] {
                    raw[k] = proxy[k].take();
                }
                raw["knownOnly"] = Value::Null;
                raw["combinedFee"] = json!(true);
            }
            raw
        };
        let mut history = Vec::new();
        for (day, ts) in dates {
            let mut value = evaluate(ts);
            value["date"] = json!(day);
            if value["provisional"] == true {
                value["usd"] = Value::Null;
                value["knownOnly"] = Value::Null;
            }
            history.push(value);
        }
        let latest = evaluate(end);
        windows.push(json!({"index":idx,"label":w.label,"latest":latest,"history":history}));
    }
    Value::Array(windows)
}
