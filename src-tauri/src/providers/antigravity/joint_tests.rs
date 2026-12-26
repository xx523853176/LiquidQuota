use super::*;
use crate::analytics::STANDARD_WEIGHTED_PER_REAL;

fn sample(i: usize, fraction: f64, price: f64) -> Sample {
    Sample {
        ts: 1000.0 + i as f64,
        pct: (1.0 + fraction) * price,
        weighted: BTreeMap::from([
            ("gemini-pro".into(), 100_000.0 * fraction),
            ("gemini-flash".into(), 100_000.0 * (1.0 - fraction)),
        ]),
    }
}

#[test]
fn reject_unidentifiable_stale_and_unpredictable_mixes() {
    let mut rows: Vec<_> = (0..10).map(|i| sample(i, 0.95, 1.0)).collect();
    assert!(fit(&rows, 1100.0, false).is_empty());
    for (i, s) in rows.iter_mut().enumerate() {
        *s = sample(i, if i % 2 == 0 { 0.2 } else { 0.8 }, 1.0);
    }
    assert!(fit(&rows[..7], 1100.0, false).is_empty());
    assert!(fit(&rows, 1100.0 + FOURTEEN_DAYS_SECS, false).is_empty());
    assert_eq!(fit(&rows, 1100.0, false).len(), 2);
    rows[8].pct *= 3.0;
    rows[9].pct *= 3.0;
    assert!(fit(&rows, 1100.0, false).is_empty());
}

#[test]
fn mixed_observations_are_isolated_by_pool_window_and_plan() {
    let now = now_unix_secs();
    let dir = std::env::temp_dir().join(format!("lq-joint-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut tel = LocalTelemetry::with_brain_dir(&dir, None);
    for (pool, a, b, k) in [
        ("ag_gem", "gemini-pro", "gemini-flash", 1.0),
        ("ag_cg", "claude-sonnet", "claude-haiku", 1.5),
    ] {
        let wk = format!("{pool}_wk");
        let mut pct = 0.0;
        let t0 = now - 1500.0;
        for key in [pool, wk.as_str()] {
            assert!(!tel.record_quota_observation_with_plan(&dir, key, pct, None, t0, "PRO"));
        }
        for i in 1..=10 {
            let ts = t0 + i as f64 * 60.0;
            // 首笔用 80k，避开冷启动整数跳变保护，保留 95:5 的混用比例。
            let total = if i == 1 { 80_000 } else { 100_000 };
            let tokens = if i == 1 {
                76_000
            } else if i % 2 == 0 {
                20_000
            } else {
                80_000
            };
            for (model, input_tokens) in [(a, tokens), (b, total - tokens)] {
                tel.events.push(TokenEvent {
                    ts: ts - 5.0,
                    model: model.into(),
                    pool: pool.into(),
                    input_tokens,
                    cache_read_tokens: 0,
                    output_tokens: 0,
                    session_id: "joint".into(),
                    is_cache_drop: false,
                });
            }
            pct += (total + tokens) as f64 / 100_000.0 * k;
            assert!(tel.record_quota_observation_with_plan(&dir, pool, pct, None, ts, "PRO"));
            assert!(tel.record_quota_observation_with_plan(&dir, &wk, pct / 3.0, None, ts, "PRO"));
            assert!(tel.get_model_calib(pool, a, false).is_none());
            assert!(tel.get_model_calib(pool, b, true).is_none());
        }
        tel.calib = super::super::telemetry::load_calib(&dir);
        assert_eq!(tel.calib.baseline_ids[pool], a);
        let ins = tel.build_insights(pool, "5h", "auto");
        let row = ins.models.iter().find(|m| m.model_id == b).unwrap();
        assert_eq!(row.fit_mode, "joint");
        assert!(row.in_per_m.is_none() && row.r_squared.is_none());
        assert_eq!(row.cap_7d_source.as_deref(), Some("joint"));
        assert!((row.est_multiplier.unwrap() - 0.5).abs() < 1e-6);
        assert!((row.cap_5h_tokens.unwrap() * STANDARD_WEIGHTED_PER_REAL * k - 1e7).abs() < 0.01);
        assert!((row.cap_7d_tokens.unwrap() / row.cap_5h_tokens.unwrap() - 3.0).abs() < 1e-6);
        assert_eq!(row.sample_count, 0);
        assert_eq!(row.fit_samples, 10);
    }
    tel.record_quota_observation_with_plan(&dir, "ag_gem", 0.0, None, now, "ULTRA");
    for key in ["ag_gem", "ag_gem_wk"] {
        assert!(!tel.calib.joint_samples.contains_key(key));
        assert!(!tel.calib.baseline_ids.contains_key(key));
    }
    assert_eq!(tel.calib.joint_samples["ag_cg_wk"].len(), 10);
    assert_eq!(tel.calib.baseline_ids["ag_cg"], "claude-sonnet");
    crate::turn_log::close_test_db(&dir);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn direct_calibration_locks_first_qualified_model_and_survives_reload() {
    let dir = std::env::temp_dir().join(format!(
        "lq-baseline-{}-{}",
        std::process::id(),
        now_unix_secs()
    ));
    let mut tel = LocalTelemetry::with_brain_dir(&dir, None);
    let now = now_unix_secs();
    tel.calib = serde_json::from_str(r#"{"models":{}}"#).unwrap();
    for (id, n, tpp) in [("gemini-pro", 5, 50_000.0), ("gemini-flash", 10, 100_000.0)] {
        tel.calib.models.insert(
            id.into(),
            ModelCalibEntry {
                samples: n,
                sum_weighted: tpp * n as f64,
                sum_pct: n as f64,
                ..Default::default()
            },
        );
        tel.add_joint_sample("ag_gem", now, 1.0, BTreeMap::from([(id.to_string(), tpp)]));
    }
    tel.calib = serde_json::from_str(&serde_json::to_string(&tel.calib).unwrap()).unwrap();
    assert_eq!(
        tel.window_rates("ag_gem", false, now).base,
        Some((50_000.0, "gemini-pro".into()))
    );
    assert!(tel
        .select_baseline(&dir, "ag_gem", "gemini-flash", 1)
        .is_err());
    assert!(tel
        .select_baseline(&dir, "ag_cg", "gemini-flash", 0)
        .is_err());
    tel.select_baseline(&dir, "ag_gem", "gemini-flash", 0)
        .unwrap();
    tel.calib = super::super::telemetry::load_calib(&dir);
    assert_eq!(tel.calib.baseline_ids["ag_gem"], "gemini-flash");
    assert_eq!(tel.calib.baseline_history["ag_gem"].len(), 1);
    assert_eq!(tel.calib.models["gemini-pro"].samples, 5);
    crate::turn_log::close_test_db(&dir);
    std::fs::remove_dir_all(dir).unwrap();
}
