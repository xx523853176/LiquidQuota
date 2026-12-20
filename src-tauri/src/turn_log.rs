//! 逐轮 / 逐请求用量明细的本地落盘（只存元数据，不存对话内容与标题）。
//!
//! 目录：`data_dir/turn_log/`
//! - `ag_YYYY-MM.jsonl`：反重力每轮模型调用
//! - `wb_YYYY-MM.jsonl`：WorkBuddy 每次对话请求
//!
//! 按月分文件、只追加；超过 365 天的月份在启动时自动清理。

use crate::models::UnifiedTurn;
use chrono::{Local, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

pub const TURN_LOG_KEEP_DAYS: i64 = 365;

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
        }
    }
}

impl From<&WbTurnRecord> for UnifiedTurn {
    fn from(rec: &WbTurnRecord) -> Self {
        let hit = rec.ch.min(rec.pi);
        Self {
            ts: rec.ts,
            source: "workbuddy".to_string(),
            pool: "workbuddy".to_string(),
            session_id: rec.sid.clone(),
            session_title: String::new(),
            workspace_name: String::new(),
            model_id: rec.m.clone(),
            display_name: rec.m.clone(),
            input_tokens: rec.pi.saturating_sub(hit),
            cache_read_tokens: hit,
            output_tokens: rec.po,
            credits: Some(rec.cr),
            steps: rec.st,
            nominal_multiplier: rec.k,
        }
    }
}

pub fn turn_log_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("turn_log")
}

fn month_of_ts(ts: f64) -> String {
    let secs = if ts.is_finite() && ts > 0.0 { ts as i64 } else { 0 };
    Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|d| d.format("%Y-%m").to_string())
        .unwrap_or_else(|| "1970-01".to_string())
}

fn append_record(data_dir: &Path, prefix: &str, ts: f64, json_line: &str) {
    let dir = turn_log_dir(data_dir);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(format!("{}_{}.jsonl", prefix, month_of_ts(ts)));
    let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = writeln!(f, "{}", json_line);
}

pub fn append_ag_turn(data_dir: &Path, rec: &AgTurnRecord) {
    if let Ok(line) = serde_json::to_string(rec) {
        append_record(data_dir, "ag", rec.ts, &line);
    }
}

pub fn append_wb_turn(data_dir: &Path, rec: &WbTurnRecord) {
    if let Ok(line) = serde_json::to_string(rec) {
        append_record(data_dir, "wb", rec.ts, &line);
    }
}

#[allow(dead_code)]
pub fn append_unified_turn(data_dir: &Path, turn: &UnifiedTurn) {
    if let Ok(line) = serde_json::to_string(turn) {
        append_record(data_dir, "unified", turn.ts, &line);
    }
}

fn list_month_files(dir: &Path, prefix: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let Some(name) = p.file_name().and_then(|x| x.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix(prefix) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('_') else {
            continue;
        };
        let Some(month) = rest.strip_suffix(".jsonl") else {
            continue;
        };
        if month.len() == 7 && month.as_bytes()[4] == b'-' {
            out.push((month.to_string(), p));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 清理超过保留期的月份文件（启动时调用一次即可）。
pub fn prune_old(data_dir: &Path) {
    let dir = turn_log_dir(data_dir);
    if !dir.is_dir() {
        return;
    }
    let cutoff_month = month_of_ts(
        Local::now().timestamp() as f64 - (TURN_LOG_KEEP_DAYS as f64) * 86_400.0,
    );
    for prefix in ["ag", "wb", "unified"] {
        for (month, path) in list_month_files(&dir, prefix) {
            if month.as_str() < cutoff_month.as_str() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

pub fn load_ag_turns(data_dir: &Path, since_ts: Option<f64>) -> Vec<AgTurnRecord> {
    let dir = turn_log_dir(data_dir);
    let mut out = Vec::new();
    for (_month, path) in list_month_files(&dir, "ag") {
        let Ok(f) = fs::File::open(&path) else {
            continue;
        };
        for line in BufReader::new(f).lines().flatten() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<AgTurnRecord>(&line) {
                if since_ts.map(|s| rec.ts >= s).unwrap_or(true) {
                    out.push(rec);
                }
            }
        }
    }
    out
}

/// 读取 WB 历史落盘，按请求 ID 去重（同一请求若多次更新记录，以最后一条为准）。
pub fn load_wb_latest(data_dir: &Path) -> HashMap<String, WbTurnRecord> {
    let dir = turn_log_dir(data_dir);
    let mut map: HashMap<String, WbTurnRecord> = HashMap::new();
    for (_month, path) in list_month_files(&dir, "wb") {
        let Ok(f) = fs::File::open(&path) else {
            continue;
        };
        for line in BufReader::new(f).lines().flatten() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(rec) = serde_json::from_str::<WbTurnRecord>(&line) {
                if !rec.rid.is_empty() {
                    map.insert(rec.rid.clone(), rec);
                }
            }
        }
    }
    map
}

#[allow(dead_code)]
fn parse_unified_turn_line(line: &str) -> Option<(UnifiedTurn, Option<String>)> {
    let val = serde_json::from_str::<Value>(line).ok()?;
    let obj = val.as_object()?;
    if obj.contains_key("model_id") && obj.contains_key("source") {
        let turn = serde_json::from_value::<UnifiedTurn>(val).ok()?;
        Some((turn, None))
    } else if obj.contains_key("rid") && obj.contains_key("m") {
        let wb = serde_json::from_value::<WbTurnRecord>(val).ok()?;
        let rid = if wb.rid.is_empty() {
            None
        } else {
            Some(wb.rid.clone())
        };
        Some((UnifiedTurn::from(&wb), rid))
    } else if obj.contains_key("p") && obj.contains_key("m") {
        let ag = serde_json::from_value::<AgTurnRecord>(val).ok()?;
        Some((UnifiedTurn::from(&ag), None))
    } else {
        None
    }
}

/// 兼容读取全部月度日志（`ag_*` / `wb_*` / `unified_*` 及混合行），绝不改写旧文件。
#[allow(dead_code)]
pub fn load_unified_turns(data_dir: &Path, since_ts: Option<f64>) -> Vec<UnifiedTurn> {
    let dir = turn_log_dir(data_dir);
    let mut out = Vec::new();
    let mut wb_by_rid: HashMap<String, UnifiedTurn> = HashMap::new();

    for prefix in ["ag", "wb", "unified"] {
        for (_month, path) in list_month_files(&dir, prefix) {
            let Ok(f) = fs::File::open(&path) else {
                continue;
            };
            for line in BufReader::new(f).lines().flatten() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Some((turn, rid_opt)) = parse_unified_turn_line(&line) {
                    if let Some(rid) = rid_opt {
                        wb_by_rid.insert(rid, turn);
                    } else if since_ts.map(|s| turn.ts >= s).unwrap_or(true) {
                        out.push(turn);
                    }
                }
            }
        }
    }

    for (_rid, turn) in wb_by_rid {
        if since_ts.map(|s| turn.ts >= s).unwrap_or(true) {
            out.push(turn);
        }
    }

    out.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        append_wb_turn(&dir, &w1);
        let w2 = WbTurnRecord { cr: 1.5, ..w1.clone() };
        append_wb_turn(&dir, &w2);
        let latest = load_wb_latest(&dir);
        assert_eq!(latest.len(), 1);
        assert!((latest["req-a"].cr - 1.5).abs() < 1e-9);

        prune_old(&dir);
        assert_eq!(load_ag_turns(&dir, None).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_legacy_and_unified_roundtrip() {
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
        append_ag_turn(&dir, &ag);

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
        };
        let wb2 = WbTurnRecord {
            cr: 1.65,
            st: 2,
            ..wb1.clone()
        };
        append_wb_turn(&dir, &wb1);
        append_wb_turn(&dir, &wb2);

        let u_new = UnifiedTurn {
            ts: now - 10.0,
            source: "workbuddy".to_string(),
            pool: "workbuddy".to_string(),
            session_id: "wb-sess-2".to_string(),
            session_title: "混合日志".to_string(),
            workspace_name: "gemini_quota".to_string(),
            model_id: "claude-sonnet-4".to_string(),
            display_name: "Claude Sonnet 4".to_string(),
            input_tokens: 300,
            cache_read_tokens: 1700,
            output_tokens: 90,
            credits: Some(2.4),
            steps: 3,
            nominal_multiplier: Some(1.0),
        };
        append_unified_turn(&dir, &u_new);

        // 再向同一 unified 文件中混入一条旧格式 AgTurnRecord 行，验证单文件混合行也能无损读取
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
        append_record(&dir, "unified", now - 5.0, &serde_json::to_string(&ag_inline).unwrap());

        let month = month_of_ts(now);
        let ag_before = fs::read_to_string(turn_log_dir(&dir).join(format!("ag_{}.jsonl", month))).unwrap();
        let wb_before = fs::read_to_string(turn_log_dir(&dir).join(format!("wb_{}.jsonl", month))).unwrap();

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

        // since_ts 过滤
        let recent = load_unified_turns(&dir, Some(now - 15.0));
        assert_eq!(recent.len(), 2);

        // 旧文件绝不被改写
        let ag_after = fs::read_to_string(turn_log_dir(&dir).join(format!("ag_{}.jsonl", month))).unwrap();
        let wb_after = fs::read_to_string(turn_log_dir(&dir).join(format!("wb_{}.jsonl", month))).unwrap();
        assert_eq!(ag_before, ag_after);
        assert_eq!(wb_before, wb_after);
        assert_eq!(load_ag_turns(&dir, None).len(), 1);
        assert!((load_wb_latest(&dir)["req-mix-1"].cr - 1.65).abs() < 1e-9);

        let _ = fs::remove_dir_all(&dir);
    }
}
