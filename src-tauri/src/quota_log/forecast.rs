//! Only expose raw readings from the current contiguous account/plan/channel
//! epoch. Never send an account identifier or a conversation to the forecast UI.
use super::*;
use crate::providers::workbuddy::billing::WbBilling;
use crate::AppState;
use std::sync::Arc;

const BOUNDARIES: &str = "CREATE TABLE IF NOT EXISTS quota_boundaries (
    pool TEXT PRIMARY KEY, since_ts REAL NOT NULL) WITHOUT ROWID;";

pub(crate) fn boundary(dir: &Path, pool: &str, ts: f64) {
    if let Some(db) = open_turns_db(dir) {
        if let Ok(db) = db.lock() {
            if db.execute_batch(BOUNDARIES).is_ok() {
                let _ = db.execute(
                    "INSERT OR REPLACE INTO quota_boundaries VALUES (?1,?2)",
                    params![pool, ts],
                );
            }
        }
    }
}

fn billing(b: &WbBilling) -> Option<Measurement> {
    if !b.logged_in
        || b.error.is_some()
        || !b.total.is_finite()
        || b.total <= 0.0
        || !(0.0..=b.total).contains(&b.remaining)
    {
        return None;
    }
    let mut packages: Vec<_> = b
        .packages
        .iter()
        .map(|p| {
            format!(
                "{}:{}:{}:{:?}:{:?}",
                p.source, p.package_code, p.total, p.reset_at, p.expire_at
            )
        })
        .collect();
    packages.sort();
    Some(Measurement {
        account: String::new(),
        plan: format!(
            "{}:{}:{}:{:?}",
            b.plan_name, b.subscription_package_code, b.total, packages
        ),
        channel: "billing".into(),
        windows: [
            window(
                None,
                Some((b.total - b.remaining) / b.total * 100.0),
                b.nearest_expire_at,
            ),
            None,
        ],
    })
}

pub(crate) fn record_billing(dir: &Path, b: &WbBilling) {
    let Some(m) = billing(b) else {
        return;
    };
    if let Some(db) = open_turns_db(dir) {
        if let Ok(mut db) = db.lock() {
            if let Err(e) = append(&mut db, &[("wb", b.updated_at, m)]) {
                eprintln!("积分余额采样失败: {e}");
            }
        }
    }
}

pub(crate) mod engine;
pub(crate) mod solver;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Samples {
    epoch: f64,
    #[serde(default)]
    verified: bool,
    points: Vec<(f64, f64, [Option<Window>; 2])>,
    // Use the full ledger rather than the 1,000 most recent UI entries.
    #[serde(default)]
    usage: Vec<(f64, String, u64, u64, u64, Option<f64>)>,
}

// Gemini Web direct and browser-assisted refresh both produce the same raw
// extract. Bridge a transport change only at an identical two-window reading.
// Never extend this exception to AGY CLI / Web, or across a login boundary.
fn identical_gem_readings(
    pool: &str,
    older: &Measurement,
    newer: &[Option<Window>; 2],
    channel: &str,
) -> bool {
    pool == "gem"
        && matches!(
            (older.channel.as_str(), channel),
            ("api", "cdp+api") | ("cdp+api", "api")
        )
        && older.windows.iter().zip(newer).all(|(a, b)| {
            matches!((a,b),(Some(a),Some(b))
            if a.minutes.is_some() && a.minutes==b.minutes && a.reset_ts.is_some() &&
               a.reset_ts==b.reset_ts && a.used_pct==b.used_pct)
        })
}

fn read(
    db: &Connection,
    pool: &str,
    current: &Measurement,
    until: f64,
) -> rusqlite::Result<Samples> {
    read_range(db, pool, current, until, false)
}
fn read_range(
    db: &Connection,
    pool: &str,
    current: &Measurement,
    until: f64,
    short: bool,
) -> rusqlite::Result<Samples> {
    let mut out = Samples {
        verified: !current.account.is_empty(),
        ..Default::default()
    };
    if !until.is_finite() || until <= 0.0 || (pool == "codex" && !out.verified) {
        return Ok(out);
    }
    db.execute_batch(CREATE)?;
    db.execute_batch(BOUNDARIES)?;
    let boundary = db
        .query_row(
            "SELECT since_ts FROM quota_boundaries WHERE pool=?1",
            [pool],
            |r| r.get::<_, f64>(0),
        )
        .optional()?
        .unwrap_or_default();
    let mut query = db.prepare(
        "SELECT first_ts,last_ts,version,measurement FROM quota_samples
        WHERE pool=?1 AND first_ts<=?2 AND last_ts>=?3 AND first_ts>=?4 ORDER BY first_ts DESC",
    )?;
    let mut rows = query.query(params![
        pool,
        until,
        boundary,
        if short { until - 8. * 86400. } else { 0. }
    ])?;
    let mut channel = current.channel.clone();
    while let Some(row) = rows.next()? {
        let first = row.get::<_, f64>(0)?.max(boundary);
        let last = row.get::<_, f64>(1)?;
        if row.get::<_, i64>(2)? != VERSION || last > until || first > last {
            break;
        }
        let Ok(m) = serde_json::from_str::<Measurement>(&row.get::<_, String>(3)?) else {
            break;
        };
        if m.account != current.account
            || m.plan != current.plan
            || (m.channel != channel
                && !out
                    .points
                    .last()
                    .is_some_and(|(_, _, w)| identical_gem_readings(pool, &m, w, &channel)))
        {
            break;
        }
        channel = m.channel;
        out.epoch = first;
        if pool == "codex" || last >= until - 42.0 * 86400.0 {
            out.points.push((first, last, m.windows));
        }
    }
    out.points.reverse();
    if !short && pool != "codex" && !out.points.is_empty() {
        let (source, ledger_pool) = match pool {
            "gem" => ("gemini", "gem"),
            "wb" => ("workbuddy", "workbuddy"),
            _ => ("antigravity", pool),
        };
        let mut q = db.prepare(
            "SELECT ts,COALESCE(NULLIF(routed_model,''),model_id),
            input_tokens,cache_read_tokens,output_tokens,credits FROM turns
            WHERE ts>=?1 AND source=?2 AND pool=?3 ORDER BY ts",
        )?;
        let cutoff = out.epoch.max(until - 42.0 * 86400.0);
        out.usage = q
            .query_map(params![cutoff, source, ledger_pool], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(out)
}

// A changed expiry alone does not discard earlier usage within an active cycle.
fn cycle_start(samples: &Samples, i: usize) -> Option<f64> {
    let mut origin = None;
    let mut last: Option<f64> = None;
    for (ts, _, wins) in &samples.points {
        let Some(w) = &wins[i] else {
            last = None;
            origin = None;
            continue;
        };
        let Some(end) = w.reset_ts else {
            last = None;
            origin = None;
            continue;
        };
        if last.is_none_or(|old| {
            *ts >= old || ((old - end).abs() > events::RESET_SLOP && w.used_pct <= 0.1)
        }) {
            origin = w.minutes.map(|n| (end - n as f64 * 60.).min(*ts));
        }
        last = Some(end);
    }
    origin
}

pub(crate) fn agy_start(dir: &Path, pool: &str, i: usize, end: f64) -> Option<f64> {
    if !crate::turn_log::turns_db_path(dir).is_file() {
        return None;
    }
    let db = open_turns_db(dir)?;
    let conn = db.try_lock().ok()?;
    let (until,raw):(f64,String)=conn.query_row("SELECT last_ts,measurement FROM quota_samples WHERE pool=? ORDER BY first_ts DESC LIMIT 1",[pool],|r|Ok((r.get(0)?,r.get(1)?))).ok()?;
    let m = serde_json::from_str::<Measurement>(&raw).ok()?;
    if (m.windows[i].as_ref()?.reset_ts? - end).abs() > 1. {
        return None;
    }
    cycle_start(&read_range(&conn, pool, &m, until, true).ok()?, i)
}

pub(crate) fn attach_metrics(
    dir: &Path,
    cache: &QuotaCache,
    sources: &mut [crate::config::SourceView],
    now: f64,
) {
    if !crate::turn_log::turns_db_path(dir).is_file() {
        return;
    }
    let Some(db) = open_turns_db(dir) else { return };
    let Ok(conn) = db.try_lock() else { return };
    for (pool, until, m) in measurements(cache, |id| {
        sources.iter().any(|s| s.id == id && !s.stale && s.has_data)
    }) {
        if until < now - 7200. || (pool == "codex" && m.account.is_empty()) {
            continue;
        }
        let Ok(mut sample) = read_range(&conn, pool, &m, until, true) else {
            continue;
        };
        // Fresh values reach the UI just before the log transaction commits.
        match sample.points.last_mut() {
            Some((_, ts, w)) if *w == m.windows => *ts = until,
            _ => sample.points.push((until, until, m.windows.clone())),
        }
        let Some(src) = sources.iter_mut().find(|s| s.id == pool) else {
            continue;
        };
        src.active_pace = engine::live(&sample, pool, now);
        src.cycle_starts = std::array::from_fn(|i| cycle_start(&sample, i));
    }
}

// Log events carry no account id. Only refine gaps bracketed by two
// verified snapshots, with identical plan, period and reset, in memory.
// Do not modify the subscription reading, epoch or original database.
fn refine_codex(
    samples: &mut Samples,
    plan: &str,
    logs: &[crate::providers::codex::local::LimitReading],
) -> usize {
    if !samples.verified || samples.points.len() < 2 || logs.is_empty() || plan.is_empty() {
        return 0;
    }
    let mut out = Vec::with_capacity(samples.points.len());
    let mut refined = 0;
    let mut iter = std::mem::take(&mut samples.points).into_iter();
    out.push(iter.next().unwrap());
    for next in iter {
        let start = out.last().unwrap().1;
        let end = next.0;
        let k = logs.partition_point(|e| e.ts <= start);
        let h = logs.partition_point(|e| e.ts < end);
        if k < h {
            let mut pending: Vec<(f64, f64, [Option<Window>; 2])> = vec![];
            let mut last = out.last().unwrap().2.clone();
            let mut last_ts = start;
            let mut ok = true;
            for e in &logs[k..h] {
                if !plan.eq_ignore_ascii_case(&e.plan) {
                    ok = false;
                    break;
                }
                let mut row = last.clone();
                for i in 0..2 {
                    match (&mut row[i], &next.2[i], e.windows[i]) {
                        (None, None, None) => (),
                        (Some(lo), Some(hi), Some((pct, reset)))
                            if lo.minutes == Some([300, 10080][i])
                                && hi.minutes == lo.minutes
                                && lo.reset_ts == Some(reset)
                                && hi.reset_ts == Some(reset)
                                && lo.used_pct <= pct
                                && pct <= hi.used_pct =>
                        {
                            lo.used_pct = pct
                        }
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    break;
                }
                if row != last {
                    if last_ts == e.ts {
                        ok = false;
                        break;
                    }
                    pending.push((e.ts, e.ts, row.clone()));
                    last = row;
                } else if let Some(p) = pending.last_mut() {
                    p.1 = e.ts;
                }
                last_ts = e.ts;
            }
            if ok {
                refined += pending.len();
                if let Some(p) = pending.last_mut().filter(|p| p.2 == next.2) {
                    p.1 = next.1;
                    out.extend(pending);
                    continue;
                }
                out.extend(pending);
            }
        }
        out.push(next);
    }
    samples.points = out;
    refined
}

#[tauri::command]
pub(crate) async fn get_forecast_samples(
    state: tauri::State<'_, Arc<AppState>>,
    pool: String,
    request: engine::Request,
) -> Result<serde_json::Value, String> {
    let state = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let enabled = {
            let c = state.config.lock().map_err(|_| "配置不可用")?;
            match pool.as_str() {
                "codex" => c.show_codex,
                "gem" => c.show_gemini,
                "ag_gem" => c.show_ag_gemini,
                "ag_cg" => c.show_ag_cg,
                "wb" => c.show_workbuddy,
                _ => false,
            }
        };
        if !enabled {
            return Ok(serde_json::Value::Null);
        }
        let current = if pool == "wb" {
            let b = state.wb_billing.lock().map_err(|_| "账单不可用")?;
            billing(&b).map(|m| (b.updated_at, m))
        } else {
            let cache = state.cache.lock().map_err(|_| "额度不可用")?;
            measurements(&cache, |id| id == pool)
                .into_iter()
                .next()
                .map(|(_, ts, m)| (ts, m))
        };
        let Some((until, m)) = current else {
            return Ok(serde_json::Value::Null);
        };
        let db = open_turns_db(&state.data_dir).ok_or("采样库不可用")?;
        let mut out = {
            let conn = db.lock().map_err(|_| "采样库忙")?;
            read(&conn, &pool, &m, until).map_err(|_| "额度采样读取失败")?
        };
        let now = crate::providers::google_web::now_unix_secs();
        let raw_pace = (pool == "codex").then(|| engine::live(&out, &pool, now));
        let mut refined = 0;
        let calls = if pool == "codex" && out.verified && out.epoch > 0. {
            let mut index = state.codex_local.lock().map_err(|_| "本地会话索引不可用")?;
            let live = index.forecast_calls(out.epoch);
            let limits = index.limits.clone();
            drop(index);
            let (calls, readings) = {
                let mut conn = db.lock().map_err(|_| "采样库忙")?;
                let stored = ledger::calls(
                    &mut conn,
                    out.epoch,
                    until,
                    live.as_deref().unwrap_or_default(),
                )
                .map_err(|e| format!("用量账本读取失败 {e}"))?;
                if stored.is_empty() && live.is_err() {
                    return Err("等待本地会话日志".into());
                }
                let readings = ledger::limits(&mut conn, out.epoch, until, &limits)
                    .map_err(|e| format!("读数归档失败 {e}"))?;
                (stored, readings)
            };
            refined = refine_codex(&mut out, &m.plan, &readings);
            calls
        } else {
            Vec::new()
        };
        let prices = (pool.starts_with("ag_") || pool == "codex")
            .then(|| crate::pricing::load_pricing(&state.data_dir));
        let epoch = out.epoch;
        let mut report = engine::analyze(&pool, out, calls, &request, now, prices.as_ref());
        if pool == "codex" {
            if let Some(pace) = raw_pace {
                for w in report["windows"].as_array_mut().into_iter().flatten() {
                    if !w["eta"].is_null() {
                        if let Some(i) = w["index"].as_u64() {
                            w["eta"] = serde_json::json!(pace[i as usize]);
                        }
                    }
                }
            }
            report["logChanges"] = serde_json::json!(refined);
            if epoch > 0. && !report["capacities"].is_null() {
                let mut conn = db.lock().map_err(|_| "采样库忙")?;
                ledger::freeze_codex(&mut conn, epoch, &mut report)
                    .map_err(|e| format!("容量快照写入失败 {e}"))?;
            }
        }
        Ok(report)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn log_refinement_brackets_real_dual_readings_and_rejects_conflicts() {
        use crate::providers::codex::local::LimitReading;
        let make = || Samples {
            verified: true,
            epoch: 1.,
            points: vec![
                (
                    1.,
                    2.,
                    [
                        window(Some(300), Some(3.), Some(100.)),
                        window(Some(10080), Some(8.), Some(200.)),
                    ],
                ),
                (
                    8.,
                    9.,
                    [
                        window(Some(300), Some(5.), Some(100.)),
                        window(Some(10080), Some(9.), Some(200.)),
                    ],
                ),
            ],
            ..Default::default()
        };
        let logs = |ts, a, b| LimitReading {
            ts,
            plan: "pro".into(),
            windows: [Some((a, 100.)), Some((b, 200.))],
        };
        let mut s = make();
        assert_eq!(
            refine_codex(
                &mut s,
                "pro",
                &[
                    logs(0., 1., 1.),
                    logs(3., 4., 8.),
                    logs(4., 4., 8.),
                    logs(6., 5., 9.),
                    logs(11., 7., 10.)
                ]
            ),
            2
        );
        assert_eq!(s.points.len(), 3);
        assert_eq!(
            (s.points[1].0, s.points[1].1, s.points[2].0, s.points[2].1),
            (3., 4., 6., 9.)
        );
        let mut reset = logs(4., 4., 8.);
        reset.windows[0] = Some((4., 101.));
        for bad in [reset, logs(4., 3., 8.), logs(4., 6., 9.), logs(3., 5., 8.)] {
            let mut s = make();
            assert_eq!(refine_codex(&mut s, "pro", &[logs(3., 4., 8.), bad]), 0);
            assert_eq!(s.points.len(), 2);
        }
        assert_eq!(refine_codex(&mut make(), "plus", &[logs(3., 4., 8.)]), 0);
        let mut s = make();
        s.verified = false;
        assert_eq!(refine_codex(&mut s, "pro", &[logs(3., 4., 8.)]), 0);
    }

    #[test]
    fn moving_only_the_expiry_preserves_usage_until_a_new_cycle() {
        let mut s = Samples::default();
        for (ts, used, end) in [(1000., 40., 18010.), (2000., 15., 19000.)] {
            s.points
                .push((ts, ts, [window(Some(300), Some(used), Some(end)), None]));
        }
        assert_eq!(cycle_start(&s, 0), Some(10.));
        s.points.push((
            19001.,
            19001.,
            [window(Some(300), Some(0.), Some(37001.)), None],
        ));
        assert_eq!(cycle_start(&s, 0), Some(19001.));
    }
    #[test]
    fn forecast_stops_on_identity_switch_and_explicit_logout() {
        let mut db = Connection::open_in_memory().unwrap();
        let sample = |id: &str| Measurement {
            account: id.into(),
            plan: "p".into(),
            channel: "cli".into(),
            windows: [window(Some(300), Some(20.0), Some(5000.0)), None],
        };
        append(
            &mut db,
            &[
                ("codex", 1.0, sample("a")),
                ("codex", 2.0, sample("b")),
                ("codex", 3.0, sample("a")),
                ("codex", 5.0, sample("a")),
            ],
        )
        .unwrap();
        let a = read(&db, "codex", &sample("a"), 5.0).unwrap();
        assert_eq!(a.epoch, 3.0);
        assert_eq!(a.points.len(), 1);
        assert!(read(&db, "codex", &sample(""), 5.0)
            .unwrap()
            .points
            .is_empty());
        db.execute("INSERT INTO quota_boundaries VALUES ('codex',4.0)", [])
            .unwrap();
        assert_eq!(
            read(&db, "codex", &sample("a"), 5.0).unwrap().points[0].0,
            4.0
        );
    }
    #[test]
    fn ledger_uses_the_full_pool_without_exporting_titles_or_account_ids() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE turns(ts REAL,source TEXT,pool TEXT,model_id TEXT,
            routed_model TEXT,input_tokens INTEGER,cache_read_tokens INTEGER,output_tokens INTEGER,
            credits REAL,session_title TEXT);
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1002)
            INSERT INTO turns SELECT i,'gemini','gem','demo',NULL,4,0,7,NULL,'title-private' FROM n;
            INSERT INTO turns VALUES(10,'antigravity','ag_cg','other',NULL,1,1,1,NULL,'private');
            INSERT INTO turns VALUES(15,'workbuddy','workbuddy','router','leaf',3,7,2,0.5,'private');").unwrap();
        let m = || Measurement {
            account: "account-private".into(),
            plan: "pro".into(),
            channel: "test".into(),
            windows: [window(Some(300), Some(4.0), Some(6000.0)), None],
        };
        append(&mut db, &[("gem", 2.0, m()), ("wb", 3.0, m())]).unwrap();
        let out = read(&db, "gem", &m(), 1100.0).unwrap();
        assert_eq!(out.usage.len(), 1001);
        assert!(!serde_json::to_string(&out).unwrap().contains("private"));
        let wb = read(&db, "wb", &m(), 1100.0).unwrap();
        assert_eq!(wb.usage, vec![(15.0, "leaf".into(), 3, 7, 2, Some(0.5))]);
    }

    #[test]
    fn gem_transport_only_bridges_identical_dual_readings() {
        let mut gem = Measurement {
            account: String::new(),
            plan: "PRO".into(),
            channel: "api".into(),
            windows: [
                window(Some(300), Some(1.), Some(5000.)),
                window(Some(10080), Some(5.), Some(6000.)),
            ],
        };
        assert!(identical_gem_readings("gem", &gem, &gem.windows, "cdp+api"));
        assert!(!identical_gem_readings(
            "ag_gem",
            &gem,
            &gem.windows,
            "cdp+api"
        ));
        let old = std::mem::replace(
            &mut gem.windows,
            [
                window(Some(300), Some(1.), Some(5000.)),
                window(Some(10080), Some(6.), Some(6000.)),
            ],
        );
        assert!(!identical_gem_readings("gem", &gem, &old, "cdp+api"));
        gem.windows[1] = None;
        assert!(!identical_gem_readings(
            "gem",
            &gem,
            &gem.windows,
            "cdp+api"
        ));
    }
    #[test]
    fn billing_ignores_errors_and_separates_top_ups() {
        let mut b = WbBilling {
            logged_in: true,
            total: 100.0,
            remaining: 75.0,
            ..Default::default()
        };
        let cur = billing(&b).unwrap();
        assert_eq!(cur.windows[0].as_ref().unwrap().used_pct, 25.0);
        b.remaining = 60.0;
        assert_eq!(cur.plan, billing(&b).unwrap().plan);
        b.total = 200.0;
        assert_ne!(cur.plan, billing(&b).unwrap().plan);
        b.error = Some("offline".into());
        assert!(billing(&b).is_none());
    }
}
