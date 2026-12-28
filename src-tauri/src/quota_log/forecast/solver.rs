//! 纯数学拟合、容量估计与费用回测工具，无任何提供商或 IO 依赖。
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub(crate) struct PoolCapSample {
    pub ts: f64,
    pub date_ymd: String,
    pub delta_pct: f64,
    pub delta_usd: f64,
    pub delta_weighted: f64,
    /// 该样本采集时所处套餐（如 PRO / ULTRA）；旧数据为空
    pub plan: String,
}

// 每行 x 是各模型在加权用量中的份额，y 是每百万加权 token 的额度消耗。
// 归一化让短区间和长区间各贡献一条观测，避免一次长会话主导拟合。
struct Row {
    x: Vec<f64>,
    y: f64,
    ts: f64,
}

pub(crate) fn fit_period(
    samples: &[Sample],
    now: f64,
    span: f64,
    weekly: bool,
) -> BTreeMap<String, Estimate> {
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

/// Same currency estimator for direct AGY and Codex observations. A fractional
/// step is accepted only after two independent, clean sub-unit increments.
pub(crate) fn assess_fees(rows: &[&PoolCapSample]) -> serde_json::Value {
    let n = rows.len();
    let fine = rows
        .iter()
        .filter(|s| (s.delta_pct - s.delta_pct.round()).abs() > 1e-5)
        .count()
        >= 2;
    let tick = if fine { 0.1 } else { 1. };
    let points = rows.iter().map(|s| s.delta_pct).sum::<f64>();
    let steps = (points / tick + 1e-6).floor() as usize;
    let mut result = json!({"count":n,"steps":steps,"tick":tick,"level":"采集中"});
    if n < 2 || steps < 2 || rows.iter().any(|s| s.delta_pct <= 0. || s.delta_usd <= 0.) {
        return result;
    }
    let mut unit = rows
        .iter()
        .map(|s| s.delta_usd / s.delta_pct)
        .collect::<Vec<_>>();
    unit.sort_by(f64::total_cmp);
    if n == 2 && unit[1] > unit[0] * 2. {
        result["level"] = json!("样本分歧大");
        return result;
    }
    let mut level = if n >= 3 && steps >= 5 && unit[n * 3 / 4] <= unit[n / 4] * 2. {
        "可参考"
    } else {
        "初估"
    };
    if n >= 5 {
        let split = n - n.div_ceil(5).max(2);
        let Some(train) = trimmed_capacity(&rows[..split]).1 else {
            return result;
        };
        let error = rows[split..]
            .iter()
            .map(|s| (100. * s.delta_usd / train / s.delta_pct - 1.).abs())
            .sum::<f64>()
            / (n - split) as f64;
        result["error"] = json!(error);
        if error > 0.35 {
            result["level"] = json!("回测偏差大");
            return result;
        }
        if error <= 0.20 && steps >= 10 {
            level = "已验证"
        }
        if n >= 10 && steps >= 20 && error <= 0.10 && rows[n - 1].ts - rows[0].ts >= 18000. {
            level = "稳定"
        }
    }
    result["level"] = json!(level);
    result["usd"] = json!(trimmed_capacity(rows).1);
    result
}

pub(crate) fn estimate_trimmed_pool_cap(
    samples: &[&PoolCapSample],
    _is_weekly: bool,
) -> (Option<f64>, Option<f64>) {
    let sum_pct: f64 = samples.iter().map(|s| s.delta_pct).sum();
    if samples.len() < 3 || sum_pct < 2.0 {
        return (None, None);
    }
    trimmed_capacity(samples)
}

fn trimmed_capacity(samples: &[&PoolCapSample]) -> (Option<f64>, Option<f64>) {
    let use_usd_rank = samples.iter().all(|s| s.delta_usd > 0.0);
    let latest_ts = samples.iter().map(|s| s.ts).fold(0.0_f64, f64::max);
    let tau_days = 5.0_f64;
    let sample_weight = |s: &PoolCapSample| -> f64 {
        let age_days = ((latest_ts - s.ts).max(0.0)) / 86_400.0;
        (-age_days / tau_days).exp()
    };
    let trimmed_refs: Vec<&PoolCapSample> = if samples.len() >= 4 {
        let mut scored: Vec<(f64, &PoolCapSample, f64)> = samples
            .iter()
            .map(|&s| {
                let metric = if use_usd_rank {
                    (s.delta_usd / s.delta_pct) * 100.0
                } else {
                    (s.delta_weighted / s.delta_pct) * 100.0
                };
                (metric, s, sample_weight(s))
            })
            .collect();
        scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total_w: f64 = scored.iter().map(|(_, _, w)| *w).sum();
        if total_w > 0.0 {
            let trim_w = total_w * 0.15;
            let mut left = 0usize;
            let mut acc_left = 0.0_f64;
            while left < scored.len() && acc_left + scored[left].2 <= trim_w {
                acc_left += scored[left].2;
                left += 1;
            }
            let mut right = scored.len();
            let mut acc_right = 0.0_f64;
            while right > left && acc_right + scored[right - 1].2 <= trim_w {
                acc_right += scored[right - 1].2;
                right -= 1;
            }
            let slice = if left < right {
                &scored[left..right]
            } else {
                &scored[..]
            };
            slice.iter().map(|(_, s, _)| *s).collect()
        } else {
            samples.to_vec()
        }
    } else {
        samples.to_vec()
    };

    let latest_ts = trimmed_refs.iter().map(|s| s.ts).fold(0.0_f64, f64::max);
    let mut w_pct = 0.0_f64;
    let mut w_usd = 0.0_f64;
    let mut w_tok = 0.0_f64;
    for s in &trimmed_refs {
        let age_days = ((latest_ts - s.ts).max(0.0)) / 86_400.0;
        let w = (-age_days / tau_days).exp();
        w_pct += w * s.delta_pct;
        w_usd += w * s.delta_usd;
        w_tok += w * s.delta_weighted;
    }
    let est_tok = if w_pct > 0.0 && w_tok > 0.0 {
        Some((w_tok / w_pct) * 100.0)
    } else {
        None
    };
    let est_usd = if w_pct > 0.0 && w_usd > 0.0 {
        Some((w_usd / w_pct) * 100.0)
    } else {
        None
    };
    (est_tok, est_usd)
}
