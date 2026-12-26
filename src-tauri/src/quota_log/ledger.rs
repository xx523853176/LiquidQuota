//! Numerical replay inputs only. The analysis cache can rotate independently.
use super::forecast::engine::Call;
use super::*;
use crate::providers::antigravity::{DailyCapPoint, TokenEvent};
use serde_json::Value;
use std::collections::HashMap;

const SQL:&str="
CREATE TABLE IF NOT EXISTS calibration_ledger(
 pool TEXT,plan TEXT,start REAL,stop REAL,points REAL,usd REAL,usage_json TEXT,rule INTEGER,
 PRIMARY KEY(pool,plan,start,stop)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS codex_readings(
 epoch REAL,stamp REAL,reading TEXT,PRIMARY KEY(epoch,stamp,reading)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS codex_meter(
 epoch REAL,stamp REAL,ordinal INTEGER,usage_json TEXT,PRIMARY KEY(epoch,stamp,ordinal)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS capacity_days(
 pool TEXT,scope TEXT,day TEXT,payload TEXT,rule INTEGER,PRIMARY KEY(pool,scope,day)) WITHOUT ROWID;";

pub fn record_group(
    dir: &Path,
    pool: &str,
    plan: &str,
    start: f64,
    end: f64,
    pct: f64,
    usd: f64,
    total: [f64; 3],
    events: &[TokenEvent],
    base: &str,
) {
    let Some(handle) = open_turns_db(dir) else {
        return;
    };
    let Ok(db) = handle.lock() else { return };
    let mut models = std::collections::BTreeMap::<&str, [u64; 3]>::new();
    for ev in events
        .iter()
        .filter(|e| e.ts > start && e.ts <= end && e.pool == base)
    {
        let n = models.entry(&ev.model).or_default();
        n[0] += ev.input_tokens;
        n[1] += ev.cache_read_tokens;
        n[2] += ev.output_tokens;
    }
    let detail = serde_json::json!({"total":total,"models":models}).to_string();
    if let Err(err) = db.execute_batch(SQL).and_then(|_| {
        db.execute(
            "INSERT OR IGNORE INTO calibration_ledger VALUES (?,?,?,?,?,?,?,250)",
            params![pool, plan, start, end, pct, usd, detail],
        )
    }) {
        eprintln!("校准记录存档失败 {err}");
    }
}

// Keep only numerical fields. Every recovered point still has to pass
// refine_codex against a pair of verified subscription snapshots.
pub(super) fn limits(
    db: &mut Connection,
    epoch: f64,
    until: f64,
    live: &[crate::providers::codex::local::LimitReading],
) -> rusqlite::Result<Vec<crate::providers::codex::local::LimitReading>> {
    let tx = db.transaction()?;
    tx.execute_batch(SQL)?;
    let mut items = Vec::new();
    {
        let mut insert = tx.prepare("INSERT OR IGNORE INTO codex_readings VALUES(?,?,?)")?;
        for c in live.iter().filter(|c| c.ts > epoch && c.ts < until) {
            // Retain conflicting plans: even a single conflict invalidates a bracket.
            let raw = serde_json::json!([c.plan, c.windows]).to_string();
            insert.execute(params![epoch, c.ts, raw])?;
        }
        let mut q = tx.prepare(
            "SELECT stamp,reading FROM codex_readings WHERE epoch=? AND stamp<? ORDER BY stamp",
        )?;
        let mut rows = q.query(params![epoch, until])?;
        while let Some(row) = rows.next()? {
            let ts = row.get(0)?;
            let raw = row.get::<_, String>(1)?;
            if let Ok((kind, windows)) =
                serde_json::from_str::<(String, [Option<(f64, f64)>; 2])>(&raw)
            {
                items.push(crate::providers::codex::local::LimitReading {
                    ts,
                    plan: kind,
                    windows,
                });
            }
        }
    }
    tx.commit()?;
    Ok(items)
}

// Preserve distinct calls with identical timestamps (including parallel calls).
pub(super) fn calls(
    db: &mut Connection,
    epoch: f64,
    until: f64,
    live: &[Call],
) -> rusqlite::Result<Vec<Call>> {
    let tx = db.transaction()?;
    tx.execute_batch(SQL)?;
    let mut indices = HashMap::<u64, i64>::new();
    {
        let mut insert = tx.prepare("INSERT OR IGNORE INTO codex_meter VALUES(?,?,?,?)")?;
        for c in live.iter().filter(|c| c.ts >= epoch && c.ts <= until) {
            let ordinal = indices.entry(c.ts.to_bits()).or_default();
            let raw = serde_json::to_string(c)
                .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
            insert.execute(params![epoch, c.ts, *ordinal, raw])?;
            *ordinal += 1;
        }
    }
    let mut out = Vec::new();
    {
        let mut query = tx.prepare(
            "SELECT usage_json FROM codex_meter WHERE epoch=? AND stamp<=? ORDER BY stamp,ordinal",
        )?;
        for row in query.query_map(params![epoch, until], |r| r.get::<_, String>(0))? {
            if let Ok(c) = serde_json::from_str::<Call>(&row?) {
                out.push(c);
            }
        }
    }
    tx.commit()?;
    out.extend(live.iter().filter(|c| c.ts > until).cloned());
    Ok(out)
}

fn daily(
    db: &Connection,
    pool: &str,
    scope: &str,
    today: &str,
    day: &str,
    value: &mut Value,
) -> rusqlite::Result<()> {
    let prior: Option<String> = db
        .query_row(
            "SELECT payload FROM capacity_days WHERE pool=? AND scope=? AND day=?",
            params![pool, scope, day],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(old) = prior {
        if day < today {
            if let Ok(v) = serde_json::from_str(&old) {
                *value = v;
            }
            return Ok(());
        }
        if old == value.to_string() {
            return Ok(());
        }
    }
    db.execute(
        "INSERT OR REPLACE INTO capacity_days VALUES(?,?,?,?,250)",
        params![pool, scope, day, value.to_string()],
    )?;
    Ok(())
}

pub fn freeze_agy(dir: &Path, pool: &str, today: &str, points: &mut [DailyCapPoint]) {
    if points.is_empty() || dir.as_os_str().is_empty() {
        return;
    }
    let Some(handle) = open_turns_db(dir) else {
        return;
    };
    let Ok(mut conn) = handle.try_lock() else {
        return;
    };
    let Ok(tx) = conn.transaction() else { return };
    if tx.execute_batch(SQL).is_err() {
        return;
    }
    for point in points {
        let mut v = serde_json::json!(&point);
        if daily(&tx, pool, &point.plan, today, &point.date_ymd, &mut v).is_err() {
            return;
        }
        if let Ok(snapshot) = serde_json::from_value(v) {
            *point = snapshot;
        }
    }
    let _ = tx.commit();
}

pub fn restore_series(
    dir: &Path,
    key: &str,
    plan: &str,
    today: &str,
    points: &mut Vec<DailyCapPoint>,
) {
    if !crate::turn_log::turns_db_path(dir).is_file() {
        return;
    }
    freeze_agy(dir, key, today, points);
    let Some(db) = open_turns_db(dir) else { return };
    let Ok(conn) = db.try_lock() else { return };
    let Ok(mut q) =
        conn.prepare("SELECT payload FROM capacity_days WHERE pool=? AND scope=? AND day<?")
    else {
        return;
    };
    let Ok(prev) = q.query_map(params![key, plan, today], |r| r.get::<_, String>(0)) else {
        return;
    };
    let mut items = std::collections::BTreeMap::new();
    for p in points.drain(..) {
        items.insert(p.date_ymd.clone(), p);
    }
    for raw in prev.flatten() {
        if let Ok(p) = serde_json::from_str::<DailyCapPoint>(&raw) {
            items.insert(p.date_ymd.clone(), p);
        }
    }
    points.extend(items.into_values());
}

pub(super) fn freeze_codex(
    db: &mut Connection,
    epoch: f64,
    report: &mut Value,
) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(SQL)?;
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    for cap in report["capacities"].as_array_mut().into_iter().flatten() {
        let scope = format!("{}:{}", epoch, cap["index"]);
        for point in cap["history"].as_array_mut().into_iter().flatten() {
            let Some(day) = point["date"].as_str().map(str::to_owned) else {
                continue;
            };
            daily(&tx, "codex", &scope, &today, &day, point)?;
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cached_inputs_survive_disappearing_log_and_isolate_epoch() {
        let mut db = Connection::open_in_memory().unwrap();
        let limit = crate::providers::codex::local::LimitReading {
            ts: 20.,
            plan: "P".into(),
            windows: [None, Some((5., 100.))],
        };
        for _ in 0..2 {
            assert_eq!(
                limits(&mut db, 1., 30., std::slice::from_ref(&limit))
                    .unwrap()
                    .len(),
                1
            );
        }
        assert_eq!(
            limits(&mut db, 1., 30., &[]).unwrap()[0].windows[1],
            Some((5., 100.))
        );
        assert!(limits(&mut db, 2., 30., &[]).unwrap().is_empty());
        let row = Call::new(20., "m".into(), 50, 4, 3, None);
        let both = [row.clone(), row];
        for _ in 0..2 {
            assert_eq!(calls(&mut db, 1., 30., &both).unwrap().len(), 2);
        }
        assert_eq!(calls(&mut db, 1., 30., &[]).unwrap().len(), 2);
        assert!(calls(&mut db, 2., 30., &[]).unwrap().is_empty());
        let mut val = serde_json::json!(12);
        daily(&db, "pool", "pro", "2026-01-01", "2026-01-01", &mut val).unwrap();
        val = serde_json::json!(15);
        daily(&db, "pool", "pro", "2026-01-02", "2026-01-01", &mut val).unwrap();
        assert_eq!(val, 12);
    }
}
