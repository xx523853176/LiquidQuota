//! 同一池、同一周期中，直接校准优先。混用窗口只提供总消耗方程，不拆造单模型小票。
use super::*;
use crate::pricing::classify_model_pool;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "joint_tests.rs"]
mod tests;

pub(crate) use crate::quota_log::forecast::solver::{fit_period, Estimate, Sample};

#[derive(Default)]
pub(super) struct WindowRates {
    pub base: Option<(f64, String)>,
    pub ids: Vec<String>,
    pub inferred: BTreeMap<String, Estimate>,
}

impl LocalTelemetry {
    pub(crate) fn select_baseline(
        &mut self,
        dir: &std::path::Path,
        pool: &str,
        model: &str,
        epoch: u32,
    ) -> Result<(), String> {
        if !matches!(pool, "ag_gem" | "ag_cg")
            || self.calib.pool_plans.get(pool).map_or(0, |p| p.epoch) != epoch
        {
            return Err("额度池已变化，请刷新".into());
        }
        let ts = now_unix_secs();
        let rates = self.window_rates(pool, false, ts);
        if !rates.ids.iter().any(|m| m == model) {
            return Err("该模型可用样本不足".into());
        }
        let mut next = self.calib.clone();
        let from = next
            .baseline_ids
            .insert(pool.into(), model.into())
            .or_else(|| rates.base.map(|(_, id)| id));
        if from.as_deref() == Some(model) && self.calib.baseline_ids.contains_key(pool) {
            return Ok(());
        }
        next.baseline_history
            .entry(pool.into())
            .or_default()
            .push(BaselineChange {
                ts,
                epoch,
                from,
                to: model.into(),
            });
        crate::config::atomic_write_json(&dir.join("telemetry_calib.json"), &next)?;
        self.calib = next;
        Ok(())
    }

    pub(super) fn add_joint_sample(
        &mut self,
        key: &str,
        ts: f64,
        pct: f64,
        weighted: BTreeMap<String, f64>,
    ) {
        let samples = self.calib.joint_samples.entry(key.into()).or_default();
        samples.retain(|s| s.ts >= ts - FOURTEEN_DAYS_SECS);
        samples.push(Sample { ts, pct, weighted });
        samples.drain(..samples.len().saturating_sub(MAX_RECENT_POOL_SAMPLES));
        if !self.calib.baseline_ids.contains_key(key) {
            let pool = key.strip_suffix("_wk").unwrap_or(key);
            if let Some((_, id)) = self.window_rates(pool, key != pool, ts).base {
                self.calib.baseline_ids.insert(key.into(), id);
            }
        }
    }

    pub(super) fn window_rates(&self, pool: &str, weekly: bool, now: f64) -> WindowRates {
        let key = if weekly {
            format!("{pool}_wk")
        } else {
            pool.to_owned()
        };
        let mut inferred = self
            .calib
            .joint_samples
            .get(&key)
            .map(|rows| fit(rows, now, weekly))
            .unwrap_or_default();
        let ready = if weekly {
            is_weekly_calib_ready
        } else {
            is_calib_ready
        };
        let mut candidates = BTreeMap::new();
        for (id, c) in self
            .active_model_calib_map_for_pool(pool, weekly)
            .into_iter()
            .flatten()
        {
            if classify_model_pool(id) == pool
                && ready(c.samples, c.sum_pct)
                && c.sum_weighted > 0.0
            {
                inferred.remove(id);
                candidates.insert(id.clone(), (true, c.samples, c.sum_weighted / c.sum_pct));
            }
        }
        for (id, e) in &inferred {
            candidates.insert(id.clone(), (false, e.count, e.tpp));
        }
        // 先选直接观测，再看样本数，同分按模型 ID。锁定后即使出现更省的模型也不换基准。
        let chosen = if let Some(id) = self.calib.baseline_ids.get(&key) {
            candidates.get_key_value(id)
        } else {
            candidates
                .iter()
                .max_by_key(|(_, (direct, n, _))| (*direct, *n))
        };
        WindowRates {
            base: chosen.map(|(id, (_, _, tpp))| (*tpp, id.clone())),
            ids: candidates.into_keys().collect(),
            inferred,
        }
    }
}

fn fit(samples: &[Sample], now: f64, weekly: bool) -> BTreeMap<String, Estimate> {
    fit_period(samples, now, FOURTEEN_DAYS_SECS, weekly)
}
