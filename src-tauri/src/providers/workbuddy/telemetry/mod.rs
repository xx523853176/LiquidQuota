//! WorkBuddy 桌面端本机只读遥测。
//!
//! 读取 `%USERPROFILE%\.workbuddy` 下的：
//! - `projects/*/*.jsonl`：会话事件（模型、请求 ID、事件时间、终态标记）；
//! - `workbuddy.db`（只读）：`sessions`（会话状态）与 `session_usage.credit_json`（按请求记录积分消耗）；
//! - `storage/.../wb-product-config.json`：模型名称与标称积分倍率（`x0.11` 等）。
//!
//! 全部只读、不写回、不读取消息正文；仅汇总请求级积分与模型统计。


mod db;
mod summary;
mod types;
#[cfg(test)]
mod tests;

pub use summary::apply_pricing;
pub use types::{WorkbuddySummary, WorkbuddyTelemetry};

use crate::models::UnifiedTurn;
use crate::turn_log;
use db::{model_key_variants, strip_common_model_prefix};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex as StdMutex;
use std::time::{SystemTime, UNIX_EPOCH};
use types::ModelConfigEntry;

pub(super) fn normalize_thought_level(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") || t.eq_ignore_ascii_case("default") {
        None
    } else {
        Some(t.to_string())
    }
}

pub(super) fn wb_route_tier_info(
    req_model_id: &str,
    req_model_name: &str,
) -> Option<(&'static str, &'static str, f64)> {
    for candidate in [req_model_id.trim(), req_model_name.trim()] {
        if candidate.is_empty() {
            continue;
        }
        if candidate.eq_ignore_ascii_case("deep-model") || candidate == "极致" {
            return Some(("deep-model", "极致", 1.0));
        }
        if candidate.eq_ignore_ascii_case("balanced-model") || candidate == "均衡" {
            return Some(("balanced-model", "均衡", 0.5));
        }
        if candidate.eq_ignore_ascii_case("fast-model") || candidate == "快速" {
            return Some(("fast-model", "快速", 0.15));
        }
    }
    None
}

pub(super) fn is_wb_route_tier(model_id: &str) -> bool {
    let base = base_model_id(model_id);
    wb_route_tier_info(base, base).is_some()
}

pub(super) fn normalize_routed_model_id(raw: &str) -> Option<String> {
    let base = base_model_id(raw).trim();
    if base.is_empty() || is_wb_route_tier(base) {
        return None;
    }
    let low = base.to_ascii_lowercase();
    let stripped = strip_common_model_prefix(&low).unwrap_or(low.as_str()).trim();
    if stripped.is_empty() || is_wb_route_tier(stripped) {
        None
    } else {
        Some(stripped.to_string())
    }
}

pub(super) fn base_model_id(model: &str) -> &str {
    model.split("::").next().unwrap_or(model)
}

pub(super) fn wb_record_sig(
    ts: f64,
    sid: &str,
    model: &str,
    credits: f64,
    pi: u64,
    ch: u64,
    po: u64,
    st: u32,
    rm: &str,
) -> String {
    format!(
        "{}|{}|{}|{:.4}|{}|{}|{}|{}|{}",
        (ts * 1000.0).round() as i64,
        sid,
        model,
        credits,
        pi,
        ch,
        po,
        st,
        rm
    )
}

pub(super) fn load_persisted_wb_state(
    data_dir: &Path,
) -> (
    HashMap<String, String>,
    HashMap<String, Option<f64>>,
    HashMap<String, String>,
) {
    let latest = turn_log::load_wb_latest(data_dir);
    let mut sigs = HashMap::with_capacity(latest.len());
    let mut nominals = HashMap::with_capacity(latest.len());
    let mut models = HashMap::with_capacity(latest.len());
    for (rid, r) in latest {
        sigs.insert(
            rid.clone(),
            wb_record_sig(
                r.ts,
                &r.sid,
                &r.m,
                r.cr,
                r.pi,
                r.ch,
                r.po,
                r.st,
                r.rm.as_deref().unwrap_or(""),
            ),
        );
        nominals.insert(rid.clone(), r.k);
        models.insert(rid, r.m);
    }
    (sigs, nominals, models)
}

pub(super) fn round4(v: f64) -> f64 {
    (v * 10000.0).round() / 10000.0
}

pub(super) fn unix_now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub(super) fn select_recent_window<T: Clone>(
    rows: &[(f64, String, T)],
    today_ymd: &str,
    now_secs: f64,
) -> Vec<T> {
    let today_obs: Vec<T> = rows
        .iter()
        .filter(|(_, y, _)| y == today_ymd)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if today_obs.len() >= 8 {
        return today_obs;
    }
    let w7: Vec<T> = rows
        .iter()
        .filter(|(t, _, _)| *t >= now_secs - 7.0 * 86_400.0)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if w7.len() >= 8 {
        return w7;
    }
    let w30: Vec<T> = rows
        .iter()
        .filter(|(t, _, _)| *t >= now_secs - 30.0 * 86_400.0)
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect();
    if w30.len() >= 8 {
        return w30;
    }
    rows.iter()
        .take(120)
        .map(|(_, _, item)| item.clone())
        .collect()
}

pub(super) fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

pub(super) fn parse_credit_multiplier(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let t = s
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, 'x' | 'X' | '*' | '×'))
        .trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
}


impl WorkbuddyTelemetry {
    pub fn new(data_dir: &Path) -> Self {
        let root = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .map(|p| p.join(".workbuddy"))
            .filter(|p| p.is_dir());
        let (persisted_wb_sigs, persisted_wb_nominals, persisted_wb_models) =
            load_persisted_wb_state(data_dir);
        Self {
            root,
            data_dir: Some(data_dir.to_path_buf()),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            interrupted_sessions: HashMap::new(),
            model_cfg: HashMap::new(),
            model_cfg_aliases: HashMap::new(),
            config_stamps: HashMap::new(),
            last_db_stamp: (0, 0),
            last_wal_stamp: (0, 0),
            has_scanned: false,
            persisted_wb_sigs,
            persisted_wb_nominals,
            persisted_wb_models,
            updated_at: 0.0,
            cached_summary: StdMutex::new(None),
        }
    }

    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        let exists = root.is_dir();
        let data_dir = root.join("_data");
        let (persisted_wb_sigs, persisted_wb_nominals, persisted_wb_models) =
            load_persisted_wb_state(&data_dir);
        Self {
            root: if exists { Some(root) } else { None },
            data_dir: Some(data_dir),
            requests: HashMap::new(),
            file_offsets: HashMap::new(),
            credits: HashMap::new(),
            sessions: Vec::new(),
            session_meta: HashMap::new(),
            interrupted_sessions: HashMap::new(),
            model_cfg: HashMap::new(),
            model_cfg_aliases: HashMap::new(),
            config_stamps: HashMap::new(),
            last_db_stamp: (0, 0),
            last_wal_stamp: (0, 0),
            has_scanned: false,
            persisted_wb_sigs,
            persisted_wb_nominals,
            persisted_wb_models,
            updated_at: 0.0,
            cached_summary: StdMutex::new(None),
        }
    }

    fn lookup_model_cfg(&self, raw_base: &str) -> Option<&ModelConfigEntry> {
        if let Some(cfg) = self.model_cfg.get(raw_base) {
            return Some(cfg);
        }
        let trimmed = raw_base.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(cfg) = self.model_cfg.get(trimmed) {
            return Some(cfg);
        }
        for key in model_key_variants(trimmed) {
            if let Some(cfg) = self.model_cfg_aliases.get(&key) {
                return Some(cfg);
            }
        }
        None
    }

    fn resolve_base_model_meta(&self, base: &str) -> (String, String, Option<f64>) {
        let tier_info = wb_route_tier_info(base, base);
        let cfg = self.lookup_model_cfg(base);
        let base_display = if base.eq_ignore_ascii_case("unknown") {
            "云端同步 (缺明细)".to_string()
        } else {
            tier_info
                .map(|(_, name, _)| name.to_string())
                .or_else(|| cfg.map(|c| c.display_name.clone()))
                .unwrap_or_else(|| base.to_string())
        };
        let nominal_multiplier = cfg
            .and_then(|c| c.nominal_multiplier)
            .or_else(|| tier_info.map(|(_, _, mult)| mult));
        let vendor = if tier_info.is_some() {
            "WorkBuddy 路由".to_string()
        } else {
            cfg.map(|c| c.vendor.clone()).unwrap_or_default()
        };
        (base_display, vendor, nominal_multiplier)
    }

    fn resolve_model_dim(
        &self,
        raw_model: &str,
        req_thought_level: Option<&str>,
        session_thought_level: Option<&str>,
    ) -> (String, String, Option<f64>, String) {
        let base = base_model_id(raw_model);
        let inline_level = raw_model
            .split_once("::")
            .and_then(|(_, lvl)| normalize_thought_level(lvl));
        let level = if is_wb_route_tier(base) {
            None
        } else {
            req_thought_level
                .and_then(normalize_thought_level)
                .or_else(|| session_thought_level.and_then(normalize_thought_level))
                .or(inline_level)
        };
        let (base_display, vendor, nominal_multiplier) = self.resolve_base_model_meta(base);
        if let Some(lvl) = level {
            (
                format!("{base}::{lvl}"),
                format!("{base_display} ({lvl})"),
                nominal_multiplier,
                vendor,
            )
        } else {
            (
                base.to_string(),
                base_display,
                nominal_multiplier,
                vendor,
            )
        }
    }

    fn resolve_model_display(&self, model_key: &str) -> (String, String, Option<f64>) {
        let (base, lvl_opt) = match model_key.split_once("::") {
            Some((b, l)) => (b, normalize_thought_level(l)),
            None => (model_key, None),
        };
        let (base_display, vendor, nominal_multiplier) = self.resolve_base_model_meta(base);
        let display_name = match lvl_opt {
            Some(lvl) => format!("{base_display} ({lvl})"),
            None => base_display,
        };
        (display_name, vendor, nominal_multiplier)
    }

    /// 增量扫描本机文件与数据库。只读、不写回。
    pub fn root_dir(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn scan(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let first_scan = !self.has_scanned;
        let mut changed = first_scan;
        changed |= self.load_product_config(&root);
        changed |= self.scan_jsonl_files(&root);
        changed |= self.load_db(&root);

        if !changed {
            let now_ms = (unix_now_secs() * 1000.0) as i64;
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                if !cached.active_session_ids.is_empty() || cached.latest_status == "working" {
                    let expired = self.requests.iter().any(|(rid, req)| {
                        !req.terminal
                            && !self.credits.contains_key(rid)
                            && req.last_ts_ms > 0
                            && now_ms - req.last_ts_ms >= 25_000
                            && cached
                                .active_session_ids
                                .iter()
                                .any(|s| s == req.session_id.trim())
                    });
                    if expired {
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.persist_wb_records();
            self.updated_at = unix_now_secs();
            if let Ok(mut g) = self.cached_summary.lock() {
                *g = None;
            }
        } else if self.updated_at <= 0.0 {
            self.updated_at = unix_now_secs();
        }
        self.has_scanned = true;
    }

    fn build_session_model_map(&self) -> HashMap<&str, &str> {
        let mut map = HashMap::new();
        for s in &self.sessions {
            let sid = s.id.trim();
            let model = s.model.trim();
            if !sid.is_empty() && !model.is_empty() {
                map.insert(sid, model);
            }
        }
        map
    }

    /// 把已产生积分消耗的请求批量幂等写入 `turns.db`（同请求内容变化时才更新）。
    fn persist_wb_records(&mut self) {
        let Some(data_dir) = self.data_dir.clone() else {
            return;
        };
        let session_model_map = self.build_session_model_map();
        let mut batch: Vec<(String, UnifiedTurn)> = Vec::new();
        let mut next_meta: Vec<(String, String, Option<f64>, String)> = Vec::new();
        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            if ts_ms <= 0 {
                continue;
            }
            let ts = ts_ms as f64 / 1000.0;
            let sid = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let sm = self.session_meta.get(&sid);
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(sid.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let (model, display_name, live_k, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let k = match self.persisted_wb_nominals.get(rid) {
                Some(Some(old_k))
                    if self
                        .persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false) =>
                {
                    Some(*old_k)
                }
                _ => live_k,
            };
            let pi = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let ch = meta.map(|m| m.cache_hit_tokens).unwrap_or(0);
            let po = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let st = meta.map(|m| m.steps).unwrap_or(0);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
            let sig = wb_record_sig(
                ts,
                &sid,
                &model,
                ce.credits,
                pi,
                ch,
                po,
                st,
                routed_model.as_deref().unwrap_or(""),
            );
            if self.persisted_wb_sigs.get(rid).map(|old| old == &sig).unwrap_or(false) {
                continue;
            }
            let hit = ch.min(pi);
            let session_title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();
            batch.push((
                rid.clone(),
                UnifiedTurn {
                    ts,
                    source: "workbuddy".to_string(),
                    pool: "workbuddy".to_string(),
                    session_id: sid,
                    session_title,
                    workspace_name,
                    model_id: model.clone(),
                    display_name,
                    input_tokens: pi.saturating_sub(hit),
                    cache_read_tokens: hit,
                    output_tokens: po,
                    credits: Some(ce.credits),
                    steps: st,
                    nominal_multiplier: k,
                    routed_model,
                },
            ));
            next_meta.push((rid.clone(), sig, k, model));
        }
        if !batch.is_empty() {
            turn_log::upsert_wb_turns_with_ids(&data_dir, &batch);
            for (rid, sig, k, model) in next_meta {
                self.persisted_wb_sigs.insert(rid.clone(), sig);
                self.persisted_wb_nominals.insert(rid.clone(), k);
                self.persisted_wb_models.insert(rid, model);
            }
        }
    }

}
