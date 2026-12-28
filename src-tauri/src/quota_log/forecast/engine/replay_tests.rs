use super::*;
use crate::quota_log::forecast::solver;
use std::collections::BTreeMap;
use std::path::PathBuf;

const REPLAY_NOW: f64 = 1_800_000_000.0;

#[test]
fn replay_synthetic_dual_track() {
    // Ground-truth sensitivity in pct per 1M weighted tokens for two mixed models.
    let rate_a = 100.0;
    let rate_b = 40.0;
    let price_a_per_m = 2.0;
    let price_b_per_m = 0.8;

    let mut samples = Samples {
        epoch: REPLAY_NOW - 7200.0,
        verified: true,
        ..Default::default()
    };
    let mut calls = Vec::new();
    let mut old_joint = Vec::new();
    let mut old_caps = Vec::new();

    let mut used_5h = 10.0;
    let mut used_7d = 5.0;
    samples.points.push((
        REPLAY_NOW - 4800.0,
        REPLAY_NOW - 4800.0,
        [
            window(Some(300), Some(used_5h), Some(REPLAY_NOW + 3600.0)),
            window(Some(10080), Some(used_7d), Some(REPLAY_NOW + 5.0 * DAY)),
        ],
    ));

    // Deterministic slight noise pattern within ±2%.
    let noise_pattern = [1.01, 0.99, 1.015, 0.985, 1.005, 0.995];
    for i in 0..16 {
        let ts = REPLAY_NOW - 4500.0 + i as f64 * 300.0;
        let tok_a: u64 = if i % 2 == 0 { 40_000 } else { 10_000 };
        let tok_b: u64 = 50_000 - tok_a;
        let noise = noise_pattern[i % noise_pattern.len()];

        let w_a = math::weighted_equiv_tokens(tok_a, 0, 0);
        let w_b = math::weighted_equiv_tokens(tok_b, 0, 0);
        let delta_pct = ((w_a * rate_a + w_b * rate_b) / M) * noise;
        let delta_usd = (tok_a as f64 * price_a_per_m + tok_b as f64 * price_b_per_m) / M;

        used_5h += delta_pct;
        used_7d += delta_pct * 0.25;
        // Keep 5h window monotonic by resetting halfway through would drop samples; keep total < 100.
        samples.points.push((
            ts,
            ts,
            [
                window(Some(300), Some(used_5h), Some(REPLAY_NOW + 3600.0)),
                window(Some(10080), Some(used_7d), Some(REPLAY_NOW + 5.0 * DAY)),
            ],
        ));

        let mut ca = Call::new(ts - 15.0, "model-a".into(), tok_a, 0, 0, None);
        ca.usd = Some(tok_a as f64 * price_a_per_m / M);
        let mut cb = Call::new(ts - 10.0, "model-b".into(), tok_b, 0, 0, None);
        cb.usd = Some(tok_b as f64 * price_b_per_m / M);
        calls.push(ca);
        calls.push(cb);

        old_joint.push(solver::Sample {
            ts,
            pct: delta_pct,
            weighted: BTreeMap::from([("model-a".to_string(), w_a), ("model-b".to_string(), w_b)]),
        });
        old_caps.push(solver::PoolCapSample {
            ts,
            date_ymd: "2026-12-28".to_string(),
            delta_pct,
            delta_usd,
            delta_weighted: w_a + w_b,
            plan: "PRO".to_string(),
        });
    }

    // Old track: solver::fit_period + estimate_trimmed_pool_cap
    let old_rates = solver::fit_period(&old_joint, REPLAY_NOW, 14.0 * DAY, false);
    assert!(
        old_rates.contains_key("model-a") && old_rates.contains_key("model-b"),
        "old track failed to converge: {old_rates:?}"
    );
    let old_refs: Vec<_> = old_caps.iter().collect();
    let (old_cap_tok, old_cap_usd) = solver::estimate_trimmed_pool_cap(&old_refs, false);
    let old_tok = old_cap_tok.expect("old track token cap");
    let old_usd = old_cap_usd.expect("old track usd cap");
    assert!(old_tok.is_finite() && old_tok > 0.0);
    assert!(old_usd.is_finite() && old_usd > 0.0);

    // New track: engine::analyze
    let req: Request = serde_json::from_value(json!({
        "current": {
            "ts": REPLAY_NOW,
            "windows": [
                { "used": used_5h, "reset": REPLAY_NOW + 3600.0, "label": "5h", "minutes": 300 },
                { "used": used_7d, "reset": REPLAY_NOW + 5.0 * DAY, "label": "7d", "minutes": 10080 }
            ]
        },
        "webReady": true
    }))
    .unwrap();
    let new_report = analyze("ag_gem", samples, calls, &req, REPLAY_NOW, None);
    let w5 = &new_report["windows"][0];
    let new_model_rates = w5["modelRates"]
        .as_array()
        .unwrap_or_else(|| panic!("new track missing modelRates, w5={w5}"));
    assert!(
        !new_model_rates.is_empty(),
        "new track produced no modelRates: {w5}"
    );

    // Verify old-track inferred tpp matches ground truth (1e6 / rate) within 10%.
    let expected_tpp_a = M / rate_a;
    let expected_tpp_b = M / rate_b;
    let old_tpp_a = old_rates["model-a"].tpp;
    let old_tpp_b = old_rates["model-b"].tpp;
    assert!(
        ((old_tpp_a / expected_tpp_a) - 1.0).abs() < 0.10,
        "old model-a tpp={old_tpp_a} vs expected={expected_tpp_a}"
    );
    assert!(
        ((old_tpp_b / expected_tpp_b) - 1.0).abs() < 0.10,
        "old model-b tpp={old_tpp_b} vs expected={expected_tpp_b}"
    );

    // Verify new-track capacity estimate agrees with ground-truth USD capacity ($2.00) and old track.
    // Since delta_usd = 0.02 * delta_pct identically here, 100% capacity = $2.00.
    assert!(
        ((old_usd / 2.0) - 1.0).abs() < 0.10,
        "old cap_usd={old_usd} vs expected=2.0"
    );
    let new_personal = w5["personal"].as_f64().expect("new track personal tokens");
    assert!(new_personal.is_finite() && new_personal > 0.0);
    // Relative agreement on personal weighted/token capacity (both tracks converge near ~1.43M).
    let ratio = new_personal / old_tok;
    assert!(
        (0.80..=1.25).contains(&ratio),
        "dual-track capacity diverged: old_tok={old_tok}, new_personal={new_personal}, ratio={ratio}"
    );
}

#[test]
#[ignore = "reads local data/ directory for offline dual-track comparison"]
fn replay_local_data_dir() {
    let data_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("data");
    let calib_path = data_dir.join("telemetry_calib.json");
    let turns_path = data_dir.join("turns.db");
    if !calib_path.exists() || !turns_path.exists() {
        eprintln!(
            "skip replay_local_data_dir: missing {:?} or {:?}",
            calib_path, turns_path
        );
        return;
    }

    let calib_text = std::fs::read_to_string(&calib_path).expect("read telemetry_calib.json");
    let calib: serde_json::Value = serde_json::from_str(&calib_text).expect("parse calib json");
    let conn = rusqlite::Connection::open_with_flags(
        &turns_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open turns.db read-only");

    let pricing = crate::pricing::load_pricing(&data_dir);
    let now = crate::util::now_unix_secs();

    println!(
        "{:<8} {:<4} {:>12} {:>12} {:>12} {:>12} {:>10} {:>10}",
        "pool", "win", "old_usd", "new_usd", "old_tok", "new_tok", "new_mode", "new_err"
    );

    for pool in ["ag_gem", "ag_cg"] {
        // Load quota_samples read-only
        let mut points: Vec<(f64, f64, [Option<Window>; 2])> = Vec::new();
        let mut epoch = 0.0;
        let mut latest_ts = 0.0;
        if let Ok(mut stmt) = conn.prepare(
            "SELECT first_ts,last_ts,measurement FROM quota_samples WHERE pool=?1 ORDER BY first_ts ASC",
        ) {
            if let Ok(rows) = stmt.query_map([pool], |r| {
                Ok((
                    r.get::<_, f64>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, String>(2)?,
                ))
            }) {
                let mut cur_acct = String::new();
                let mut cur_plan = String::new();
                for row in rows.flatten() {
                    let (first, last, raw) = row;
                    let Ok(m) = serde_json::from_str::<Measurement>(&raw) else {
                        continue;
                    };
                    if m.account != cur_acct || m.plan != cur_plan {
                        points.clear();
                        epoch = first;
                        cur_acct = m.account;
                        cur_plan = m.plan;
                    }
                    latest_ts = last;
                    points.push((first, last, m.windows));
                }
            }
        }

        let mut calls = Vec::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT ts,COALESCE(NULLIF(routed_model,''),model_id),input_tokens,cache_read_tokens,output_tokens,credits
             FROM turns WHERE ts>=?1 AND source='antigravity' AND pool=?2 ORDER BY ts",
        ) {
            if let Ok(rows) = stmt.query_map(rusqlite::params![epoch, pool], |r| {
                Ok(Call::new(
                    r.get::<_, f64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, u64>(2)?,
                    r.get::<_, u64>(3)?,
                    r.get::<_, u64>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                ))
            }) {
                calls = rows.flatten().collect();
            }
        }

        let last_wins = points.last().map(|(_, _, w)| w.clone()).unwrap_or([None, None]);
        let req: Request = serde_json::from_value(json!({
            "current": {
                "ts": if latest_ts > 0.0 { latest_ts } else { now },
                "windows": [
                    last_wins[0].as_ref().map(|w| json!({"used": w.used_pct, "reset": w.reset_ts, "label": "5h", "minutes": w.minutes.unwrap_or(300)})),
                    last_wins[1].as_ref().map(|w| json!({"used": w.used_pct, "reset": w.reset_ts, "label": "7d", "minutes": w.minutes.unwrap_or(10080)}))
                ]
            },
            "webReady": true
        }))
        .unwrap();

        let new_samples = Samples {
            epoch,
            verified: !points.is_empty(),
            points,
            usage: Vec::new(),
        };
        let report = analyze(pool, new_samples, calls, &req, if latest_ts > 0.0 { latest_ts } else { now }, Some(&pricing));

        for (wi, suffix, label) in [(0usize, "", "5h"), (1usize, "_wk", "7d")] {
            let key = format!("{pool}{suffix}");
            let old_cap_samples: Vec<solver::PoolCapSample> = calib
                .get("recent_samples")
                .and_then(|v| v.get(&key))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let old_joint_samples: Vec<solver::Sample> = calib
                .get("joint_samples")
                .and_then(|v| v.get(&key))
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let refs: Vec<_> = old_cap_samples.iter().collect();
            let (old_tok, old_usd) = solver::estimate_trimmed_pool_cap(&refs, wi == 1);
            let _old_fee = solver::assess_fees(&refs);
            let _old_fit = solver::fit_period(&old_joint_samples, now, 14.0 * DAY, wi == 1);

            let new_win = report["windows"].get(wi);
            let new_cap = report["capacities"].get(wi).and_then(|c| c.get("latest"));
            let new_usd = new_cap.and_then(|c| c["usd"].as_f64());
            let new_tok = new_win.and_then(|w| w["personal"].as_f64());
            let new_mode = new_win
                .and_then(|w| w["modelRates"].as_array())
                .and_then(|a| a.first())
                .and_then(|m| m["mode"].as_str())
                .unwrap_or("-");
            let new_err = new_win
                .and_then(|w| w["check"]["error"].as_f64())
                .map(|e| format!("{:.3}", e))
                .unwrap_or_else(|| "-".into());

            if let Some(v) = old_usd {
                assert!(v.is_finite());
            }
            if let Some(v) = new_usd {
                assert!(v.is_finite());
            }
            if let Some(v) = old_tok {
                assert!(v.is_finite());
            }
            if let Some(v) = new_tok {
                assert!(v.is_finite());
            }

            let fmt = |o: Option<f64>| o.map(|v| format!("{:.2}", v)).unwrap_or_else(|| "-".into());
            println!(
                "{:<8} {:<4} {:>12} {:>12} {:>12} {:>12} {:>10} {:>10}",
                pool,
                label,
                fmt(old_usd),
                fmt(new_usd),
                fmt(old_tok),
                fmt(new_tok),
                new_mode,
                new_err
            );
        }
    }
}
