use super::*;
const NOW: f64 = 1800000000.;
fn fixture() -> (Samples, Vec<Call>, Request) {
    let mut s = Samples {
        epoch: NOW - 3600.,
        verified: true,
        ..Default::default()
    };
    let mut calls = vec![];
    for n in 0..=12 {
        let ts = NOW - 3600. + n as f64 * 300.;
        s.points.push((
            ts,
            ts,
            [
                window(Some(300), Some(10. + n as f64), Some(NOW + 3600.)),
                window(Some(10080), Some(10. + n as f64 / 2.), Some(NOW + DAY)),
            ],
        ));
        if n > 0 {
            calls.push(Call::new(ts - 20., "test".into(), 4000, 4000, 2000, None));
        }
    }
    let req=serde_json::from_value(json!({"current":{"ts":NOW,"windows":[{"used":22,"reset":NOW+3600.,"label":"5h","minutes":300},{"used":16,"reset":NOW+DAY,"label":"7d","minutes":10080}]},"webReady":true})).unwrap();
    (s, calls, req)
}
#[test]
fn staged_currency_checks_use_observed_resolution_and_holdout() {
    let mut rows: Vec<_> = (0..12)
        .map(|i| PoolCapSample {
            delta_pct: 0.5,
            delta_usd: 0.1,
            ts: i as f64 * 2000.,
            ..Default::default()
        })
        .collect();
    let check = |s: &[PoolCapSample]| {
        crate::quota_log::forecast::solver::assess_fees(&s.iter().collect::<Vec<_>>())
    };
    assert_eq!(check(&rows[..2])["level"], "初估");
    assert_eq!(check(&rows[..3])["level"], "可参考");
    assert_eq!(check(&rows[..5])["level"], "已验证");
    assert_eq!(check(&rows)["level"], "稳定");
    rows[11].delta_usd = 2.;
    assert!(check(&rows)["usd"].is_null());
    rows[1].delta_pct = 1.;
    assert_eq!(check(&rows[..2])["tick"], 1.);
}
#[test]
fn repeated_dips_do_not_charge_the_same_point_twice() {
    let (mut s, c, _) = fixture();
    for (n, (_, _, w)) in s.points.iter_mut().enumerate() {
        w[0].as_mut().unwrap().used_pct = 10. + n as f64 + if n % 2 == 1 { 2. } else { 0. };
    }
    let m = intervals(&s, &c, 0, Some(300), "codex", NOW);
    assert_eq!(m.rows.len(), 6);
    assert_eq!(m.rebound_count, 6);
    assert_eq!(m.history.iter().map(|s| s.delta).sum::<f64>(), 13.);
    assert_eq!(m.rows[1].mix.mass, 20000.);
    assert_eq!(m.rows[1].delta, 2.);
    assert_eq!(
        s.points.last().unwrap().2[0].as_ref().unwrap().used_pct,
        22.
    );
    assert!(live(&s, "codex", NOW)[0].as_ref().unwrap()["perHour"].is_number());
    s.points[6].2[0].as_mut().unwrap().used_pct = 2.;
    assert_eq!(
        intervals(&s, &c, 0, Some(300), "codex", NOW).events.len(),
        1
    );
    assert_eq!(
        intervals(&s, &c, 1, Some(10080), "codex", NOW).rows.len(),
        12
    );
}
#[test]
fn paired_windows_and_week_only() {
    let (s, c, r) = fixture();
    let v = analyze("codex", s, c, &r, NOW, None);
    assert!((v["limiting"]["remaining"].as_f64().unwrap() - 780000.).abs() < 1e-5);
    assert_eq!(v["windows"][1]["link"]["ratio"], 2.);
    assert_eq!(v["windows"][0]["check"]["tested"], 3);
    assert_eq!(v["personal"]["tokens"], 120000.);
    assert_eq!(v["windows"][0]["confidence"], "一般");
    let (s, c, mut r) = fixture();
    r.current.windows[0] = None;
    let v = analyze("codex", s, c, &r, NOW, None);
    assert_eq!(v["windows"].as_array().unwrap().len(), 1);
    assert_eq!(v["windows"][0]["index"], 1);
    assert!(v["windows"][0]["link"].is_null());
}
#[test]
fn reject_failed_pairing_stale_and_unverified() {
    for case in 0..6 {
        let (mut s, mut c, mut r) = fixture();
        match case {
            0 => s.verified = false,
            1 => r.current.stale = true,
            2 => r.current.ts -= 7300.,
            3 => {
                c.drain(0..3);
            }
            4 => {
                c[11].speed = Some("standard".into());
            }
            _ => {
                for p in &mut s.points[8..] {
                    p.2[0] = None;
                    p.2[1] = None;
                }
            }
        }
        assert!(
            analyze("codex", s, c, &r, NOW, None)["limiting"].is_null(),
            "case {case}"
        );
    }
}
#[test]
fn web_sync_and_wb_unmatched_balance() {
    let (s, c, mut r) = fixture();
    r.web_ready = false;
    assert_eq!(
        analyze("gem", s, c, &r, NOW, None)["windows"][0]["reason"],
        "等待对话同步"
    );
    for (credits, ok) in [(2., true), (1., false)] {
        let (mut s, mut c, mut r) = fixture();
        r.current.total = Some(200.);
        r.current.windows.truncate(1);
        let w = r.current.windows[0].as_mut().unwrap();
        w.minutes = None;
        w.reset = None;
        for p in &mut s.points {
            let w = p.2[0].as_mut().unwrap();
            w.minutes = None;
            w.reset_ts = None;
        }
        for x in &mut c {
            x.credits = Some(credits);
        }
        let v = analyze("wb", s, c, &r, NOW, None);
        assert_eq!(v["limiting"].is_object(), ok);
        assert_eq!(v["windows"][0]["reconciled"]["mismatch"], !ok);
    }
}
#[test]
fn mixed_models_and_fixed_shares() {
    for fixed in [true, false] {
        let (mut s, mut c, mut r) = fixture();
        let mut used = 10.;
        for (i, t) in c.iter_mut().enumerate() {
            let a = if fixed {
                6000
            } else if i % 2 == 0 {
                2000
            } else {
                8000
            };
            used += 1. + a as f64 / 10000.;
            s.points[i + 1].2[0].as_mut().unwrap().used_pct = used;
            s.usage.push((t.ts, "b".into(), 10000 - a, 0, 0, None));
            t.input = a;
            t.cache = 0;
            t.output = 0;
        }
        r.current.windows[0].as_mut().unwrap().used = used;
        r.references.push(Some(vec![Share {
            id: "b".into(),
            share: 1.,
        }]));
        r.epoch = s.epoch;
        let v = analyze("ag_cg", s, c, &r, NOW, None);
        let w = &v["windows"][0];
        assert_eq!(w["pooled"], fixed, "{v}");
        assert_eq!(w["standard"].is_null(), fixed);
        assert!(w["personal"].is_number());
        if !fixed {
            assert_eq!(w["modelRates"][0]["mode"], "联合推断");
        }
    }
}
#[test]
fn trend_and_habit_change() {
    let mut rows = Vec::new();
    for d in (1..=24).rev() {
        let ts = NOW - d as f64 * DAY;
        let call = Call::new(ts, "a".into(), 10000, 0, 0, None);
        rows.push(Row {
            ts,
            start: ts - 1.,
            short_reset: 0.,
            delta: if d > 7 { 1. } else { 1.5 },
            mix: profile(&[call], false, None),
        });
    }
    let m = Method::default();
    let standard = standard(
        &[Share {
            id: "a".into(),
            share: 1.,
        }],
        false,
    );
    assert_eq!(m.trend(&rows, &standard, NOW).unwrap()["signal"], true);
    for r in &mut rows[17..] {
        r.mix.parts[0].qty = [8000., 2000., 0.];
    }
    assert_eq!(m.trend(&rows, &standard, NOW).unwrap()["signal"], false);
}
#[test]
#[ignore = "offline IPC bridge for synthetic regression fixtures"]
fn forecast_fixture() {
    let f: Value = serde_json::from_reader(std::io::stdin().lock()).unwrap();
    let report = analyze(
        f["pool"].as_str().unwrap(),
        serde_json::from_value(f["samples"].clone()).unwrap(),
        serde_json::from_value(f["calls"].clone()).unwrap(),
        &serde_json::from_value(f["request"].clone()).unwrap(),
        f["now"].as_f64().unwrap(),
        Some(&PricingCache::default()),
    );
    println!("REPORT={report}");
}

#[test]
#[ignore = "read-only local replay, only numerical series and anonymous model indices"]
fn local_replay() {
    let db = Connection::open_with_flags(
        "../data/turns.db",
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    for pool in ["codex", "gem"] {
        let Ok((ts,m))=db.query_row("SELECT last_ts,measurement FROM quota_samples WHERE pool=? ORDER BY first_ts DESC LIMIT 1",[pool],|r|Ok((r.get::<_,f64>(0)?,r.get::<_,String>(1)?))) else{continue};
        let m: Measurement = serde_json::from_str(&m).unwrap();
        let mut sample = read(&db, pool, &m, ts).unwrap();
        let mut names = Map::new();
        let mut anon = |s: &str| {
            let n = names.len();
            names.entry(s.to_owned()).or_insert(n).to_string()
        };
        let mut source = vec![];
        let mut calls = vec![];
        if pool == "codex" {
            let mut index = crate::providers::codex::local::Index::default();
            calls = index.forecast_calls(sample.epoch).unwrap();
            let count = super::super::refine_codex(&mut sample, &m.plan, &index.limits);
            println!("COVERAGE log_changes={count}");
            calls.retain(|c| c.ts >= sample.epoch.max(ts - 42. * DAY) && c.ts <= ts);
            let p = crate::pricing::load_pricing(std::path::Path::new("../data"));
            let priced = calls
                .iter()
                .filter(|c| {
                    valuation::usd(&p, &c.model, c.speed.as_deref(), c.input, c.cache, c.output)
                        .is_some()
                })
                .count();
            let wins:Vec<_>=m.windows.iter().map(|w|w.as_ref().map(|w|json!({"label":"period","minutes":w.minutes,"reset":w.reset_ts,"used":w.used_pct}))).collect();
            let check =
                serde_json::from_value(json!({"current":{"ts":ts,"windows":wins},"webReady":true}))
                    .unwrap();
            let mut refined = read(&db, pool, &m, ts).unwrap();
            super::super::refine_codex(&mut refined, &m.plan, &index.limits);
            let report = analyze(pool, refined, calls.clone(), &check, ts, Some(&p));
            for cap in report["capacities"].as_array().into_iter().flatten() {
                let s = &cap["latest"];
                println!("MIXED parents={} reviews={} fee={} combined={} combined_models={} model_count={} error={} models={}",
                    calls.iter().filter(|c|c.review_parent.is_some()).count(),
                    calls.iter().filter(|c|crate::providers::codex::local::is_review(&c.model)).count(),
                    s["usd"],s["combinedFee"],s["combinedModels"],s["models"].as_array().unwrap().len(),
                    s["feeError"],json!([s["models"][0]["tokens"],s["models"][0]["usd"],s["models"][0]["rate"],s["models"][0]["error"],s["models"][0]["rates"],s["models"][0]["displayR2"],s["models"][0]["mode"]]));
                println!("COVERAGE pure={} reviewed={} missing_keys={} known_usd={} mix_tokens={} mix_error={} fee_days={}",
                    s["pureCounts"].as_object().map(|p|p.values().filter_map(Value::as_u64).sum::<u64>()).unwrap_or(0),
                    s["hasReview"],s["missingPrices"].as_array().map(Vec::len).unwrap_or(0),s["knownOnly"],
                    s["reviewMix"]["tokens"],s["reviewMix"]["error"],cap["history"].as_array().unwrap().iter().filter(|v|v["usd"].is_number()).count());
                println!("LOCAL_CAP priced={}/{} slot={} intervals={} provisional={} priced_cap={} complete_intervals={} partial={} mix_valid={} reason={} validated_models={}",priced,calls.len(),cap["index"],s["count"],s["provisional"],s["usd"].is_number(),s["pricedCount"],s["knownOnly"].is_number(),s["reviewMix"]["tokens"].is_number(),s["reason"],s["models"].as_array().unwrap().len());
            }
            for c in &mut calls {
                c.review_parent = None;
                c.model = anon(&c.model);
                source.push(json!({"ts":c.ts,"model":c.model,"prompt_tokens":c.input+c.cache,"cache_hit_tokens":c.cache,"completion_tokens":c.output,"speed":c.speed}));
            }
        } else {
            for v in &mut sample.usage {
                v.1 = anon(&v.1);
                source.push(json!(v));
            }
        }
        let wins:Vec<_>=m.windows.iter().map(|w|w.as_ref().map(|w|json!({"label":"period","minutes":w.minutes,"reset":w.reset_ts,"used":w.used_pct}))).collect();
        let f = json!({"pool":pool,"source":source,"samples":{"points":sample.points,"verified":sample.verified,"epoch":sample.epoch},"current":{"ts":ts,"windows":wins},"now":ts,"webReady":true});
        let req: Request = serde_json::from_value(f.clone()).unwrap();
        let start = std::time::Instant::now();
        let v = analyze(pool, sample, calls, &req, ts, None);
        println!(
            "REPLAY={}",
            json!({"legacy":f,"report":v,"micros":start.elapsed().as_micros()})
        );
    }
}

#[test]
fn fee_capacity_only_with_matched_prices_and_pure_rolling_checks() {
    let (s, c, r) = fixture();
    let p = PricingCache {
        prices: vec![crate::pricing::ModelPriceEntry {
            model_key: "test".into(),
            input_per_m: 2.,
            cache_read_per_m: 0.2,
            output_per_m: 8.,
            ..Default::default()
        }],
        ..Default::default()
    };
    let v = analyze("ag_cg", s, c, &r, NOW, Some(&p));
    let w = &v["windows"][0];
    assert!((w["apiCapacity"].as_f64().unwrap() - 2.48).abs() < 1e-6);
    assert!((w["feeTokens"].as_f64().unwrap() - 1e6).abs() < 1e-5);
    assert!(w["modelRates"][0]["tested"].as_u64().unwrap() >= 2);
    let (s, c, r) = fixture();
    assert!(
        analyze("ag_cg", s, c, &r, NOW, Some(&PricingCache::default()))["windows"][0]
            ["apiCapacity"]
            .is_null()
    );
}

#[test]
fn daily_pace_and_recency_are_separate_from_recent_speed() {
    let steps: Vec<_> = (1..=4)
        .map(|n| Step {
            start: NOW - n as f64 * DAY - 60.,
            end: NOW - n as f64 * DAY,
            delta: 5.,
        })
        .collect();
    assert_eq!(
        timing(&steps, 50., None, NOW, false, false)["state"],
        "idle"
    );
    assert_eq!(
        timing(&steps, 50., None, NOW, false, true)["secondsLeft"],
        10. * DAY
    );
    let mix = profile(
        &[
            Call::new(NOW - 7. * DAY, "a".into(), 100, 0, 0, None),
            Call::new(NOW, "b".into(), 100, 0, 0, None),
        ],
        false,
        Some(NOW),
    );
    assert_eq!(mix.tokens, 200.);
    assert_eq!(mix.parts[0].id, "b");
    assert!(mix.parts[0].share > 0.75);
}

#[test]
fn codex_capacity_revalues_calls_and_does_not_invent_prices() {
    let (s, mut c, r) = fixture();
    for call in &mut c {
        call.model = "gpt-6.3-astra".into();
    }
    let v = analyze("codex", s, c, &r, NOW, Some(&PricingCache::default()));
    for (idx, expected) in [11.36, 22.72].iter().enumerate() {
        let cap = &v["capacities"][idx];
        assert!((cap["latest"]["usd"].as_f64().unwrap() - expected).abs() < 1e-6);
        assert_eq!(cap["history"][0]["usd"], cap["latest"]["usd"]);
        let model = &cap["latest"]["models"][0];
        assert_eq!(model["multiple"], 1.);
        assert_eq!(model["observedUsd"], true);
        assert!((model["usd"].as_f64().unwrap() - expected).abs() < 1e-6);
        assert_eq!(model["rates"].as_array().unwrap().len(), 3);
        assert!(model["displayR2"].as_f64().unwrap() >= 0.6);
    }
    let (s, c, r) = fixture();
    let v = analyze("codex", s, c, &r, NOW, Some(&PricingCache::default()));
    let cap = &v["capacities"][0]["latest"];
    assert!(cap["usd"].is_null());
    assert!(cap["models"][0]["tokens"].as_f64().unwrap() > 0.);
    assert!(cap["models"][0]["usd"].is_null());
}

#[test]
fn codex_history_excludes_provisional_days_and_future_calls() {
    let (mut samples, mut calls, request) = fixture();
    for c in &mut calls {
        c.model = "gpt-6.3-astra".into();
    }
    let mut prev = fixture().0.points;
    prev.truncate(5);
    samples.epoch -= DAY;
    for (a, b, wins) in &mut prev {
        *a -= DAY;
        *b -= DAY;
        for w in wins.iter_mut().flatten() {
            w.reset_ts = w.reset_ts.map(|t| t - DAY);
        }
    }
    prev.append(&mut samples.points);
    samples.points = prev;
    let older: Vec<_> = calls[..4]
        .iter()
        .cloned()
        .map(|mut c| {
            c.ts -= DAY;
            c
        })
        .collect();
    calls.extend(older);
    let v = analyze(
        "codex",
        samples,
        calls,
        &request,
        NOW,
        Some(&PricingCache::default()),
    );
    for cap in v["capacities"].as_array().unwrap() {
        let h = &cap["history"];
        assert_eq!(h[0]["count"], 4);
        assert!(h[0]["usd"].is_null());
        assert_eq!(h[0]["models"], json!([]));
        assert_eq!(h[1]["count"], 16);
        assert!(h[1]["usd"].is_number());
    }
}

#[test]
fn unpriced_intervals_never_count_as_free() {
    let (s, mut calls, r) = fixture();
    for c in &mut calls {
        c.model = "gpt-6.3-astra".into();
    }
    let mut extra = calls[0].clone();
    extra.model = "unpriced".into();
    calls.push(extra);
    let v = analyze("codex", s, calls, &r, NOW, Some(&PricingCache::default()));
    let a = &v["capacities"][0]["latest"];
    assert_eq!(a["pricedCount"], 11);
    assert_eq!(a["excluded"], 1);
    assert!((a["usd"].as_f64().unwrap() - 11.36).abs() < 1e-6);
}

#[test]
fn priced_component_is_never_a_full_pool_or_historical_value() {
    let (s, mut calls, r) = fixture();
    let mut extras = calls.clone();
    for c in &mut calls {
        c.model = "gpt-6.3-astra".into();
    }
    for c in &mut extras {
        c.model = "codex-auto-review".into();
    }
    calls.extend(extras);
    let v = analyze("codex", s, calls, &r, NOW, Some(&PricingCache::default()));
    let cap = &v["capacities"][0];
    assert_eq!(cap["latest"]["pricedCount"], 0);
    assert!(cap["latest"]["pureCounts"].as_object().unwrap().is_empty());
    assert_eq!(cap["latest"]["hasReview"], true);
    assert_eq!(cap["latest"]["reviewMix"]["pooled"], true);
    assert!((cap["latest"]["reviewMix"]["tokens"].as_f64().unwrap() - 2_000_000.).abs() < 1e-6);
    assert_eq!(cap["latest"]["models"], json!([]));
    assert!(cap["latest"]["base"].is_null());
    assert!((cap["latest"]["knownOnly"].as_f64().unwrap() - 11.36).abs() < 1e-6);
    assert!(cap["latest"]["usd"].is_null());
    assert!(cap["history"][0]["usd"].is_null());
    assert!(cap["history"][0]["knownOnly"].is_null());
}

#[test]
fn five_linked_intervals_scale_prices_without_fabricating_r_squared() {
    let (mut samples, mut calls, r) = fixture();
    samples.points.drain(..7);
    calls.drain(..7);
    for c in &mut calls {
        c.model = "gpt-6.3-astra".into();
    }
    let mut reviews = calls.clone();
    for c in &mut reviews {
        c.review_parent = Some((c.model.clone(), None));
        c.model = "codex-auto-review".into();
    }
    calls.extend(reviews);
    let v = analyze(
        "codex",
        samples,
        calls,
        &r,
        NOW,
        Some(&PricingCache::default()),
    );
    for (idx, expected) in [22.72, 45.44].iter().enumerate() {
        let latest = &v["capacities"][idx]["latest"];
        assert_eq!(latest["combinedModels"], true);
        let m = &latest["models"][0];
        assert_eq!(m["mode"], "按价折算");
        assert!(m["r2"].is_null() && m["displayR2"].is_null());
        assert_eq!(m["n"], 5);
        assert!((m["usd"].as_f64().unwrap() - expected).abs() < 1e-6);
        let rates = m["rates"].as_array().unwrap();
        let predicted = (rates[0].as_f64().unwrap() * 8000.
            + rates[1].as_f64().unwrap() * 8000.
            + rates[2].as_f64().unwrap() * 4000.)
            / M;
        assert!((predicted - [1., 0.5][idx]).abs() < 1e-6);
    }
}

#[test]
fn linked_approval_fallback_prices_once_and_marks_the_history() {
    let (s, mut calls, r) = fixture();
    for c in &mut calls {
        c.model = "gpt-6.3-astra".into();
    }
    let mut reviewers = calls.clone();
    for c in &mut reviewers {
        c.review_parent = Some((c.model.clone(), None));
        c.model = "codex-auto-review".into();
    }
    calls.extend(reviewers);
    let v = analyze("codex", s, calls, &r, NOW, Some(&PricingCache::default()));
    let w = &v["capacities"][0];
    for a in [
        &w["latest"],
        w["history"].as_array().unwrap().last().unwrap(),
    ] {
        assert_eq!(a["combinedFee"], true);
        assert_eq!(a["combinedModels"], true);
        assert_eq!(a["pricedCount"], 12);
        assert_eq!(a["directCount"], 0);
        assert!((a["usd"].as_f64().unwrap() - 22.72).abs() < 1e-6);
        assert_eq!(a["models"].as_array().unwrap().len(), 1);
        assert!(a["models"][0]["id"].as_str().unwrap().starts_with("gpt-"));
        let model = &a["models"][0];
        assert_eq!(model["multiple"], 1.);
        assert!((model["usd"].as_f64().unwrap() - 22.72).abs() < 1e-6);
        assert_eq!(model["rates"].as_array().unwrap().len(), 3);
        assert_eq!(model["mode"], "价格辅助");
    }
    assert_eq!(v["personal"]["tokens"], 240000.);
}

#[test]
fn review_with_distinct_shares_can_calibrate_but_never_be_the_reference() {
    let (mut s, mut c, mut r) = fixture();
    let mut used = 10.;
    for (i, t) in c.iter_mut().enumerate() {
        let a = if i % 2 == 0 { 2000 } else { 8000 };
        used += 1. + a as f64 / 10000.;
        s.points[i + 1].2[0].as_mut().unwrap().used_pct = used;
        s.usage
            .push((t.ts, "codex-auto-review".into(), 10000 - a, 0, 0, None));
        t.model = "gpt-6.3-astra".into();
        t.input = a;
        t.cache = 0;
        t.output = 0;
    }
    r.current.windows[0].as_mut().unwrap().used = used;
    let v = analyze("codex", s, c, &r, NOW, Some(&PricingCache::default()));
    let a = &v["capacities"][0]["latest"];
    assert_eq!(a["models"].as_array().unwrap().len(), 1, "{a}");
    assert_eq!(a["models"][0]["mode"], "联合推断");
    assert_eq!(a["models"][0]["multiple"], 1.);
    assert!(a["base"].as_str().unwrap().starts_with("gpt-"));
    assert!(a["usd"].is_null());
}
