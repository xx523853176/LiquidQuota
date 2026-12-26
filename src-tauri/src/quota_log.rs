//! Replayable subscription measurements. The graph is downsampled and cannot
//! serve as a calibration log. No account names, prompts or task titles here.
use crate::config::{QuotaCache, QuotaSnapshot};
use crate::providers::codex::CodexCache;
use crate::turn_log::open_turns_db;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) mod events;
pub(crate) mod forecast;
pub(crate) mod ledger;

// Bump when units, window semantics or the stored representation change.
const VERSION: i64 = 1;
const CREATE: &str = "
    CREATE TABLE IF NOT EXISTS quota_samples (
        pool TEXT NOT NULL, first_ts REAL NOT NULL, last_ts REAL NOT NULL,
        version INTEGER NOT NULL, measurement TEXT NOT NULL,
        PRIMARY KEY (pool, first_ts)
    ) WITHOUT ROWID;";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Window {
    minutes: Option<u64>,
    used_pct: f64,
    reset_ts: Option<f64>,
}

fn window(minutes: Option<u64>, used: Option<f64>, reset: Option<f64>) -> Option<Window> {
    Some(Window {
        minutes,
        used_pct: used.filter(|v| (0.0..=100.0).contains(v))?,
        reset_ts: reset.filter(|v| v.is_finite() && *v > 0.0),
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct Measurement {
    // Empty means unverified. Never use a provider name as an account identity.
    account: String,
    plan: String,
    channel: String,
    windows: [Option<Window>; 2],
}

fn codex(c: &CodexCache) -> Measurement {
    Measurement {
        account: c.account_tag.clone(),
        plan: c.plan.clone(),
        channel: "cli".into(),
        windows: [
            window(c.cur_minutes, c.cur, c.cur_reset_ts),
            window(c.wk_minutes, c.wk, c.wk_reset_ts),
        ],
    }
}

fn measurements(
    cache: &QuotaCache,
    refreshed: impl Fn(&str) -> bool,
) -> Vec<(&'static str, f64, Measurement)> {
    let mut rows = Vec::new();
    let a = &cache.agy;
    if refreshed("codex") {
        rows.push(("codex", cache.codex.updated_at, codex(&cache.codex)));
    }
    // These sources do not provide a verifiable account identifier. Keep
    // raw measurements separate from any model training. Never use a rounded
    // display value to fill a missing raw reading.
    let mut add = |pool, ts, plan: &str, channel: &str, cur, week| {
        if refreshed(pool) {
            rows.push((
                pool,
                ts,
                Measurement {
                    account: String::new(),
                    plan: plan.into(),
                    channel: channel.into(),
                    windows: [cur, week],
                },
            ));
        }
    };
    if a.ok {
        add(
            "ag_gem",
            a.updated_at,
            &a.plan,
            &a.mode,
            window(Some(300), a.gem_cur_raw_pct, a.gem_cur_reset_ts),
            window(Some(10080), a.gem_wk_raw_pct, a.gem_wk_reset_ts),
        );
        add(
            "ag_cg",
            a.updated_at,
            &a.plan,
            &a.mode,
            window(Some(300), a.cg_cur_raw_pct, a.cg_cur_reset_ts),
            window(Some(10080), a.cg_wk_raw_pct, a.cg_wk_reset_ts),
        );
    }
    add(
        "gem",
        cache.updated_at,
        cache.gemini_plan.as_deref().unwrap_or(""),
        &cache.mode,
        window(Some(300), cache.current_raw_pct, cache.current_reset_ts),
        window(Some(10080), cache.weekly_raw_pct, cache.weekly_reset_ts),
    );
    rows
}

fn fresh(cache: &QuotaCache, snap: &QuotaSnapshot) -> Vec<(&'static str, f64, Measurement)> {
    measurements(cache, |id| snap.flash_ids.iter().any(|f| f == id))
}

// Consecutive identical polls share one row. Keep both edges so an hour of
// idle polling does not become an hour of work in the next speed estimate.
fn append(db: &mut Connection, rows: &[(&str, f64, Measurement)]) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(CREATE)?;
    for (pool, ts, sample) in rows {
        if !ts.is_finite() || *ts <= 0.0 {
            continue;
        }
        let json = serde_json::to_string(sample)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let previous = tx
            .query_row(
                "SELECT first_ts, last_ts, version, measurement FROM quota_samples
             WHERE pool=?1 ORDER BY first_ts DESC LIMIT 1",
                [pool],
                |r| {
                    Ok((
                        r.get::<_, f64>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        if let Some((first, last, version, old)) = previous {
            if *ts <= last {
                continue;
            }
            if version == VERSION && old == json {
                tx.execute(
                    "UPDATE quota_samples SET last_ts=?3 WHERE pool=?1 AND first_ts=?2",
                    params![pool, first, ts],
                )?;
                continue;
            }
        }
        tx.execute(
            "INSERT INTO quota_samples (pool,first_ts,last_ts,version,measurement)
                    VALUES (?1,?2,?2,?3,?4)",
            params![pool, ts, VERSION, json],
        )?;
    }
    tx.commit()
}

pub(crate) fn record(dir: &Path, cache: &QuotaCache, snap: &QuotaSnapshot) {
    let rows = fresh(cache, snap);
    if rows.is_empty() {
        return;
    }
    // Failure to collect diagnostics must not disable the original monitor.
    if let Some(db) = open_turns_db(dir) {
        if let Ok(mut db) = db.lock() {
            if let Err(err) = append(&mut db, &rows) {
                eprintln!("额度采样写入失败: {err}");
            }
        }
    }
}

// Only compare adjacent records. Filtering by account in SQL would silently
// join the two sides of an intervening switch A -> B -> A.
fn replay(
    db: &Connection,
    pool: &str,
    current: &Measurement,
    until: f64,
) -> rusqlite::Result<[usize; 2]> {
    let mut counts = [0, 0];
    let since = until - 14.0 * 86400.0;
    let mut query = db.prepare(
        "SELECT first_ts,last_ts,version,measurement FROM quota_samples
         WHERE pool=?1 AND first_ts<=?2 ORDER BY first_ts DESC",
    )?;
    let mut rows = query.query(params![pool, until])?;
    let mut newer: Option<(f64, Measurement)> = None;
    while let Some(row) = rows.next()? {
        if row.get::<_, i64>(2)? != VERSION {
            break;
        }
        let first = row.get::<_, f64>(0)?;
        let last = row.get::<_, f64>(1)?;
        if last < since {
            break;
        }
        let Ok(sample) = serde_json::from_str::<Measurement>(&row.get::<_, String>(3)?) else {
            break;
        };
        if sample.account.is_empty()
            || sample.account != current.account
            || sample.plan != current.plan
            || sample.channel != current.channel
        {
            break;
        }
        if let Some((end, next)) = newer {
            for (i, count) in counts.iter_mut().enumerate() {
                let (Some(a), Some(b), Some(live)) =
                    (&sample.windows[i], &next.windows[i], &current.windows[i])
                else {
                    continue;
                };
                let (Some(minutes), Some(reset)) = (a.minutes, a.reset_ts) else {
                    continue;
                };
                if a.minutes == b.minutes
                    && b.minutes == live.minutes
                    && a.reset_ts == b.reset_ts
                    && last < end
                    && end < reset
                    && last >= reset - minutes as f64 * 60.0
                    && b.used_pct > a.used_pct
                {
                    *count += 1;
                }
            }
        }
        newer = Some((first, sample));
    }
    Ok(counts)
}

/// Counts only observable increases, never attributes them to local calls.
pub(crate) fn codex_changes(dir: &Path, c: &CodexCache) -> Option<[usize; 2]> {
    if c.account_tag.is_empty() || !c.has_data() {
        return None;
    }
    let db = open_turns_db(dir)?;
    let db = db.lock().ok()?;
    replay(&db, "codex", &codex(c), c.updated_at).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(short: Option<f64>, week: f64) -> Measurement {
        codex(&CodexCache {
            account_tag: "a".into(),
            plan: "plus".into(),
            cur: short,
            cur_minutes: short.map(|_| 300),
            cur_reset_ts: Some(18000.0),
            wk: Some(week),
            wk_minutes: Some(10080),
            wk_reset_ts: Some(604800.0),
            ..Default::default()
        })
    }

    #[test]
    fn only_fresh_pools_use_raw_values_and_provider_timestamps() {
        let mut cache = QuotaCache::default();
        cache.agy.ok = true;
        cache.agy.updated_at = 40.0;
        cache.agy.cg_cur_raw_pct = Some(3.125);
        cache.agy.cg_cur_pct = Some(3.1);
        cache.agy.gem_cur_raw_pct = Some(70.0);
        cache.weekly_raw_pct = Some(8.0);
        cache.updated_at = 42.0;
        cache.codex.wk = Some(72.0);
        cache.codex.wk_minutes = Some(10080);
        cache.codex.updated_at = 50.0;
        let mut snap = QuotaSnapshot::default();
        assert!(fresh(&cache, &snap).is_empty());
        snap.flash_ids = vec!["ag_cg".into(), "gem".into()];
        let rows = fresh(&cache, &snap);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].0, rows[0].1), ("ag_cg", 40.0));
        assert_eq!(rows[0].2.windows[0].as_ref().unwrap().used_pct, 3.125);
        assert!(rows[0].2.account.is_empty());
        assert_eq!((rows[1].0, rows[1].1), ("gem", 42.0));
        cache.agy.ok = false;
        snap.flash_ids = vec!["codex".into()];
        let rows = fresh(&cache, &snap);
        assert_eq!((rows[0].0, rows[0].1), ("codex", 50.0));
        assert!(rows[0].2.windows[0].is_none());
        assert_eq!(rows[0].2.windows[1].as_ref().unwrap().minutes, Some(10080));
        assert!(window(None, Some(f64::NAN), None).is_none());
        assert!(window(None, Some(100.1), None).is_none());
    }

    #[test]
    fn idempotent_polls_preserve_both_idle_edges_and_survive_reopen() {
        let path = std::env::temp_dir().join(format!("lq-replay-{}.db", std::process::id()));
        {
            let mut db = Connection::open(&path).unwrap();
            append(
                &mut db,
                &[
                    ("codex", 10.0, sample(None, 0.0)),
                    ("codex", 10.0, sample(None, 50.0)),
                    ("codex", 22.0, sample(None, 0.0)),
                    ("codex", 12.0, sample(None, 5.0)),
                    ("codex", 30.0, sample(None, 1.0)),
                    ("ag_gem", 30.0, sample(None, 90.0)),
                ],
            )
            .unwrap();
        }
        let db = Connection::open(&path).unwrap();
        let edges: (i64, f64, f64) = db.query_row(
            "SELECT COUNT(*), MIN(first_ts), MIN(last_ts) FROM quota_samples WHERE pool='codex'",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
        assert_eq!(edges, (2, 10.0, 22.0));
        assert_eq!(
            replay(&db, "codex", &sample(None, 1.0), 30.0).unwrap(),
            [0, 1]
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn reset_missing_window_and_decrease_are_independent_boundaries() {
        let mut db = Connection::open_in_memory().unwrap();
        let mut reset = sample(Some(23.0), 3.0);
        reset.windows[0].as_mut().unwrap().reset_ts = Some(18050.0);
        append(
            &mut db,
            &[
                ("codex", 10.0, sample(Some(0.0), 1.0)),
                ("codex", 20.0, sample(Some(1.0), 2.0)),
                ("codex", 60.0, reset),
                ("codex", 70.0, sample(None, 1.0)),
                ("codex", 80.0, sample(Some(50.0), 2.0)),
                ("codex", 18000.0, sample(Some(70.0), 3.0)),
            ],
        )
        .unwrap();
        let live = sample(Some(70.0), 3.0);
        assert_eq!(replay(&db, "codex", &live, 18000.0).unwrap(), [1, 4]);
        assert_eq!(
            replay(&db, "codex", &live, 18000.0 + 14.0 * 86400.0).unwrap(),
            [0, 0]
        );
    }

    #[test]
    fn switching_back_cannot_bridge_identity_plan_channel_or_version() {
        for change in ["account", "plan", "channel", "version", "unknown"] {
            let mut db = Connection::open_in_memory().unwrap();
            let mut other = sample(None, 2.0);
            match change {
                "account" => other.account = "b".into(),
                "plan" => other.plan = "pro".into(),
                "channel" => other.channel = "web".into(),
                "unknown" => other.account.clear(),
                _ => {}
            }
            append(
                &mut db,
                &[
                    ("codex", 10.0, sample(None, 1.0)),
                    ("codex", 20.0, other),
                    ("codex", 30.0, sample(None, 3.0)),
                    ("codex", 40.0, sample(None, 4.0)),
                ],
            )
            .unwrap();
            if change == "version" {
                db.execute("UPDATE quota_samples SET version=0 WHERE first_ts=20", [])
                    .unwrap();
            }
            assert_eq!(
                replay(&db, "codex", &sample(None, 4.0), 40.0).unwrap(),
                [0, 1],
                "{change}"
            );
        }
    }
}
