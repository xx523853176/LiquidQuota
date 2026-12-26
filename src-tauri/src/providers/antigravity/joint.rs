//! 同一池、同一周期中，直接校准优先。混用窗口只提供总消耗方程，不拆造单模型小票。
use super::*;
use crate::pricing::classify_model_pool;
use std::collections::BTreeMap;

#[cfg(test)]
#[path = "joint_tests.rs"]
mod tests;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Sample {
    pub(crate) ts: f64,
    pub(crate) pct: f64,
    pub(crate) weighted: BTreeMap<String, f64>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Estimate {
    pub tpp: f64,
    pub count: u32,
    pub latest: f64,
}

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

// 每行 x 是各模型在加权用量中的份额，y 是每百万加权 token 的额度消耗。
// 归一化让短区间和长区间各贡献一条观测，避免一次长会话主导拟合。
struct Row {
    x: Vec<f64>,
    y: f64,
    ts: f64,
}

fn fit(samples: &[Sample], now: f64, weekly: bool) -> BTreeMap<String, Estimate> {
    fit_period(samples, now, FOURTEEN_DAYS_SECS, weekly)
}

pub(crate) fn fit_period(samples: &[Sample], now: f64, span: f64, weekly: bool) -> BTreeMap<String, Estimate> {
    let mut result = BTreeMap::new();
    let recent: Vec<_> = samples
        .iter()
        .filter(|s| {
            (0.0..=span).contains(&(now - s.ts))
                && s.pct > 0.0
                && s.pct.is_finite()
                && !s.weighted.is_empty()
                && s.weighted.values().all(|v| *v > 0.0 && v.is_finite())
        })
        .collect();
    if recent.len() < 8 || !recent.iter().any(|s| s.weighted.len() > 1) {
        return result;
    }
    let mut counts = BTreeMap::new();
    for s in &recent {
        for id in s.weighted.keys() {
            *counts.entry(id).or_insert(0usize) += 1;
        }
    }
    let ids: Vec<_> = counts
        .into_iter()
        .filter(|(_, n)| *n >= 4)
        .map(|(id, _)| id)
        .collect();
    let p = ids.len();
    if !(2..=8).contains(&p) {
        return result;
    }
    // 稀有模型所在区间整体跳过，不能把它的消耗分给其余模型。
    let rows: Vec<_> = recent
        .into_iter()
        .filter(|s| s.weighted.keys().all(|id| ids.contains(&id)))
        .map(|s| {
            let total = s.weighted.values().sum::<f64>();
            Row {
                x: ids
                    .iter()
                    .map(|id| s.weighted.get(*id).copied().unwrap_or_default() / total)
                    .collect(),
                y: s.pct * 1e6 / total,
                ts: s.ts,
            }
        })
        .collect();
    let holdout = (rows.len() / 5).max(2);
    if rows.len() < 2 * p + 2 + holdout
        || !rows
            .iter()
            .any(|r| r.x.iter().filter(|x| **x > 0.0).count() > 1)
    {
        return result;
    }
    let (train, check) = rows.split_at(rows.len() - holdout);
    let Some(initial) = solve(train, p) else {
        return result;
    };
    let Some(rates) = solve(&rows, p) else {
        return result;
    };
    let error =
        |r: &Row| (r.x.iter().zip(&initial).map(|(x, b)| x * b).sum::<f64>() / r.y - 1.0).abs();
    // 只在后段预测误差、拟合残差和参数漂移都可控时展示。周额度粒度较粗。
    let tolerance = if weekly { 0.30 } else { 0.25 };
    if check.iter().map(error).sum::<f64>() / holdout as f64 > tolerance
        || train.iter().map(error).sum::<f64>() / train.len() as f64 > tolerance
        || rates
            .iter()
            .zip(&initial)
            .any(|(a, b)| (a / b - 1.0).abs() > 0.35)
    {
        return result;
    }
    for (i, id) in ids.into_iter().enumerate() {
        let mut used = rows.iter().filter(|r| r.x[i] > 0.0);
        let count = used.clone().count() as u32;
        if count >= 4 && check.iter().any(|r| r.x[i] >= 0.10) {
            result.insert(
                id.clone(),
                Estimate {
                    tpp: 1e6 / rates[i],
                    count,
                    latest: used.next_back().unwrap().ts,
                },
            );
        }
    }
    result
}

// 小规模最小二乘。份额变化太小或列相关时停止，不用正则化猜倍率。
fn solve(rows: &[Row], n: usize) -> Option<Vec<f64>> {
    let mut a = vec![vec![0.0; n + 1]; n];
    for r in rows {
        for (i, row) in a.iter_mut().enumerate() {
            for j in 0..n {
                row[j] += r.x[i] * r.x[j];
            }
            row[n] += r.x[i] * r.y;
        }
    }
    let scale = (0..n).map(|i| a[i][i]).fold(0.0, f64::max);
    for i in 0..n {
        let pivot = a[i][i];
        if pivot < (scale * 0.02).max(0.20) {
            return None;
        }
        for j in i..=n {
            a[i][j] /= pivot;
        }
        for k in 0..n {
            if k == i {
                continue;
            }
            let factor = a[k][i];
            for j in i..=n {
                a[k][j] -= factor * a[i][j];
            }
        }
    }
    a.iter()
        .map(|row| (row[n].is_finite() && row[n] > 0.0).then_some(row[n]))
        .collect()
}
