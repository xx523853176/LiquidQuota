//! 逐轮 / 逐请求用量明细的本地统一 SQLite 总表（只存元数据，不存对话内容）。
//!
//! 数据库：`data_dir/turns.db`（`turns` 单总表，永久保留、永不截断）
//! 首次打开空库时自动只读导入旧版 `data_dir/turn_log/*.jsonl`（及 `turn_logs/*.jsonl`），绝不删除或改写旧文件。

use crate::models::{TokenUsage, UnifiedTurn};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const CREATE_TURNS_SQL: &str = "
CREATE TABLE IF NOT EXISTS turns (
  source TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  ts REAL NOT NULL,
  pool TEXT NOT NULL,
  session_id TEXT NOT NULL DEFAULT '',
  session_title TEXT NOT NULL DEFAULT '',
  workspace_name TEXT NOT NULL DEFAULT '',
  model_id TEXT NOT NULL,
  display_name TEXT NOT NULL DEFAULT '',
  input_tokens INTEGER NOT NULL DEFAULT 0,
  cache_read_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  credits REAL,
  steps INTEGER NOT NULL DEFAULT 1,
  nominal_multiplier REAL,
  routed_model TEXT,
  PRIMARY KEY (source, turn_id)
);
CREATE INDEX IF NOT EXISTS idx_turns_ts_pool ON turns(ts, pool);
CREATE INDEX IF NOT EXISTS idx_turns_pool_model ON turns(pool, model_id, ts);
CREATE TABLE IF NOT EXISTS gemini_sync_state (
  conversation_id TEXT PRIMARY KEY,
  title TEXT NOT NULL DEFAULT '',
  synced_updated_at REAL NOT NULL,
  turn_count INTEGER NOT NULL DEFAULT 0,
  synced_at REAL NOT NULL
);
";

const UPSERT_TURN_SQL: &str = "
INSERT OR REPLACE INTO turns (
  source, turn_id, ts, pool, session_id, session_title, workspace_name,
  model_id, display_name, input_tokens, cache_read_tokens, output_tokens,
  credits, steps, nominal_multiplier, routed_model
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct AgTurnRecord {
    pub ts: f64,
    /// 模型 ID
    pub m: String,
    /// 池子（ag_gem / ag_cg）
    pub p: String,
    /// 根会话 ID 前 4 位
    pub s: String,
    /// 未命中输入 token
    pub i: u64,
    /// 缓存命中 token
    pub c: u64,
    /// 输出 token
    pub o: u64,
    /// 掉缓存标记
    #[serde(default)]
    pub d: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct WbTurnRecord {
    pub ts: f64,
    /// conversationRequestId
    pub rid: String,
    /// sessionId
    #[serde(default)]
    pub sid: String,
    pub m: String,
    /// 本轮积分
    pub cr: f64,
    /// prompt_tokens（含命中与未命中）
    pub pi: u64,
    /// 缓存命中 token
    pub ch: u64,
    /// completion_tokens
    pub po: u64,
    /// 模型调用步数
    #[serde(default)]
    pub st: u32,
    /// 标称倍率
    #[serde(default)]
    pub k: Option<f64>,
    /// 路由挡位实际使用的底层模型 ID
    #[serde(default)]
    pub rm: Option<String>,
}

impl From<&AgTurnRecord> for UnifiedTurn {
    fn from(rec: &AgTurnRecord) -> Self {
        Self {
            ts: rec.ts,
            source: "antigravity".to_string(),
            pool: rec.p.clone(),
            session_id: rec.s.clone(),
            session_title: String::new(),
            workspace_name: String::new(),
            model_id: rec.m.clone(),
            display_name: rec.m.clone(),
            input_tokens: rec.i,
            cache_read_tokens: rec.c,
            output_tokens: rec.o,
            credits: None,
            steps: 1,
            nominal_multiplier: None,
            routed_model: None,
        }
    }
}

impl From<&WbTurnRecord> for UnifiedTurn {
    fn from(rec: &WbTurnRecord) -> Self {
        let usage = TokenUsage::from_prompt(rec.pi, rec.ch, rec.po);
        Self {
            ts: rec.ts,
            source: "workbuddy".to_string(),
            pool: "workbuddy".to_string(),
            session_id: rec.sid.clone(),
            session_title: String::new(),
            workspace_name: String::new(),
            model_id: rec.m.clone(),
            display_name: rec.m.clone(),
            input_tokens: usage.uncached,
            cache_read_tokens: usage.cached,
            output_tokens: usage.output,
            credits: Some(rec.cr),
            steps: rec.st,
            nominal_multiplier: rec.k,
            routed_model: rec.rm.clone(),
        }
    }
}

pub fn turns_db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("turns.db")
}

pub fn default_turn_id(turn: &UnifiedTurn) -> String {
    format!(
        "{}:{}:{}",
        turn.session_id,
        (turn.ts * 1000.0).round() as i64,
        turn.model_id
    )
}

fn legacy_dirs(data_dir: &Path) -> [PathBuf; 2] {
    [data_dir.join("turn_log"), data_dir.join("turn_logs")]
}

fn has_legacy_dir(data_dir: &Path) -> bool {
    legacy_dirs(data_dir).iter().any(|d| d.is_dir())
}

fn list_legacy_jsonl_files(dir: &Path) -> Vec<PathBuf> {
    let mut known: Vec<(u8, String, PathBuf)> = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let Some(name) = p.file_name().and_then(|x| x.to_str()) else {
            continue;
        };
        if !name.to_ascii_lowercase().ends_with(".jsonl") {
            continue;
        }
        let order = if name.starts_with("ag_") {
            0
        } else if name.starts_with("wb_") {
            1
        } else if name.starts_with("unified_") {
            2
        } else {
            3
        };
        known.push((order, name.to_string(), p));
    }
    known.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    known.into_iter().map(|(_, _, p)| p).collect()
}

fn parse_legacy_turn_line(line: &str) -> Option<(String, UnifiedTurn)> {
    let val = serde_json::from_str::<Value>(line).ok()?;
    let obj = val.as_object()?;
    if obj.contains_key("model_id") && obj.contains_key("source") {
        let turn = serde_json::from_value::<UnifiedTurn>(val).ok()?;
        let tid = default_turn_id(&turn);
        Some((tid, turn))
    } else if obj.contains_key("rid") && obj.contains_key("m") {
        let wb = serde_json::from_value::<WbTurnRecord>(val).ok()?;
        let turn = UnifiedTurn::from(&wb);
        let tid = if wb.rid.is_empty() {
            default_turn_id(&turn)
        } else {
            wb.rid
        };
        Some((tid, turn))
    } else if obj.contains_key("p") && obj.contains_key("m") {
        let ag = serde_json::from_value::<AgTurnRecord>(val).ok()?;
        let turn = UnifiedTurn::from(&ag);
        let tid = default_turn_id(&turn);
        Some((tid, turn))
    } else {
        None
    }
}

fn import_legacy_jsonl_if_empty(con: &mut Connection, data_dir: &Path) {
    let is_empty = con
        .query_row("SELECT 1 FROM turns LIMIT 1", [], |_| Ok(()))
        .is_err();
    if !is_empty {
        return;
    }

    let mut files = Vec::new();
    for dir in legacy_dirs(data_dir) {
        if dir.is_dir() {
            files.extend(list_legacy_jsonl_files(&dir));
        }
    }
    if files.is_empty() {
        return;
    }

    let Ok(tx) = con.transaction() else {
        return;
    };
    if let Ok(mut stmt) = tx.prepare(UPSERT_TURN_SQL) {
        for path in files {
            let Ok(f) = fs::File::open(&path) else {
                continue;
            };
            for line in BufReader::new(f).lines().flatten() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some((turn_id, t)) = parse_legacy_turn_line(trimmed) {
                    let _ = stmt.execute(params![
                        t.source,
                        turn_id,
                        t.ts,
                        t.pool,
                        t.session_id,
                        t.session_title,
                        t.workspace_name,
                        t.model_id,
                        t.display_name,
                        t.input_tokens as i64,
                        t.cache_read_tokens as i64,
                        t.output_tokens as i64,
                        t.credits,
                        t.steps as i64,
                        t.nominal_multiplier,
                        t.routed_model,
                    ]);
                }
            }
        }
    }
    let _ = tx.commit();
}

static TURNS_DB_POOL: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<Connection>>>>> = OnceLock::new();

fn turns_db_cache_key(data_dir: &Path) -> PathBuf {
    let dir = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    dir.join("turns.db")
}

#[cfg(test)]
pub(crate) fn close_test_db(dir:&Path) {
    if let Some(pool)=TURNS_DB_POOL.get(){pool.lock().unwrap().remove(&turns_db_cache_key(dir));}
}

pub(crate) fn open_turns_db(data_dir: &Path) -> Option<Arc<Mutex<Connection>>> {
    if fs::create_dir_all(data_dir).is_err() {
        return None;
    }
    let db_path = turns_db_path(data_dir);
    let key = turns_db_cache_key(data_dir);
    let pool = TURNS_DB_POOL.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = pool.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(&key) {
        if db_path.is_file() {
            return Some(Arc::clone(existing));
        }
        map.remove(&key);
    }
    let mut con = Connection::open(&db_path).ok()?;
    let _ = con.busy_timeout(Duration::from_millis(500));
    let _ = con.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;");
    con.execute_batch(CREATE_TURNS_SQL).ok()?;
    let has_routed_model = con
        .prepare("PRAGMA table_info(turns)")
        .ok()
        .and_then(|mut stmt| {
            let rows = stmt.query_map([], |r| r.get::<_, String>(1)).ok()?;
            Some(rows.flatten().any(|name| name == "routed_model"))
        })
        .unwrap_or(false);
    if !has_routed_model {
        let _ = con.execute_batch("ALTER TABLE turns ADD COLUMN routed_model TEXT;");
    }
    import_legacy_jsonl_if_empty(&mut con, data_dir);
    let arc = Arc::new(Mutex::new(con));
    map.insert(key, Arc::clone(&arc));
    Some(arc)
}

/// 低频收敛 `turns.db-wal`：文件不存在或小于阈值时零 SQLite 开销直接返回。
pub(crate) fn checkpoint_turns_db_wal(
    data_dir: &Path,
    min_wal_bytes: u64,
) -> Result<(bool, u64), String> {
    let wal_path = data_dir.join("turns.db-wal");
    let before_size = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    if before_size == 0 || before_size < min_wal_bytes {
        return Ok((false, before_size));
    }
    let Some(con_arc) = open_turns_db(data_dir) else {
        return Err("无法打开 turns.db".to_string());
    };
    let (_busy, _log_frames, checkpointed_frames): (i64, i64, i64) = {
        let con = con_arc
            .lock()
            .map_err(|_| "turns.db 锁已损坏".to_string())?;
        con.query_row("PRAGMA wal_checkpoint(TRUNCATE);", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|e| format!("WAL checkpoint 失败: {e}"))?
    };
    let after_size = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    Ok((checkpointed_frames > 0 || after_size < before_size, after_size))
}

fn upsert_items_with_ids(data_dir: &Path, items: &[(String, UnifiedTurn)]) {
    if items.is_empty() {
        return;
    }
    let Some(con_arc) = open_turns_db(data_dir) else {
        return;
    };
    let mut con = con_arc.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(tx) = con.transaction() else {
        return;
    };
    {
        let Ok(mut stmt) = tx.prepare(UPSERT_TURN_SQL) else {
            return;
        };
        let mut del_legacy_stmt = tx
            .prepare(
                "DELETE FROM turns
                 WHERE source = 'antigravity'
                   AND length(session_id) <= 4
                   AND ABS(ts - ?1) < 0.002
                   AND pool = ?2
                   AND model_id = ?3
                   AND input_tokens = ?4
                   AND cache_read_tokens = ?5
                   AND output_tokens = ?6",
            )
            .ok();
        for (turn_id, t) in items {
            if t.source == "antigravity" && t.session_id.chars().count() > 4 {
                if let Some(ref mut del_stmt) = del_legacy_stmt {
                    let _ = del_stmt.execute(params![
                        t.ts,
                        t.pool,
                        t.model_id,
                        t.input_tokens as i64,
                        t.cache_read_tokens as i64,
                        t.output_tokens as i64,
                    ]);
                }
            }
            let _ = stmt.execute(params![
                t.source,
                turn_id,
                t.ts,
                t.pool,
                t.session_id,
                t.session_title,
                t.workspace_name,
                t.model_id,
                t.display_name,
                t.input_tokens as i64,
                t.cache_read_tokens as i64,
                t.output_tokens as i64,
                t.credits,
                t.steps as i64,
                t.nominal_multiplier,
                t.routed_model,
            ]);
        }
    }
    let _ = tx.commit();
}

/// 批量幂等写入统一逐轮记录到 `data/turns.db`。
pub fn upsert_unified_turns(data_dir: &Path, turns: &[UnifiedTurn]) {
    if turns.is_empty() {
        return;
    }
    let items: Vec<(String, UnifiedTurn)> = turns
        .iter()
        .cloned()
        .map(|t| (default_turn_id(&t), t))
        .collect();
    upsert_items_with_ids(data_dir, &items);
}

/// 批量幂等写入 WorkBuddy 请求记录（显式保留 `conversationRequestId` 作为 `turn_id`）。
pub fn upsert_wb_turns_with_ids(data_dir: &Path, items: &[(String, UnifiedTurn)]) {
    upsert_items_with_ids(data_dir, items);
}

/// 高效查询 `data/turns.db` 中的统一逐轮记录（按时间升序返回，永不截断）。
pub fn query_unified_turns(
    data_dir: &Path,
    since_ts: Option<f64>,
    pool: Option<&str>,
) -> Vec<UnifiedTurn> {
    let db_path = turns_db_path(data_dir);
    if !db_path.is_file() && !has_legacy_dir(data_dir) {
        return Vec::new();
    }
    let Some(con_arc) = open_turns_db(data_dir) else {
        return Vec::new();
    };
    let con = con_arc.lock().unwrap_or_else(|e| e.into_inner());

    let norm_pool = pool
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "all");
    let sql = match (since_ts, norm_pool) {
        (Some(_), Some(_)) => {
            "SELECT ts, source, pool, session_id, session_title, workspace_name, model_id, display_name, input_tokens, cache_read_tokens, output_tokens, credits, steps, nominal_multiplier, routed_model
             FROM turns WHERE ts >= ?1 AND pool = ?2 ORDER BY ts ASC"
        }
        (Some(_), None) => {
            "SELECT ts, source, pool, session_id, session_title, workspace_name, model_id, display_name, input_tokens, cache_read_tokens, output_tokens, credits, steps, nominal_multiplier, routed_model
             FROM turns WHERE ts >= ?1 ORDER BY ts ASC"
        }
        (None, Some(_)) => {
            "SELECT ts, source, pool, session_id, session_title, workspace_name, model_id, display_name, input_tokens, cache_read_tokens, output_tokens, credits, steps, nominal_multiplier, routed_model
             FROM turns WHERE pool = ?1 ORDER BY ts ASC"
        }
        (None, None) => {
            "SELECT ts, source, pool, session_id, session_title, workspace_name, model_id, display_name, input_tokens, cache_read_tokens, output_tokens, credits, steps, nominal_multiplier, routed_model
             FROM turns ORDER BY ts ASC"
        }
    };

    let Ok(mut stmt) = con.prepare(sql) else {
        return Vec::new();
    };
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<UnifiedTurn> {
        Ok(UnifiedTurn {
            ts: r.get(0)?,
            source: r.get(1)?,
            pool: r.get(2)?,
            session_id: r.get(3)?,
            session_title: r.get(4)?,
            workspace_name: r.get(5)?,
            model_id: r.get(6)?,
            display_name: r.get(7)?,
            input_tokens: r.get::<_, i64>(8)?.max(0) as u64,
            cache_read_tokens: r.get::<_, i64>(9)?.max(0) as u64,
            output_tokens: r.get::<_, i64>(10)?.max(0) as u64,
            credits: r.get(11)?,
            steps: r.get::<_, i64>(12)?.max(0) as u32,
            nominal_multiplier: r.get(13)?,
            routed_model: r.get(14)?,
        })
    };

    let mut out = Vec::new();
    match (since_ts, norm_pool) {
        (Some(s), Some(p)) => {
            if let Ok(rows) = stmt.query_map(params![s, p], map_row) {
                for item in rows.flatten() {
                    out.push(item);
                }
            }
        }
        (Some(s), None) => {
            if let Ok(rows) = stmt.query_map(params![s], map_row) {
                for item in rows.flatten() {
                    out.push(item);
                }
            }
        }
        (None, Some(p)) => {
            if let Ok(rows) = stmt.query_map(params![p], map_row) {
                for item in rows.flatten() {
                    out.push(item);
                }
            }
        }
        (None, None) => {
            if let Ok(rows) = stmt.query_map([], map_row) {
                for item in rows.flatten() {
                    out.push(item);
                }
            }
        }
    }
    out
}

#[allow(dead_code)]
pub fn append_ag_turn(data_dir: &Path, rec: &AgTurnRecord) {
    let turn = UnifiedTurn::from(rec);
    upsert_unified_turns(data_dir, &[turn]);
}

#[allow(dead_code)]
pub fn append_wb_turn(data_dir: &Path, rec: &WbTurnRecord) {
    let turn = UnifiedTurn::from(rec);
    let tid = if rec.rid.is_empty() {
        default_turn_id(&turn)
    } else {
        rec.rid.clone()
    };
    upsert_items_with_ids(data_dir, &[(tid, turn)]);
}

/// 兼容保留的旧接口：全面切入 `turns.db` 后永不截断、不删除任何历史记录与旧文件。
pub fn prune_old(_data_dir: &Path) {}

#[allow(dead_code)]
pub fn load_ag_turns(data_dir: &Path, since_ts: Option<f64>) -> Vec<AgTurnRecord> {
    let db_path = turns_db_path(data_dir);
    if !db_path.is_file() && !has_legacy_dir(data_dir) {
        return Vec::new();
    }
    let Some(con_arc) = open_turns_db(data_dir) else {
        return Vec::new();
    };
    let con = con_arc.lock().unwrap_or_else(|e| e.into_inner());
    let sql = if since_ts.is_some() {
        "SELECT ts, model_id, pool, session_id, input_tokens, cache_read_tokens, output_tokens
         FROM turns WHERE source = 'antigravity' AND ts >= ?1 ORDER BY ts ASC"
    } else {
        "SELECT ts, model_id, pool, session_id, input_tokens, cache_read_tokens, output_tokens
         FROM turns WHERE source = 'antigravity' ORDER BY ts ASC"
    };
    let Ok(mut stmt) = con.prepare(sql) else {
        return Vec::new();
    };
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<AgTurnRecord> {
        let ts: f64 = r.get(0)?;
        let m: String = r.get(1)?;
        let p: String = r.get(2)?;
        let sid: String = r.get(3)?;
        let i = r.get::<_, i64>(4)?.max(0) as u64;
        let c = r.get::<_, i64>(5)?.max(0) as u64;
        let o = r.get::<_, i64>(6)?.max(0) as u64;
        Ok(AgTurnRecord {
            ts,
            m,
            p,
            s: sid.chars().take(4).collect(),
            i,
            c,
            o,
            d: c == 0 && i >= 20_000,
        })
    };
    let mut out = Vec::new();
    if let Some(s) = since_ts {
        if let Ok(rows) = stmt.query_map(params![s], map_row) {
            for item in rows.flatten() {
                out.push(item);
            }
        }
    } else if let Ok(rows) = stmt.query_map([], map_row) {
        for item in rows.flatten() {
            out.push(item);
        }
    }
    out
}

/// 读取 WB 历史落盘，按请求 ID 去重（同一请求在 `turns.db` 中已按主键幂等覆盖）。
pub fn load_wb_latest(data_dir: &Path) -> HashMap<String, WbTurnRecord> {
    let db_path = turns_db_path(data_dir);
    if !db_path.is_file() && !has_legacy_dir(data_dir) {
        return HashMap::new();
    }
    let Some(con_arc) = open_turns_db(data_dir) else {
        return HashMap::new();
    };
    let con = con_arc.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(mut stmt) = con.prepare(
        "SELECT turn_id, ts, session_id, model_id, credits, input_tokens, cache_read_tokens, output_tokens, steps, nominal_multiplier, routed_model
         FROM turns WHERE source = 'workbuddy'",
    ) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    if let Ok(rows) = stmt.query_map([], |r| {
        let rid: String = r.get(0)?;
        let ts: f64 = r.get(1)?;
        let sid: String = r.get(2)?;
        let m: String = r.get(3)?;
        let cr: Option<f64> = r.get(4)?;
        let input = r.get::<_, i64>(5)?.max(0) as u64;
        let ch = r.get::<_, i64>(6)?.max(0) as u64;
        let po = r.get::<_, i64>(7)?.max(0) as u64;
        let st = r.get::<_, i64>(8)?.max(0) as u32;
        let k: Option<f64> = r.get(9)?;
        let rm: Option<String> = r.get(10)?;
        Ok(WbTurnRecord {
            ts,
            rid,
            sid,
            m,
            cr: cr.unwrap_or(0.0),
            pi: input.saturating_add(ch),
            ch,
            po,
            st,
            k,
            rm,
        })
    }) {
        for rec in rows.flatten() {
            if !rec.rid.is_empty() {
                map.insert(rec.rid.clone(), rec);
            }
        }
    }
    map
}

#[allow(dead_code)]
pub fn load_unified_turns(data_dir: &Path, since_ts: Option<f64>) -> Vec<UnifiedTurn> {
    query_unified_turns(data_dir, since_ts, None)
}

pub fn load_gemini_sync_states(data_dir: &Path) -> HashMap<String, f64> {
    let mut out = HashMap::new();
    let Some(db) = open_turns_db(data_dir) else {
        return out;
    };
    let Ok(con) = db.lock() else {
        return out;
    };
    let Ok(mut stmt) = con.prepare("SELECT conversation_id, synced_updated_at FROM gemini_sync_state")
    else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))) else {
        return out;
    };
    for (cid, upd) in rows.flatten() {
        if !cid.is_empty() {
            out.insert(cid, upd);
        }
    }
    out
}

pub fn commit_gemini_conversation_atomic(
    data_dir: &Path,
    conv_id: &str,
    title: &str,
    conv_updated_at: f64,
    turns: &[(String, UnifiedTurn)],
    synced_at: f64,
) -> Result<usize, String> {
    let Some(db) = open_turns_db(data_dir) else {
        return Err("无法打开 turns.db".to_string());
    };
    let mut con = db.lock().map_err(|_| "turns.db 锁已损坏".to_string())?;
    let tx = con
        .transaction()
        .map_err(|e| format!("开启事务失败: {e}"))?;
    tx.execute(
        "DELETE FROM turns WHERE source = 'gemini' AND session_id = ?1",
        params![conv_id],
    )
    .map_err(|e| format!("清理旧 Gemini 轮次失败: {e}"))?;
    let mut count = 0usize;
    {
        let mut stmt = tx
            .prepare(UPSERT_TURN_SQL)
            .map_err(|e| format!("准备 turns 写入失败: {e}"))?;
        for (turn_id, t) in turns {
            stmt.execute(params![
                "gemini",
                turn_id,
                t.ts,
                "gem",
                t.session_id,
                t.session_title,
                t.workspace_name,
                t.model_id,
                t.display_name,
                t.input_tokens as i64,
                t.cache_read_tokens as i64,
                t.output_tokens as i64,
                t.credits,
                t.steps as i64,
                t.nominal_multiplier,
                t.routed_model,
            ])
            .map_err(|e| format!("写入 Gemini turn 失败: {e}"))?;
            count += 1;
        }
    }
    tx.execute(
        "INSERT OR REPLACE INTO gemini_sync_state (conversation_id, title, synced_updated_at, turn_count, synced_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![conv_id, title, conv_updated_at, count as i64, synced_at],
    )
    .map_err(|e| format!("写入 gemini_sync_state 失败: {e}"))?;
    tx.commit().map_err(|e| format!("提交事务失败: {e}"))?;
    Ok(count)
}

pub fn load_gemini_sync_db_stats(data_dir: &Path) -> (u32, u32, u64, u64) {
    let Some(db) = open_turns_db(data_dir) else {
        return (0, 0, 0, 0);
    };
    let Ok(con) = db.lock() else {
        return (0, 0, 0, 0);
    };
    let synced_convs: u32 = con
        .query_row("SELECT COUNT(*) FROM gemini_sync_state", [], |r| {
            r.get::<_, i64>(0)
        })
        .map(|v| v.max(0) as u32)
        .unwrap_or(0);
    let (total_turns, total_in, total_out): (u32, u64, u64) = con
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0)
             FROM turns WHERE source = 'gemini' AND pool = 'gem'",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?.max(0) as u32,
                    r.get::<_, i64>(1)?.max(0) as u64,
                    r.get::<_, i64>(2)?.max(0) as u64,
                ))
            },
        )
        .unwrap_or((0, 0, 0));
    (synced_convs, total_turns, total_in, total_out)
}

pub fn has_legacy_gemini_rc_turns(data_dir: &Path) -> bool {
    let Some(db) = open_turns_db(data_dir) else {
        return false;
    };
    let Ok(con) = db.lock() else {
        return false;
    };
    con.query_row(
        "SELECT 1 FROM turns WHERE source = 'gemini' AND turn_id LIKE '%:rc_%' LIMIT 1",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, TimeZone};
    use std::fs::OpenOptions;
    use std::io::Write;

    fn month_of_ts(ts: f64) -> String {
        let secs = if ts.is_finite() && ts > 0.0 { ts as i64 } else { 0 };
        Local
            .timestamp_opt(secs, 0)
            .single()
            .map(|d| d.format("%Y-%m").to_string())
            .unwrap_or_else(|| "1970-01".to_string())
    }

    fn write_legacy_jsonl_line(data_dir: &Path, folder: &str, prefix: &str, ts: f64, line: &str) {
        let dir = data_dir.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}_{}.jsonl", prefix, month_of_ts(ts)));
        let mut f = OpenOptions::new().create(true).append(true).open(&path).unwrap();
        writeln!(f, "{}", line).unwrap();
    }

    #[test]
    fn token_units_agree_for_split_and_inclusive_prompts() {
        let ag = UnifiedTurn::from(&AgTurnRecord {
            i: 40, c: 60, o: 20, ..Default::default()
        });
        let wb = UnifiedTurn::from(&WbTurnRecord {
            pi: 100, ch: 60, po: 20, ..Default::default()
        });
        for row in [ag, wb] {
            assert_eq!((row.input_tokens, row.cache_read_tokens, row.output_tokens), (40, 60, 20));
            assert_eq!(row.input_tokens + row.cache_read_tokens + row.output_tokens, 120);
            assert_eq!(crate::analytics::weighted_equiv_tokens(
                row.input_tokens, row.cache_read_tokens, row.output_tokens), 126.0);
        }
        let bad = TokenUsage::from_prompt(100, 150, 20);
        assert_eq!((bad.uncached, bad.cached, bad.total()), (0, 100, 120));
    }

    #[test]
    fn append_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("turn_log_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Local::now().timestamp() as f64;
        let a = AgTurnRecord {
            ts: now,
            m: "gemini-3-pro".to_string(),
            p: "ag_gem".to_string(),
            s: "abcd".to_string(),
            i: 10,
            c: 90,
            o: 5,
            d: false,
        };
        append_ag_turn(&dir, &a);
        // 幂等重复写入不产生重复行
        append_ag_turn(&dir, &a);
        let turns = load_ag_turns(&dir, None);
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].m, "gemini-3-pro");
        assert_eq!(turns[0].c, 90);

        let w1 = WbTurnRecord {
            ts: now,
            rid: "req-a".to_string(),
            sid: "sid".to_string(),
            m: "deepseek-v4.1-flash".to_string(),
            cr: 1.18,
            pi: 100,
            ch: 80,
            po: 20,
            st: 2,
            k: Some(0.11),
            rm: None,
        };
        append_wb_turn(&dir, &w1);
        let w2 = WbTurnRecord { cr: 1.5, ..w1.clone() };
        append_wb_turn(&dir, &w2);
        let latest = load_wb_latest(&dir);
        assert_eq!(latest.len(), 1);
        assert!((latest["req-a"].cr - 1.5).abs() < 1e-9);

        // 超过 365 天的历史记录也永不截断
        let old_ts = now - 500.0 * 86_400.0;
        let old_ag = AgTurnRecord {
            ts: old_ts,
            ..a.clone()
        };
        append_ag_turn(&dir, &old_ag);
        prune_old(&dir);
        assert_eq!(load_ag_turns(&dir, None).len(), 2);
        assert!(turns_db_path(&dir).is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_legacy_jsonl_readonly_and_upserts_idempotently() {
        let dir = std::env::temp_dir().join(format!("turn_log_mixed_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Local::now().timestamp() as f64;

        let ag = AgTurnRecord {
            ts: now - 30.0,
            m: "gemini-4-neon".to_string(),
            p: "ag_gem".to_string(),
            s: "root".to_string(),
            i: 120,
            c: 880,
            o: 45,
            d: false,
        };
        write_legacy_jsonl_line(
            &dir,
            "turn_log",
            "ag",
            ag.ts,
            &serde_json::to_string(&ag).unwrap(),
        );

        let wb1 = WbTurnRecord {
            ts: now - 20.0,
            rid: "req-mix-1".to_string(),
            sid: "wb-sess".to_string(),
            m: "deepseek-v4.1-flash".to_string(),
            cr: 1.10,
            pi: 500,
            ch: 400,
            po: 50,
            st: 1,
            k: Some(0.11),
            rm: None,
        };
        let wb2 = WbTurnRecord {
            cr: 1.65,
            st: 2,
            ..wb1.clone()
        };
        write_legacy_jsonl_line(
            &dir,
            "turn_log",
            "wb",
            wb1.ts,
            &serde_json::to_string(&wb1).unwrap(),
        );
        write_legacy_jsonl_line(
            &dir,
            "turn_log",
            "wb",
            wb2.ts,
            &serde_json::to_string(&wb2).unwrap(),
        );

        let u_new = UnifiedTurn {
            ts: now - 10.0,
            source: "workbuddy".to_string(),
            pool: "workbuddy".to_string(),
            session_id: "wb-sess-2".to_string(),
            session_title: "混合日志".to_string(),
            workspace_name: "liquid_quota".to_string(),
            model_id: "claude-sonnet-4".to_string(),
            display_name: "Claude Sonnet 4".to_string(),
            input_tokens: 300,
            cache_read_tokens: 1700,
            output_tokens: 90,
            credits: Some(2.4),
            steps: 3,
            nominal_multiplier: Some(1.0),
            routed_model: None,
        };
        write_legacy_jsonl_line(
            &dir,
            "turn_logs",
            "unified",
            u_new.ts,
            &serde_json::to_string(&u_new).unwrap(),
        );

        // 混入旧格式 AgTurnRecord 行
        let ag_inline = AgTurnRecord {
            ts: now - 5.0,
            m: "claude-opus-4".to_string(),
            p: "ag_cg".to_string(),
            s: "inln".to_string(),
            i: 50,
            c: 150,
            o: 25,
            d: true,
        };
        write_legacy_jsonl_line(
            &dir,
            "turn_log",
            "unified",
            now - 5.0,
            &serde_json::to_string(&ag_inline).unwrap(),
        );

        let month = month_of_ts(now);
        let ag_path = dir.join("turn_log").join(format!("ag_{}.jsonl", month));
        let wb_path = dir.join("turn_log").join(format!("wb_{}.jsonl", month));
        let ag_before = fs::read_to_string(&ag_path).unwrap();
        let wb_before = fs::read_to_string(&wb_path).unwrap();

        let all = load_unified_turns(&dir, None);
        assert_eq!(all.len(), 4);

        assert_eq!(all[0].source, "antigravity");
        assert_eq!(all[0].model_id, "gemini-4-neon");
        assert_eq!(all[0].input_tokens, 120);
        assert_eq!(all[0].cache_read_tokens, 880);
        assert_eq!(all[0].credits, None);

        assert_eq!(all[1].source, "workbuddy");
        assert_eq!(all[1].input_tokens, 100);
        assert_eq!(all[1].cache_read_tokens, 400);
        assert_eq!(all[1].output_tokens, 50);
        assert_eq!(all[1].steps, 2);
        assert!((all[1].credits.unwrap() - 1.65).abs() < 1e-9);
        assert_eq!(all[1].nominal_multiplier, Some(0.11));

        assert_eq!(all[2], u_new);

        assert_eq!(all[3].source, "antigravity");
        assert_eq!(all[3].pool, "ag_cg");
        assert_eq!(all[3].model_id, "claude-opus-4");

        // since_ts + pool 过滤
        let recent = query_unified_turns(&dir, Some(now - 15.0), None);
        assert_eq!(recent.len(), 2);
        let cg_only = query_unified_turns(&dir, None, Some("ag_cg"));
        assert_eq!(cg_only.len(), 1);
        assert_eq!(cg_only[0].model_id, "claude-opus-4");

        // 完整 session_id 幂等补齐会自动升级旧 4 字符前缀行且不重复
        let upgraded_ag = UnifiedTurn {
            ts: ag.ts,
            source: "antigravity".to_string(),
            pool: "ag_gem".to_string(),
            session_id: "root-full-uuid-1234".to_string(),
            session_title: "测试标题".to_string(),
            workspace_name: "liquid_quota".to_string(),
            model_id: "gemini-4-neon".to_string(),
            display_name: "Gemini 4 Neon".to_string(),
            input_tokens: 120,
            cache_read_tokens: 880,
            output_tokens: 45,
            credits: None,
            steps: 1,
            nominal_multiplier: None,
            routed_model: None,
        };
        upsert_unified_turns(&dir, &[upgraded_ag.clone(), upgraded_ag]);
        let after_upgrade = query_unified_turns(&dir, None, Some("ag_gem"));
        assert_eq!(after_upgrade.len(), 1);
        assert_eq!(after_upgrade[0].session_id, "root-full-uuid-1234");
        assert_eq!(after_upgrade[0].session_title, "测试标题");

        // 旧文件绝不被删除或改写
        assert!(ag_path.is_file());
        assert!(wb_path.is_file());
        assert_eq!(fs::read_to_string(&ag_path).unwrap(), ag_before);
        assert_eq!(fs::read_to_string(&wb_path).unwrap(), wb_before);
        assert_eq!(load_ag_turns(&dir, None).len(), 2);
        assert!((load_wb_latest(&dir)["req-mix-1"].cr - 1.65).abs() < 1e-9);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reuses_connection_per_path_and_isolates_different_dirs() {
        let base = std::env::temp_dir().join(format!("turn_log_pool_test_{}", std::process::id()));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let now = Local::now().timestamp() as f64;
        append_ag_turn(
            &dir_a,
            &AgTurnRecord {
                ts: now,
                m: "model-a".to_string(),
                p: "ag_gem".to_string(),
                s: "aaaa".to_string(),
                i: 10,
                c: 20,
                o: 5,
                d: false,
            },
        );
        append_ag_turn(
            &dir_b,
            &AgTurnRecord {
                ts: now,
                m: "model-b".to_string(),
                p: "ag_cg".to_string(),
                s: "bbbb".to_string(),
                i: 30,
                c: 40,
                o: 15,
                d: false,
            },
        );

        let c_a1 = open_turns_db(&dir_a).unwrap();
        let c_a2 = open_turns_db(&dir_a).unwrap();
        let c_b1 = open_turns_db(&dir_b).unwrap();
        assert!(Arc::ptr_eq(&c_a1, &c_a2));
        assert!(!Arc::ptr_eq(&c_a1, &c_b1));

        let rows_a = query_unified_turns(&dir_a, None, None);
        let rows_b = query_unified_turns(&dir_b, None, None);
        assert_eq!(rows_a.len(), 1);
        assert_eq!(rows_a[0].model_id, "model-a");
        assert_eq!(rows_b.len(), 1);
        assert_eq!(rows_b[0].model_id, "model-b");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn gemini_sync_atomic_commit_and_isolation() {
        let dir = std::env::temp_dir().join(format!("turn_log_gem_sync_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let now = Local::now().timestamp() as f64;

        let ag = AgTurnRecord {
            ts: now - 20.0,
            m: "gemini-3-pro".to_string(),
            p: "ag_gem".to_string(),
            s: "ag1".to_string(),
            i: 50,
            c: 100,
            o: 25,
            d: false,
        };
        let wb = WbTurnRecord {
            ts: now - 15.0,
            rid: "wb-r1".to_string(),
            sid: "wb-s1".to_string(),
            m: "deepseek-v4".to_string(),
            cr: 1.2,
            pi: 200,
            ch: 50,
            po: 30,
            st: 1,
            k: None,
            rm: None,
        };
        append_ag_turn(&dir, &ag);
        append_wb_turn(&dir, &wb);

        let gem_turns = vec![
            (
                "gem:c_123:0".to_string(),
                UnifiedTurn {
                    ts: now - 10.0,
                    source: "gemini".to_string(),
                    pool: "gem".to_string(),
                    session_id: "c_123".to_string(),
                    session_title: "测试对话".to_string(),
                    workspace_name: String::new(),
                    model_id: "gemini-web".to_string(),
                    display_name: "Gemini Web".to_string(),
                    input_tokens: 42,
                    cache_read_tokens: 0,
                    output_tokens: 128,
                    credits: None,
                    steps: 1,
                    nominal_multiplier: None,
                    routed_model: None,
                },
            ),
            (
                "gem:c_123:1".to_string(),
                UnifiedTurn {
                    ts: now - 5.0,
                    source: "gemini".to_string(),
                    pool: "gem".to_string(),
                    session_id: "c_123".to_string(),
                    session_title: "测试对话".to_string(),
                    workspace_name: String::new(),
                    model_id: "gemini-web".to_string(),
                    display_name: "Gemini Web".to_string(),
                    input_tokens: 18,
                    cache_read_tokens: 0,
                    output_tokens: 64,
                    credits: None,
                    steps: 1,
                    nominal_multiplier: None,
                    routed_model: None,
                },
            ),
        ];

        let committed = commit_gemini_conversation_atomic(
            &dir,
            "c_123",
            "测试对话",
            now - 5.0,
            &gem_turns,
            now,
        )
        .expect("atomic commit ok");
        assert_eq!(committed, 2);

        let states = load_gemini_sync_states(&dir);
        assert_eq!(states.len(), 1);
        assert!((states["c_123"] - (now - 5.0)).abs() < 1e-6);

        let gem_rows = query_unified_turns(&dir, None, Some("gem"));
        assert_eq!(gem_rows.len(), 2);
        assert!(gem_rows.iter().all(|r| r.source == "gemini" && r.pool == "gem"));

        let ag_rows = query_unified_turns(&dir, None, Some("ag_gem"));
        assert_eq!(ag_rows.len(), 1);
        assert_eq!(ag_rows[0].source, "antigravity");

        let wb_rows = query_unified_turns(&dir, None, Some("workbuddy"));
        assert_eq!(wb_rows.len(), 1);
        assert_eq!(wb_rows[0].source, "workbuddy");

        let (convs, turns, in_tok, out_tok) = load_gemini_sync_db_stats(&dir);
        assert_eq!(convs, 1);
        assert_eq!(turns, 2);
        assert_eq!(in_tok, 60);
        assert_eq!(out_tok, 192);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn checkpoint_wal_truncates_and_preserves_all_turns() {
        let dir = std::env::temp_dir().join(format!(
            "turn_log_wal_ckpt_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // WAL 文件不存在时零开销直接返回
        assert_eq!(checkpoint_turns_db_wal(&dir, 1).unwrap(), (false, 0));

        let now = Local::now().timestamp() as f64;
        let count = 120usize;
        let batch: Vec<UnifiedTurn> = (0..count)
            .map(|i| UnifiedTurn {
                ts: now + i as f64,
                source: "antigravity".to_string(),
                pool: "ag_gem".to_string(),
                session_id: format!("sess-{i:04}"),
                session_title: format!("WAL checkpoint 测试 {i}"),
                workspace_name: "LiquidQuota".to_string(),
                model_id: "gemini-4-neon".to_string(),
                display_name: "Gemini 4 Neon".to_string(),
                input_tokens: 100 + i as u64,
                cache_read_tokens: 200,
                output_tokens: 50,
                credits: None,
                steps: 1,
                nominal_multiplier: None,
                routed_model: None,
            })
            .collect();
        upsert_unified_turns(&dir, &batch);

        let wal_path = dir.join("turns.db-wal");
        let before_wal = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        assert!(before_wal > 0, "expected WAL to grow after writes");

        // 高于阈值时跳过
        let (ran_high, seen_size) = checkpoint_turns_db_wal(&dir, u64::MAX).unwrap();
        assert!(!ran_high);
        assert_eq!(seen_size, before_wal);

        // 低于阈值时执行 TRUNCATE checkpoint 并保持所有记录完整
        let (ran_ckpt, after_wal) = checkpoint_turns_db_wal(&dir, 1).unwrap();
        assert!(ran_ckpt);
        assert!(after_wal < before_wal);
        assert_eq!(after_wal, 0);

        let rows = query_unified_turns(&dir, None, None);
        assert_eq!(rows.len(), count);
        assert_eq!(rows[0].session_id, "sess-0000");
        assert_eq!(rows[count - 1].session_id, format!("sess-{:04}", count - 1));
        assert_eq!(rows[count - 1].input_tokens, 100 + (count - 1) as u64);

        close_test_db(&dir);
        let _ = fs::remove_dir_all(&dir);
    }
}
