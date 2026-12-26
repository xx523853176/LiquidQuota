//! 纯数学拟合与统计工具函数：稳健回归 (Huber IRLS)、中位数、加权等效与统一综合公式。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const MIN_WEIGHT_SOLVE_SAMPLES: usize = 15;
pub const MIN_THREE_RATE_FIT_SAMPLES: usize = 6;

/// 统一综合倍率/费率公式权重（95% 缓存命中 + 5% 未命中，99% 输入 + 1% 输出）
pub const COMPOSITE_IN_WEIGHT: f64 = 0.99 * 0.05;
pub const COMPOSITE_CACHE_WEIGHT: f64 = 0.99 * 0.95;
pub const COMPOSITE_OUT_WEIGHT: f64 = 0.01;
/// 标准 95% 缓存命中、1% 输出配比下，每 1 个真实总 Token 对应的加权等效 Token 数
pub const STANDARD_WEIGHTED_PER_REAL: f64 =
    COMPOSITE_IN_WEIGHT * 1.0 + COMPOSITE_CACHE_WEIGHT * 0.1 + COMPOSITE_OUT_WEIGHT * 4.0;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RawCalibObs {
    pub d_in: f64,
    pub d_cr: f64,
    pub d_out: f64,
    pub d_pct: f64,
    #[serde(default)]
    pub ts: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HoldoutEval {
    pub error: Option<f64>,
    pub tested: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub current: usize,
    pub min_needed: usize,
}

/// 通用时间序留出回测：保留末段 `n = ceil(len / 5).max(2)` 作为测试集，
/// 要求 `len >= n + min_train` 且测试集有效预测覆盖率 >= 80%（至少 2 条）。
pub(crate) fn holdout_eval<T, M, FFit, FErr>(
    rows: &[T],
    min_train: usize,
    fit_fn: FFit,
    err_fn: FErr,
) -> HoldoutEval
where
    FFit: FnOnce(&[T]) -> Option<M>,
    FErr: Fn(&M, &T) -> Option<f64>,
{
    let n = rows.len().div_ceil(5).max(2);
    let min_needed = min_train + 2;
    if rows.len() < n + min_train {
        return HoldoutEval {
            error: None,
            tested: 0,
            current: rows.len(),
            min_needed,
        };
    }
    let (train, test) = rows.split_at(rows.len() - n);
    let Some(model) = fit_fn(train) else {
        return HoldoutEval {
            error: None,
            tested: 0,
            current: rows.len(),
            min_needed,
        };
    };
    let errors: Vec<f64> = test
        .iter()
        .filter_map(|r| err_fn(&model, r).filter(|e| e.is_finite() && *e >= 0.0))
        .collect();
    let count = errors.len();
    let error = (count >= 2 && count * 5 >= test.len() * 4)
        .then(|| errors.iter().sum::<f64>() / count as f64);
    HoldoutEval {
        error,
        tested: count,
        current: rows.len(),
        min_needed,
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ThreeRateFit {
    pub in_per_m: f64,
    pub cache_per_m: f64,
    pub out_per_m: f64,
    pub composite_per_m: f64,
    pub r_squared: f64,
    pub display_r_squared: f64,
    pub sample_count: u32,
    pub confidence: String,
    pub three_rate_reliable: bool,
    pub fit_mode: String,
    #[serde(default)]
    pub holdout_error: Option<f64>,
    #[serde(default)]
    pub holdout_tested: usize,
    #[serde(default)]
    pub holdout_min_samples: usize,
}

pub fn compute_composite_per_m(in_rate: f64, cache_rate: f64, out_rate: f64) -> f64 {
    in_rate * COMPOSITE_IN_WEIGHT
        + cache_rate * COMPOSITE_CACHE_WEIGHT
        + out_rate * COMPOSITE_OUT_WEIGHT
}

pub fn weighted_equiv_tokens(input: u64, cache_read: u64, output: u64) -> f64 {
    input as f64 + cache_read as f64 * 0.1 + output as f64 * 4.0
}

pub fn median_f64(vals: &mut [f64]) -> Option<f64> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = vals.len() / 2;
    if vals.len() % 2 == 1 {
        Some(vals[mid])
    } else {
        Some((vals[mid - 1] + vals[mid]) * 0.5)
    }
}

pub(crate) fn weighted_median_f64(pairs: &[(f64, f64)]) -> Option<f64> {
    let mut valid: Vec<(f64, f64)> = pairs
        .iter()
        .copied()
        .filter(|(v, w)| v.is_finite() && w.is_finite() && *w > 0.0)
        .collect();
    if valid.is_empty() {
        let mut fallback: Vec<f64> = pairs
            .iter()
            .map(|(v, _)| *v)
            .filter(|v| v.is_finite())
            .collect();
        return median_f64(&mut fallback);
    }
    valid.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total_w: f64 = valid.iter().map(|(_, w)| *w).sum();
    if total_w <= 0.0 {
        let mut fallback: Vec<f64> = valid.iter().map(|(v, _)| *v).collect();
        return median_f64(&mut fallback);
    }
    let half = total_w * 0.5;
    let mut acc = 0.0_f64;
    for (v, w) in &valid {
        acc += *w;
        if acc >= half {
            return Some(*v);
        }
    }
    valid.last().map(|(v, _)| *v)
}

pub fn solve_weighted_normal_eq(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
) -> Option<[f64; 3]> {
    let mut a = [[0.0_f64; 3]; 3];
    let mut b = [0.0_f64; 3];
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        for i in 0..3 {
            b[i] += rw * x[i] * y;
            for j in 0..3 {
                a[i][j] += rw * x[i] * x[j];
            }
        }
    }
    let trace_avg = ((a[0][0] + a[1][1] + a[2][2]) / 3.0).max(1e-9);
    for i in 0..3 {
        a[i][i] += (1e-4 * a[i][i]).max(1e-7 * trace_avg);
    }

    let mut m = [
        [a[0][0], a[0][1], a[0][2], b[0]],
        [a[1][0], a[1][1], a[1][2], b[1]],
        [a[2][0], a[2][1], a[2][2], b[2]],
    ];
    for col in 0..3 {
        let mut piv_row = col;
        let mut piv_val = m[col][col].abs();
        for r in (col + 1)..3 {
            if m[r][col].abs() > piv_val {
                piv_val = m[r][col].abs();
                piv_row = r;
            }
        }
        if piv_val < 1e-9 || !piv_val.is_finite() {
            return None;
        }
        if piv_row != col {
            m.swap(col, piv_row);
        }
        let diag = m[col][col];
        for r in (col + 1)..3 {
            let factor = m[r][col] / diag;
            for c in col..4 {
                m[r][c] -= factor * m[col][c];
            }
        }
    }
    let mut w = [0.0_f64; 3];
    for i in (0..3).rev() {
        let mut s = m[i][3];
        for j in (i + 1)..3 {
            s -= m[i][j] * w[j];
        }
        if m[i][i].abs() < 1e-9 {
            return None;
        }
        w[i] = s / m[i][i];
    }
    if w.iter().all(|v| v.is_finite()) {
        Some(w)
    } else {
        None
    }
}

/// 3x3 正规方程 + 3 轮 Huber IRLS 鲁棒回归求解三项权重 (in=1.0, cache_w, out_w)
pub fn solve_three_weights(obs: &[RawCalibObs]) -> Option<(f64, f64, f64)> {
    let samples: Vec<([f64; 3], f64)> = obs
        .iter()
        .filter(|o| o.d_pct.is_finite() && o.d_pct > 0.0)
        .map(|o| {
            (
                [
                    (o.d_in / 1_000_000.0).max(0.0),
                    (o.d_cr / 1_000_000.0).max(0.0),
                    (o.d_out / 1_000_000.0).max(0.0),
                ],
                o.d_pct,
            )
        })
        .collect();
    if samples.len() < MIN_WEIGHT_SOLVE_SAMPLES {
        return None;
    }

    let mut row_weights = vec![1.0_f64; samples.len()];
    let mut w = solve_weighted_normal_eq(&samples, &row_weights)?;

    for _ in 0..3 {
        let residuals: Vec<f64> = samples
            .iter()
            .map(|(x, y)| (w[0] * x[0] + w[1] * x[1] + w[2] * x[2]) - y)
            .collect();
        let mut r_copy = residuals.clone();
        let med_r = median_f64(&mut r_copy).unwrap_or(0.0);
        let mut abs_dev: Vec<f64> = residuals.iter().map(|r| (r - med_r).abs()).collect();
        let mad = median_f64(&mut abs_dev).unwrap_or(0.0);
        let sigma = (1.4826 * mad).max(1e-6);
        let delta = (1.345 * sigma).max(0.35);

        for (rw, &r) in row_weights.iter_mut().zip(residuals.iter()) {
            let ar = r.abs();
            *rw = if ar <= delta { 1.0 } else { delta / ar };
        }
        match solve_weighted_normal_eq(&samples, &row_weights) {
            Some(w_next) if w_next[0] > 1e-6 => w = w_next,
            _ => break,
        }
    }

    if !w.iter().all(|v| v.is_finite()) || w[0] <= 1e-6 {
        return None;
    }
    let cr_w = (w[1].max(0.0) / w[0]).clamp(0.0, 2.0);
    let out_w = (w[2].max(0.0) / w[0]).clamp(0.0, 20.0);
    Some((1.0, cr_w, out_w))
}

fn solve_3x3(a: [[f64; 3]; 3], b: [f64; 3], eps: f64) -> Option<[f64; 3]> {
    let mut m = [
        [a[0][0], a[0][1], a[0][2], b[0]],
        [a[1][0], a[1][1], a[1][2], b[1]],
        [a[2][0], a[2][1], a[2][2], b[2]],
    ];
    for col in 0..3 {
        let mut piv_row = col;
        let mut piv_val = m[col][col].abs();
        for r in (col + 1)..3 {
            if m[r][col].abs() > piv_val {
                piv_val = m[r][col].abs();
                piv_row = r;
            }
        }
        if piv_val < eps || !piv_val.is_finite() {
            return None;
        }
        if piv_row != col {
            m.swap(col, piv_row);
        }
        let diag = m[col][col];
        for r in (col + 1)..3 {
            let factor = m[r][col] / diag;
            for c in col..4 {
                m[r][c] -= factor * m[col][c];
            }
        }
    }
    let mut w = [0.0_f64; 3];
    for i in (0..3).rev() {
        let mut s = m[i][3];
        for j in (i + 1)..3 {
            s -= m[i][j] * w[j];
        }
        if m[i][i].abs() < eps {
            return None;
        }
        w[i] = s / m[i][i];
    }
    if w.iter().all(|v| v.is_finite()) {
        Some(w)
    } else {
        None
    }
}

fn build_xtwx_xtwy(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
) -> ([[f64; 3]; 3], [f64; 3]) {
    let mut a = [[0.0_f64; 3]; 3];
    let mut b = [0.0_f64; 3];
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        for i in 0..3 {
            b[i] += rw * x[i] * y;
            for j in 0..3 {
                a[i][j] += rw * x[i] * x[j];
            }
        }
    }
    (a, b)
}

fn solve_weighted_normal_eq_ridge(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
) -> Option<[f64; 3]> {
    let (mut a, b) = build_xtwx_xtwy(samples, row_weights);
    let trace_avg = ((a[0][0] + a[1][1] + a[2][2]) / 3.0).max(1e-9);
    for i in 0..3 {
        a[i][i] += (1e-6 * a[i][i]).max(1e-9 * trace_avg).max(1e-9);
    }
    solve_3x3(a, b, 1e-12)
}

fn solve_prior_centered_ridge(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
    r0: [f64; 3],
    lambda_ratio: f64,
) -> Option<[f64; 3]> {
    let mut a = [[0.0_f64; 3]; 3];
    let mut b = [0.0_f64; 3];
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        let y_adj = y - (r0[0] * x[0] + r0[1] * x[1] + r0[2] * x[2]);
        for i in 0..3 {
            b[i] += rw * x[i] * y_adj;
            for j in 0..3 {
                a[i][j] += rw * x[i] * x[j];
            }
        }
    }
    let trace_avg = ((a[0][0] + a[1][1] + a[2][2]) / 3.0).max(1e-9);
    let lambda = (lambda_ratio * trace_avg).max(1e-7);
    for i in 0..3 {
        a[i][i] += lambda;
    }
    let dr = solve_3x3(a, b, 1e-12)?;
    let r = [r0[0] + dr[0], r0[1] + dr[1], r0[2] + dr[2]];
    if r.iter().all(|v| v.is_finite()) {
        Some(r)
    } else {
        None
    }
}

fn is_collinear_or_degenerate(samples: &[([f64; 3], f64)], row_weights: &[f64]) -> bool {
    let (a, _) = build_xtwx_xtwy(samples, row_weights);
    let n_act = (0..3).filter(|&i| a[i][i] > 1e-12).count();
    if n_act < 2 {
        return true;
    }
    // 真实会话中最典型的共线场景是未命中输入 (0) 与缓存命中 (1) 比例高度锁定（缓存命中率几乎恒定）
    if a[0][0] > 1e-12 && a[1][1] > 1e-12 {
        let c01 = a[0][1] / (a[0][0] * a[1][1]).sqrt();
        if (1.0 - c01 * c01) < 5e-4 {
            return true;
        }
    }
    false
}

fn sanitize_prior_ratios(prior: Option<(f64, f64, f64)>) -> [f64; 3] {
    if let Some((pi, pc, po)) = prior {
        if pi.is_finite() && pc.is_finite() && po.is_finite() && pi > 0.0 && pc >= 0.0 && po > 0.0 {
            return [pi, pc, po];
        }
    }
    [1.0, 0.1, 4.0]
}

fn compute_prior_center_r0(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
    p: [f64; 3],
) -> Option<[f64; 3]> {
    let mut num = 0.0_f64;
    let mut den = 0.0_f64;
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        let px = p[0] * x[0] + p[1] * x[1] + p[2] * x[2];
        num += rw * y;
        den += rw * px;
    }
    if den <= 1e-18 || !den.is_finite() || !num.is_finite() {
        return None;
    }
    let alpha = num / den;
    if !alpha.is_finite() || alpha <= 0.0 {
        return None;
    }
    Some([alpha * p[0], alpha * p[1], alpha * p[2]])
}

fn is_rate_vec_sane(r: [f64; 3], p: [f64; 3]) -> bool {
    if !r.iter().all(|v| v.is_finite()) || r[0] <= 0.0 || r[1] < 0.0 || r[2] <= 0.0 {
        return false;
    }
    if p[1] <= p[0] && r[1] > r[0] * 1.05 {
        return false;
    }
    if p[2] >= p[0] && r[2] < r[0] * 0.5 {
        return false;
    }
    true
}

fn compute_time_weights(timestamps: &[f64]) -> Vec<f64> {
    let has_pos_ts = timestamps.iter().any(|&ts| ts.is_finite() && ts > 0.0);
    if !has_pos_ts {
        return vec![1.0_f64; timestamps.len()];
    }
    let latest_ts = timestamps
        .iter()
        .copied()
        .filter(|ts| ts.is_finite() && *ts > 0.0)
        .fold(0.0_f64, f64::max);
    timestamps
        .iter()
        .map(|&ts| {
            if ts.is_finite() && ts > 0.0 {
                (-(latest_ts - ts).max(0.0) / (5.0 * 86_400.0)).exp()
            } else {
                0.25
            }
        })
        .collect()
}

fn refresh_huber_weights(
    samples: &[([f64; 3], f64)],
    base_weights: &[f64],
    row_weights: &mut [f64],
    w: [f64; 3],
    y_scale: f64,
) {
    let residuals: Vec<f64> = samples
        .iter()
        .map(|(x, y)| (w[0] * x[0] + w[1] * x[1] + w[2] * x[2]) - y)
        .collect();
    let r_pairs: Vec<(f64, f64)> = residuals
        .iter()
        .copied()
        .zip(base_weights.iter().copied())
        .collect();
    let med_r = weighted_median_f64(&r_pairs).unwrap_or(0.0);
    let abs_dev_pairs: Vec<(f64, f64)> = residuals
        .iter()
        .map(|r| (r - med_r).abs())
        .zip(base_weights.iter().copied())
        .collect();
    let mad = weighted_median_f64(&abs_dev_pairs).unwrap_or(0.0);
    let sigma = (1.4826 * mad).max(1e-6);
    let delta = (1.345 * sigma).max(0.02 * y_scale);
    for ((rw, &bw), &r) in row_weights
        .iter_mut()
        .zip(base_weights.iter())
        .zip(residuals.iter())
    {
        let ar = r.abs();
        let huber_w = if ar <= delta { 1.0 } else { delta / ar };
        *rw = bw * huber_w;
    }
}

fn compute_robust_r_squared(
    samples: &[([f64; 3], f64)],
    row_weights: &[f64],
    w: [f64; 3],
) -> Option<(f64, f64, f64)> {
    let w_sum: f64 = row_weights
        .iter()
        .copied()
        .filter(|rw| rw.is_finite() && *rw > 0.0)
        .sum();
    if w_sum <= 0.0 {
        return None;
    }
    let y_mean: f64 = samples
        .iter()
        .zip(row_weights.iter())
        .filter(|(_, rw)| rw.is_finite() && **rw > 0.0)
        .map(|((_, y), rw)| rw * y)
        .sum::<f64>()
        / w_sum;

    let mut ss_tot = 0.0_f64;
    let mut ss_res = 0.0_f64;
    let mut sum_w_y = 0.0_f64;
    let mut sum_w_abs_err = 0.0_f64;
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        let y_hat = w[0] * x[0] + w[1] * x[1] + w[2] * x[2];
        ss_tot += rw * (y - y_mean).powi(2);
        ss_res += rw * (y - y_hat).powi(2);
        sum_w_y += rw * y.abs();
        sum_w_abs_err += rw * (y - y_hat).abs();
    }
    let classic_r2 = if ss_tot > 1e-12 {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    } else if ss_res <= 1e-9 {
        1.0
    } else {
        0.0
    };
    let wmape_acc = if sum_w_y > 1e-12 {
        (1.0 - sum_w_abs_err / sum_w_y).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((classic_r2, wmape_acc, classic_r2.max(wmape_acc)))
}

fn fit_confidence(r_squared: f64, sample_count: u32) -> String {
    if r_squared >= 0.85 && sample_count >= 15 {
        "high".to_string()
    } else if r_squared >= 0.60 && sample_count >= 6 {
        "medium".to_string()
    } else {
        "low".to_string()
    }
}

/// 当三元自由拟合高度共线（R² < 0.50）时，按官方先验比例对加权总 token 做一维时间加权 Huber IRLS 过原点回归，并映射回标准 95%/1% 综合维度。
pub fn fit_composite_only_with_prior(
    obs: &[RawCalibObs],
    prior_ratios: Option<(f64, f64, f64)>,
) -> Option<ThreeRateFit> {
    let raw_p = sanitize_prior_ratios(prior_ratios);
    let p = [1.0, raw_p[1] / raw_p[0], raw_p[2] / raw_p[0]];

    let filtered: Vec<(f64, f64, f64)> = obs
        .iter()
        .filter(|o| {
            o.d_pct.is_finite()
                && o.d_pct > 0.0
                && o.d_in.is_finite()
                && o.d_cr.is_finite()
                && o.d_out.is_finite()
                && (o.d_in > 0.0 || o.d_cr > 0.0 || o.d_out > 0.0)
        })
        .map(|o| {
            let w_tok = (o.d_in.max(0.0) * p[0]
                + o.d_cr.max(0.0) * p[1]
                + o.d_out.max(0.0) * p[2])
                / 1_000_000.0;
            (w_tok.max(0.0), o.d_pct, o.ts)
        })
        .filter(|(x, _, _)| *x > 0.0 && x.is_finite())
        .collect();
    if filtered.len() < MIN_THREE_RATE_FIT_SAMPLES {
        return None;
    }
    let samples: Vec<(f64, f64)> = filtered.iter().map(|&(x, y, _)| (x, y)).collect();
    let timestamps: Vec<f64> = filtered.iter().map(|&(_, _, ts)| ts).collect();
    let base_weights = compute_time_weights(&timestamps);

    let y_pairs: Vec<(f64, f64)> = samples
        .iter()
        .map(|(_, y)| *y)
        .zip(base_weights.iter().copied())
        .collect();
    let y_scale = weighted_median_f64(&y_pairs).unwrap_or(1.0).max(1e-3);

    let solve_1d = |row_weights: &[f64]| -> Option<f64> {
        let mut num = 0.0_f64;
        let mut den = 0.0_f64;
        for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
            if !rw.is_finite() || rw <= 0.0 {
                continue;
            }
            num += rw * x * y;
            den += rw * x * x;
        }
        if den <= 1e-18 || !den.is_finite() || !num.is_finite() {
            return None;
        }
        let k = (num / den).max(0.0);
        if k.is_finite() { Some(k) } else { None }
    };

    let refresh_1d_weights = |row_weights: &mut [f64], k: f64| {
        let residuals: Vec<f64> = samples.iter().map(|(x, y)| k * x - y).collect();
        let r_pairs: Vec<(f64, f64)> = residuals
            .iter()
            .copied()
            .zip(base_weights.iter().copied())
            .collect();
        let med_r = weighted_median_f64(&r_pairs).unwrap_or(0.0);
        let abs_dev_pairs: Vec<(f64, f64)> = residuals
            .iter()
            .map(|r| (r - med_r).abs())
            .zip(base_weights.iter().copied())
            .collect();
        let mad = weighted_median_f64(&abs_dev_pairs).unwrap_or(0.0);
        let sigma = (1.4826 * mad).max(1e-6);
        let delta = (1.345 * sigma).max(0.02 * y_scale);

        for ((rw, &bw), &r) in row_weights
            .iter_mut()
            .zip(base_weights.iter())
            .zip(residuals.iter())
        {
            let ar = r.abs();
            let huber_w = if ar <= delta { 1.0 } else { delta / ar };
            *rw = bw * huber_w;
        }
    };

    let mut row_weights = base_weights.clone();
    let mut k = solve_1d(&row_weights)?;

    for _ in 0..3 {
        refresh_1d_weights(&mut row_weights, k);
        match solve_1d(&row_weights) {
            Some(k_next) => k = k_next,
            None => break,
        }
    }

    if !k.is_finite() || k <= 0.0 {
        return None;
    }

    refresh_1d_weights(&mut row_weights, k);

    let w_sum: f64 = row_weights
        .iter()
        .copied()
        .filter(|rw| rw.is_finite() && *rw > 0.0)
        .sum();
    if w_sum <= 0.0 {
        return None;
    }
    let y_mean: f64 = samples
        .iter()
        .zip(row_weights.iter())
        .filter(|(_, rw)| rw.is_finite() && **rw > 0.0)
        .map(|((_, y), rw)| rw * y)
        .sum::<f64>()
        / w_sum;

    let mut ss_tot = 0.0_f64;
    let mut ss_res = 0.0_f64;
    let mut sum_w_y = 0.0_f64;
    let mut sum_w_abs_err = 0.0_f64;
    for ((x, y), &rw) in samples.iter().zip(row_weights.iter()) {
        if !rw.is_finite() || rw <= 0.0 {
            continue;
        }
        let y_hat = k * x;
        ss_tot += rw * (y - y_mean).powi(2);
        ss_res += rw * (y - y_hat).powi(2);
        sum_w_y += rw * y.abs();
        sum_w_abs_err += rw * (y - y_hat).abs();
    }
    let classic_r2 = if ss_tot > 1e-12 {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    } else if ss_res <= 1e-9 {
        1.0
    } else {
        0.0
    };
    let wmape_acc = if sum_w_y > 1e-12 {
        (1.0 - sum_w_abs_err / sum_w_y).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let display_r_squared = classic_r2.max(wmape_acc);

    let composite_per_m = compute_composite_per_m(k * p[0], k * p[1], k * p[2]);
    let sample_count = samples.len() as u32;
    let confidence = fit_confidence(display_r_squared, sample_count);

    Some(ThreeRateFit {
        in_per_m: 0.0,
        cache_per_m: 0.0,
        out_per_m: 0.0,
        composite_per_m,
        r_squared: classic_r2,
        display_r_squared,
        sample_count,
        confidence,
        three_rate_reliable: false,
        fit_mode: "composite_only".to_string(),
        holdout_error: None,
        holdout_tested: 0,
        holdout_min_samples: MIN_THREE_RATE_FIT_SAMPLES + 2,
    })
}

/// 兼容默认先验 `(1, 0.1, 4)` 的 `fit_composite_only` 包装（测试入口）。
#[cfg(test)]
pub fn fit_composite_only(obs: &[RawCalibObs]) -> Option<ThreeRateFit> {
    fit_composite_only_with_prior(obs, None)
}

/// 按官方先验比例对极低样本（甚至 1 条冷启动样本）估计标准 95%/1% 综合消耗（每 1M token）。
pub fn estimate_weighted_composite_per_m(
    obs: &[RawCalibObs],
    prior_ratios: Option<(f64, f64, f64)>,
) -> Option<f64> {
    let raw_p = sanitize_prior_ratios(prior_ratios);
    let p = [1.0, raw_p[1] / raw_p[0], raw_p[2] / raw_p[0]];

    let mut sum_d_pct = 0.0_f64;
    let mut sum_w = 0.0_f64;
    for o in obs {
        if !o.d_pct.is_finite()
            || o.d_pct <= 0.0
            || !o.d_in.is_finite()
            || !o.d_cr.is_finite()
            || !o.d_out.is_finite()
        {
            continue;
        }
        let w_j = (o.d_in.max(0.0) * p[0]
            + o.d_cr.max(0.0) * p[1]
            + o.d_out.max(0.0) * p[2])
            / 1_000_000.0;
        if w_j.is_finite() && w_j > 0.0 {
            sum_d_pct += o.d_pct;
            sum_w += w_j;
        }
    }
    if sum_w <= 1e-18 || !sum_w.is_finite() || !sum_d_pct.is_finite() || sum_d_pct <= 0.0 {
        return None;
    }
    let k = sum_d_pct / sum_w;
    if !k.is_finite() || k <= 0.0 {
        return None;
    }
    Some(compute_composite_per_m(k * p[0], k * p[1], k * p[2]))
}

/// Huber IRLS 直接拟合三项单价（每 1M token 的消耗：未命中 / 缓存命中 / 输出）与稳健拟合度。
/// 兼容旧调用（使用默认官方定价比例 `(1.0, 0.1, 4.0)` 作为共线兜底先验）。
#[cfg(test)]
pub fn fit_three_rates(obs: &[RawCalibObs]) -> Option<ThreeRateFit> {
    fit_three_rates_with_prior(obs, None)
}

/// 带官方定价比例先验的 Huber IRLS 三项单价拟合（方法 2）：
/// 1. 自由三元加权岭回归有效且非严重共线时返回 `fit_mode = "three_rate"`；
/// 2. 共线/负值/倒挂/经典 R² 偏低时，以官方比例先验中心 `r0` 进行收缩岭回归（或回退 `r0`），
///    返回 `fit_mode = "prior_ratio"`（`three_rate_reliable = true`），并取 `classic_r2.max(wmape_acc)` 修复台阶量化失真。
pub fn fit_three_rates_with_prior(
    obs: &[RawCalibObs],
    prior_ratios: Option<(f64, f64, f64)>,
) -> Option<ThreeRateFit> {
    let mut fit = fit_three_rates_with_prior_inner(obs, prior_ratios)?;
    let valid_obs: Vec<RawCalibObs> = obs
        .iter()
        .filter(|o| {
            o.d_pct.is_finite()
                && o.d_pct > 0.0
                && o.d_in.is_finite()
                && o.d_cr.is_finite()
                && o.d_out.is_finite()
                && (o.d_in > 0.0 || o.d_cr > 0.0 || o.d_out > 0.0)
        })
        .cloned()
        .collect();
    let eval = holdout_eval(
        &valid_obs,
        MIN_THREE_RATE_FIT_SAMPLES,
        |train| fit_three_rates_with_prior_inner(train, prior_ratios),
        |model, o| {
            if !model.three_rate_reliable || o.d_pct <= 1e-9 {
                return None;
            }
            let pred = (o.d_in * model.in_per_m
                + o.d_cr * model.cache_per_m
                + o.d_out * model.out_per_m)
                / 1_000_000.0;
            (pred.is_finite() && pred >= 0.0).then(|| (pred - o.d_pct).abs() / o.d_pct)
        },
    );
    fit.holdout_error = eval.error;
    fit.holdout_tested = eval.tested;
    fit.holdout_min_samples = eval.min_needed;
    Some(fit)
}

fn fit_three_rates_with_prior_inner(
    obs: &[RawCalibObs],
    prior_ratios: Option<(f64, f64, f64)>,
) -> Option<ThreeRateFit> {
    let valid_obs: Vec<&RawCalibObs> = obs
        .iter()
        .filter(|o| {
            o.d_pct.is_finite()
                && o.d_pct > 0.0
                && o.d_in.is_finite()
                && o.d_cr.is_finite()
                && o.d_out.is_finite()
                && (o.d_in > 0.0 || o.d_cr > 0.0 || o.d_out > 0.0)
        })
        .collect();
    if valid_obs.len() < MIN_THREE_RATE_FIT_SAMPLES {
        return None;
    }
    let samples: Vec<([f64; 3], f64)> = valid_obs
        .iter()
        .map(|o| {
            (
                [
                    (o.d_in / 1_000_000.0).max(0.0),
                    (o.d_cr / 1_000_000.0).max(0.0),
                    (o.d_out / 1_000_000.0).max(0.0),
                ],
                o.d_pct,
            )
        })
        .collect();
    let timestamps: Vec<f64> = valid_obs.iter().map(|o| o.ts).collect();
    let base_weights = compute_time_weights(&timestamps);

    let sample_count = samples.len() as u32;
    let y_pairs: Vec<(f64, f64)> = samples
        .iter()
        .map(|(_, y)| *y)
        .zip(base_weights.iter().copied())
        .collect();
    let y_scale = weighted_median_f64(&y_pairs).unwrap_or(1.0).max(1e-3);

    // 1) 尝试自由三元 Huber IRLS（含 tau=5d 连续时间衰减先验权重）
    let mut free_weights = base_weights.clone();
    if let Some(mut w) = solve_weighted_normal_eq_ridge(&samples, &free_weights) {
        for _ in 0..3 {
            refresh_huber_weights(&samples, &base_weights, &mut free_weights, w, y_scale);
            match solve_weighted_normal_eq_ridge(&samples, &free_weights) {
                Some(w_next) => w = w_next,
                None => break,
            }
        }
        let (a_mat, _) = build_xtwx_xtwy(&samples, &free_weights);
        let non_neg = w[0] >= -1e-9 && w[1] >= -1e-9 && w[2] >= -1e-9;
        let w_clamped = [w[0].max(0.0), w[1].max(0.0), w[2].max(0.0)];
        let not_inverted = !(w_clamped[0] > 0.0 && w_clamped[1] > w_clamped[0] * 1.05);
        let active_ok = (a_mat[0][0] <= 1e-12 || w_clamped[0] > 1e-6)
            && (a_mat[2][2] <= 1e-12 || w_clamped[2] > 1e-6);
        if non_neg
            && not_inverted
            && active_ok
            && !is_collinear_or_degenerate(&samples, &free_weights)
        {
            refresh_huber_weights(&samples, &base_weights, &mut free_weights, w_clamped, y_scale);
            if let Some((classic_r2, _wmape_acc, robust_r2)) =
                compute_robust_r_squared(&samples, &free_weights, w_clamped)
            {
                if classic_r2 >= 0.50 {
                    let composite_per_m =
                        compute_composite_per_m(w_clamped[0], w_clamped[1], w_clamped[2]);
                    let confidence = fit_confidence(robust_r2, sample_count);
                    return Some(ThreeRateFit {
                        in_per_m: w_clamped[0],
                        cache_per_m: w_clamped[1],
                        out_per_m: w_clamped[2],
                        composite_per_m,
                        r_squared: classic_r2,
                        display_r_squared: robust_r2,
                        sample_count,
                        confidence,
                        three_rate_reliable: true,
                        fit_mode: "three_rate".to_string(),
                        holdout_error: None,
                        holdout_tested: 0,
                        holdout_min_samples: MIN_THREE_RATE_FIT_SAMPLES + 2,
                    });
                }
            }
        }
    }

    // 2) 方法 2：官方比例先验中心岭回归 (X^T W X + λI) Δr = X^T W (y - X r0)
    let p = sanitize_prior_ratios(prior_ratios);
    let mut prior_weights = base_weights.clone();
    let mut r0 = match compute_prior_center_r0(&samples, &prior_weights, p) {
        Some(v) => v,
        None => return fit_composite_only_with_prior(obs, prior_ratios),
    };
    let mut r = r0;
    for _ in 0..3 {
        if let Some(r0_next) = compute_prior_center_r0(&samples, &prior_weights, p) {
            r0 = r0_next;
        }
        r = solve_prior_centered_ridge(&samples, &prior_weights, r0, 0.08)
            .filter(|cand| is_rate_vec_sane(*cand, p))
            .unwrap_or(r0);
        refresh_huber_weights(&samples, &base_weights, &mut prior_weights, r, y_scale);
    }
    if !is_rate_vec_sane(r, p) {
        r = r0;
    }
    refresh_huber_weights(&samples, &base_weights, &mut prior_weights, r, y_scale);
    let Some((classic_r2, _wmape_acc, display_r_squared)) =
        compute_robust_r_squared(&samples, &prior_weights, r)
    else {
        return fit_composite_only_with_prior(obs, prior_ratios);
    };

    let composite_per_m = compute_composite_per_m(r[0], r[1], r[2]);
    let confidence = fit_confidence(display_r_squared, sample_count);

    Some(ThreeRateFit {
        in_per_m: r[0],
        cache_per_m: r[1],
        out_per_m: r[2],
        composite_per_m,
        r_squared: classic_r2,
        display_r_squared,
        sample_count,
        confidence,
        three_rate_reliable: true,
        fit_mode: "prior_ratio".to_string(),
        holdout_error: None,
        holdout_tested: 0,
        holdout_min_samples: MIN_THREE_RATE_FIT_SAMPLES + 2,
    })
}

/// 估计同一未重置区间内 7d/5h 容量倍率 K = Δpct_5h / Δpct_7d ≈ Cap_7d / Cap_5h。
pub fn estimate_weekly_ratio_k(pairs: &[(f64, f64)]) -> Option<(f64, u32)> {
    let mut valid: Vec<(f64, f64, f64)> = pairs
        .iter()
        .filter_map(|&(d5, d7)| {
            if !d5.is_finite() || !d7.is_finite() || d5 <= 0.0 || d7 <= 0.0 {
                return None;
            }
            let ratio = d5 / d7;
            if (1.0..=50.0).contains(&ratio) {
                Some((d5, d7, ratio))
            } else {
                None
            }
        })
        .collect();
    if valid.is_empty() {
        return None;
    }
    let valid_count = valid.len() as u32;
    valid.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));
    let slice = if valid.len() >= 4 {
        let trim = ((valid.len() as f64) * 0.15).floor().max(1.0) as usize;
        if trim * 2 < valid.len() {
            &valid[trim..(valid.len() - trim)]
        } else {
            &valid[..]
        }
    } else {
        &valid[..]
    };
    let sum_d5: f64 = slice.iter().map(|(d5, _, _)| *d5).sum();
    let sum_d7: f64 = slice.iter().map(|(_, d7, _)| *d7).sum();
    if sum_d7 <= 0.0 {
        return None;
    }
    let k = (sum_d5 / sum_d7).clamp(1.0, 50.0);
    Some((k, valid_count))
}

/// 基于综合每 1M 积分消耗与标称倍率，用中位数锚定 WB 全池等效 1.0x 基准，并计算各模型实测倍率与偏离度。
/// 支持逐轮快照归一化输入（`is_already_normalized = true` 时直接以归一化基准单价 `norm_comp_i` 参与基准求解，
/// 避免模型在历史上调整官方倍率后跨期混算产生偏移）。
/// 硬门槛：至少有 3 个高/中可信度（`r_squared >= 0.60 && sample_count >= 6`）且带有效标称倍率的模型时才计算；
/// 不足 3 个达标模型时返回 `(None, empty)`，避免误导性假偏差。
pub fn compute_wb_empirical_multipliers_normalized(
    items: &[(String, f64, Option<f64>, f64, u32, bool)],
) -> (Option<f64>, HashMap<String, (f64, Option<f64>)>) {
    let valid: Vec<(&str, f64, Option<f64>, f64, u32, bool)> = items
        .iter()
        .filter(|(_, comp, _, _, _, _)| comp.is_finite() && *comp > 0.0)
        .map(|(id, comp, nom, r2, cnt, norm_flag)| {
            (id.as_str(), *comp, *nom, *r2, *cnt, *norm_flag)
        })
        .collect();
    if valid.is_empty() {
        return (None, HashMap::new());
    }

    let mut norm_vals: Vec<f64> = valid
        .iter()
        .filter_map(|(_, comp_or_norm, nom, r2, cnt, is_norm)| {
            if !r2.is_finite() || *r2 < 0.60 || *cnt < 6 {
                return None;
            }
            if *is_norm {
                Some(*comp_or_norm)
            } else {
                nom.filter(|n| n.is_finite() && *n > 0.0)
                    .map(|n| comp_or_norm / n)
            }
        })
        .collect();

    if norm_vals.len() < 3 {
        return (None, HashMap::new());
    }

    let Some(s_base) = median_f64(&mut norm_vals).filter(|s| s.is_finite() && *s > 0.0) else {
        return (None, HashMap::new());
    };
    let mut out = HashMap::with_capacity(valid.len());
    for (id, comp_or_norm, display_nom, r2, cnt, is_norm) in valid {
        if !r2.is_finite() || r2 < 0.60 || cnt < 6 {
            continue;
        }
        if is_norm {
            let ratio = comp_or_norm / s_base;
            let dev_pct = Some((ratio - 1.0) * 100.0);
            let est_mult = match display_nom {
                Some(n) if n.is_finite() && n > 0.0 => ratio * n,
                _ => comp_or_norm / s_base,
            };
            out.insert(id.to_string(), (est_mult, dev_pct));
        } else {
            let est_mult = comp_or_norm / s_base;
            let dev_pct = display_nom
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|nom| (est_mult / nom - 1.0) * 100.0);
            out.insert(id.to_string(), (est_mult, dev_pct));
        }
    }
    (Some(s_base), out)
}

/// 兼容旧调用的 WB 实测倍率计算接口（按未归一化综合消耗 + 标称倍率计算）。
#[cfg(test)]
pub fn compute_wb_empirical_multipliers(
    items: &[(String, f64, Option<f64>, f64, u32)],
) -> (Option<f64>, HashMap<String, (f64, Option<f64>)>) {
    let wrapped: Vec<(String, f64, Option<f64>, f64, u32, bool)> = items
        .iter()
        .map(|(id, comp, nom, r2, cnt)| (id.clone(), *comp, *nom, *r2, *cnt, false))
        .collect();
    compute_wb_empirical_multipliers_normalized(&wrapped)
}

/// 基于实测倍率偏离度计算全池 k 稳健离散度（1.4826 * MAD / median * 100%）。
/// 至少有 3 个带有效 `dev_pct` 的模型时返回 `Some(pct)`，否则返回 `None`。
pub fn compute_wb_k_dispersion_pct(
    mult_map: &HashMap<String, (f64, Option<f64>)>,
) -> Option<f64> {
    let mut ratios: Vec<f64> = mult_map
        .values()
        .filter_map(|(_, dev_opt)| {
            let dev = (*dev_opt)?;
            if !dev.is_finite() {
                return None;
            }
            let r = 1.0 + dev / 100.0;
            if r.is_finite() && r > 0.0 {
                Some(r)
            } else {
                None
            }
        })
        .collect();
    if ratios.len() < 3 {
        return None;
    }
    let med = median_f64(&mut ratios).filter(|m| m.is_finite() && *m > 0.0)?;
    let mut abs_dev: Vec<f64> = ratios.iter().map(|r| (r - med).abs()).collect();
    let mad = median_f64(&mut abs_dev).filter(|m| m.is_finite())?;
    Some((1.4826 * mad / med * 100.0).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_median_and_composite_per_m() {
        assert_eq!(median_f64(&mut []), None);
        assert_eq!(median_f64(&mut [3.0, 1.0, 2.0]), Some(2.0));
        assert_eq!(median_f64(&mut [4.0, 1.0, 3.0, 2.0]), Some(2.5));

        let eq = weighted_equiv_tokens(1_000, 5_000, 500);
        assert!((eq - (1_000.0 + 500.0 + 2_000.0)).abs() < 1e-9);

        let comp = compute_composite_per_m(2.0, 0.2, 10.0);
        let expected = 2.0 * (0.99 * 0.05) + 0.2 * (0.99 * 0.95) + 10.0 * 0.01;
        assert!((comp - expected).abs() < 1e-9);
    }

    #[test]
    fn test_solve_three_weights_huber_irls() {
        let mut obs = Vec::new();
        for i in 0..16 {
            let d_in = (100_000 + (i % 4) * 50_000) as f64;
            let d_cr = (500_000 + ((i * 3) % 5) * 200_000) as f64;
            let d_out = (20_000 + ((i * 2) % 3) * 15_000) as f64;
            let d_pct = (d_in * 1.0 + d_cr * 0.1 + d_out * 4.0) / 100_000.0;
            obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: 0.0,
            });
        }
        obs.push(RawCalibObs {
            d_in: 50_000.0,
            d_cr: 100_000.0,
            d_out: 30_000.0,
            d_pct: 6.5,
            ts: 0.0,
        });
        obs.push(RawCalibObs {
            d_in: 80_000.0,
            d_cr: 1_200_000.0,
            d_out: 10_000.0,
            d_pct: 5.5,
            ts: 0.0,
        });
        let (in_w, cr_w, out_w) = solve_three_weights(&obs).expect("Huber IRLS should solve");
        assert!((in_w - 1.0).abs() < 1e-9);
        assert!((cr_w - 0.1).abs() < 0.05, "cr_w={}", cr_w);
        assert!((out_w - 4.0).abs() < 0.25, "out_w={}", out_w);
    }

    #[test]
    fn test_fit_three_rates_direct_and_singular_ridge() {
        // 1) 10 条带混合输入/缓存/输出的样本 + 1 条异常点 -> 验证三项单价、95%/1% 综合消耗、R²、confidence
        let mut obs = Vec::new();
        for i in 0..16 {
            let d_in = (40_000 + (i % 4) * 30_000) as f64;
            let d_cr = (400_000 + ((i * 3) % 5) * 150_000) as f64;
            let d_out = (10_000 + ((i * 2) % 3) * 12_000) as f64;
            let d_pct = (d_in * 2.0 + d_cr * 0.2 + d_out * 10.0) / 1_000_000.0;
            obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: 0.0,
            });
        }
        // 1 条离群污染（真实值约 0.22，注入 ~7x 离群值 1.50）
        obs.push(RawCalibObs {
            d_in: 50_000.0,
            d_cr: 100_000.0,
            d_out: 10_000.0,
            d_pct: 1.5,
            ts: 0.0,
        });
        let fit = fit_three_rates(&obs).expect("fit_three_rates should solve");
        assert!((fit.in_per_m - 2.0).abs() < 0.15, "in_per_m={}", fit.in_per_m);
        assert!(
            (fit.cache_per_m - 0.2).abs() < 0.03,
            "cache_per_m={}",
            fit.cache_per_m
        );
        assert!(
            (fit.out_per_m - 10.0).abs() < 0.6,
            "out_per_m={}",
            fit.out_per_m
        );
        let expected_comp = compute_composite_per_m(fit.in_per_m, fit.cache_per_m, fit.out_per_m);
        assert!((fit.composite_per_m - expected_comp).abs() < 1e-9);
        assert!(fit.r_squared >= 0.85, "r2={}", fit.r_squared);
        assert_eq!(fit.sample_count, 17);
        assert_eq!(fit.confidence, "high");
        assert!(fit.three_rate_reliable);
        assert_eq!(fit.fit_mode, "three_rate");

        // 2) 全零缓存列（奇异矩阵）+ 6 条样本 -> 岭正则 1e-9 稳健收敛且结果为 medium/low
        let obs_zero_cr: Vec<RawCalibObs> = (0..6)
            .map(|i| {
                let d_in = (100_000 + i * 50_000) as f64;
                let d_out = (20_000 + (i % 3) * 10_000) as f64;
                let d_pct = (d_in * 3.0 + d_out * 15.0) / 1_000_000.0;
                RawCalibObs {
                    d_in,
                    d_cr: 0.0,
                    d_out,
                    d_pct,
                    ts: 0.0,
                }
            })
            .collect();
        let fit_zero = fit_three_rates(&obs_zero_cr).expect("singular ridge should converge");
        assert!((fit_zero.in_per_m - 3.0).abs() < 0.1, "in={}", fit_zero.in_per_m);
        assert!(fit_zero.cache_per_m >= 0.0 && fit_zero.cache_per_m < 1e-3);
        assert!((fit_zero.out_per_m - 15.0).abs() < 0.5, "out={}", fit_zero.out_per_m);
        assert_eq!(fit_zero.confidence, "medium");
        assert!(fit_zero.three_rate_reliable);
        assert_eq!(fit_zero.fit_mode, "three_rate");
    }

    #[test]
    fn test_fit_composite_only_collinear_degradation() {
        // 1) 直接调用 fit_composite_only：严格比例共线样本 + 1 条离群值
        let mut obs = Vec::new();
        for i in 1..=8 {
            let total = (i * 100_000) as f64;
            obs.push(RawCalibObs {
                d_in: total * 0.05,
                d_cr: total * 0.94,
                d_out: total * 0.01,
                d_pct: (total / 1_000_000.0) * 2.5,
                ts: 0.0,
            });
        }
        // 注入离群点
        obs.push(RawCalibObs {
            d_in: 10_000.0,
            d_cr: 180_000.0,
            d_out: 10_000.0,
            d_pct: 5.0,
            ts: 0.0,
        });
        let comp_fit = fit_composite_only(&obs).expect("fit_composite_only should solve");
        assert!(!comp_fit.three_rate_reliable);
        assert_eq!(comp_fit.fit_mode, "composite_only");
        assert!((comp_fit.composite_per_m - 2.5).abs() < 0.05, "k={}", comp_fit.composite_per_m);
        assert!(comp_fit.r_squared >= 0.80, "r2={}", comp_fit.r_squared);

        // 2) 当三元特征高度共线 / 固定步长量化时，方法 2 先验中心岭回归平滑回退为 prior_ratio（输出正三项且拟合度不为 0）
        let mut collinear_obs = Vec::new();
        for i in 1..=12 {
            let total = (i * 100_000) as f64;
            let d_in = total * 0.04;
            let d_cr = total * 0.95;
            let d_out = total * 0.01;
            let d_pct = (d_in * 3.0 + d_cr * 0.3 + d_out * 15.0) / 1_000_000.0;
            collinear_obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: 0.0,
            });
        }
        let prior_fit = fit_three_rates_with_prior(&collinear_obs, Some((3.0, 0.3, 15.0)))
            .expect("method 2 should solve collinear samples");
        assert!(prior_fit.three_rate_reliable);
        assert_eq!(prior_fit.fit_mode, "prior_ratio");
        assert!((prior_fit.in_per_m - 3.0).abs() < 0.1, "in={}", prior_fit.in_per_m);
        assert!((prior_fit.cache_per_m - 0.3).abs() < 0.02, "cache={}", prior_fit.cache_per_m);
        assert!((prior_fit.out_per_m - 15.0).abs() < 0.5, "out={}", prior_fit.out_per_m);
        assert!(prior_fit.r_squared >= 0.95, "r2={}", prior_fit.r_squared);

        // 3) 60 个整数台阶量化样本（经典 R² 被台阶击穿为 0），r_squared 严格守门、display_r_squared 稳健展示
        let step_obs: Vec<RawCalibObs> = (0..60)
            .map(|i| {
                let d_in = 80_000.0 + ((i % 3) as f64) * 10_000.0;
                let d_cr = 1_600_000.0 + ((i % 3) as f64) * 200_000.0;
                let d_out = 18_000.0 + ((i % 3) as f64) * 2_000.0;
                RawCalibObs {
                    d_in,
                    d_cr,
                    d_out,
                    d_pct: 1.0,
                    ts: 0.0,
                }
            })
            .collect();
        let step_fit = fit_three_rates_with_prior(&step_obs, Some((3.0, 0.3, 15.0)))
            .expect("integer-step quantized samples should solve");
        assert!(step_fit.three_rate_reliable);
        assert_eq!(step_fit.fit_mode, "prior_ratio");
        assert!(step_fit.in_per_m > 0.0 && step_fit.cache_per_m >= 0.0 && step_fit.out_per_m > 0.0);
        assert!(step_fit.r_squared < 0.60, "strict classic_r2={}", step_fit.r_squared);
        assert!(step_fit.display_r_squared >= 0.80, "step display_r2={}", step_fit.display_r_squared);

        // 4) 0%-cache 冷启动样本 + 自定义先验 (200.0, 10.0, 1000.0)：
        //    fit_composite_only_with_prior 与 1-turn estimate_weighted_composite_per_m 均应精准输出 compute_composite_per_m(200.0, 10.0, 1000.0)
        let custom_prior = Some((200.0, 10.0, 1000.0));
        let expected_std_comp = compute_composite_per_m(200.0, 10.0, 1000.0);
        let cold_obs: Vec<RawCalibObs> = (1..=6)
            .map(|i| {
                let d_in = (i * 100_000) as f64;
                let d_out = (i * 10_000) as f64;
                RawCalibObs {
                    d_in,
                    d_cr: 0.0,
                    d_out,
                    d_pct: (d_in * 200.0 + d_out * 1000.0) / 1_000_000.0,
                    ts: 0.0,
                }
            })
            .collect();
        let cold_fit = fit_composite_only_with_prior(&cold_obs, custom_prior)
            .expect("0%-cache cold-start fit_composite_only_with_prior should solve");
        assert!(
            (cold_fit.composite_per_m - expected_std_comp).abs() < 1e-9,
            "expected {}, got {}",
            expected_std_comp,
            cold_fit.composite_per_m
        );
        let one_turn_est = estimate_weighted_composite_per_m(&cold_obs[..1], custom_prior)
            .expect("1-turn estimate_weighted_composite_per_m should solve");
        assert!(
            (one_turn_est - expected_std_comp).abs() < 1e-9,
            "expected {}, got {}",
            expected_std_comp,
            one_turn_est
        );
    }

    #[test]
    fn test_weekly_ratio_k_and_wb_empirical_multipliers() {
        let pairs = vec![
            (5.0, 0.5),
            (10.0, 1.0),
            (8.0, 0.8),
            (6.0, 0.6),
            (12.0, 1.2),
            (30.0, 0.7), // 离群 ~42.8x，修剪后应剔除
        ];
        let (k, cnt) = estimate_weekly_ratio_k(&pairs).expect("ratio k");
        assert_eq!(cnt, 6);
        assert!((k - 10.0).abs() < 0.1, "k={k}");

        // 无 1.0x 模型（只有 x0.11 / x0.50 / x2.00），其中 x0.50 实测偏高 +30%，另混入低 R² 与低样本模型
        let items = vec![
            ("flash".to_string(), 0.22, Some(0.11), 0.92, 12), // k_i = 2.0
            ("mid".to_string(), 1.30, Some(0.50), 0.88, 10),   // k_i = 2.6 (+30%)
            ("pro".to_string(), 4.00, Some(2.00), 0.75, 6),    // k_i = 2.0
            ("noisy".to_string(), 5.00, Some(1.00), 0.42, 12), // 低 R²，不应输出 est_mult
            ("few".to_string(), 2.00, Some(1.00), 0.95, 4),    // 样本不足，不应输出 est_mult
        ];
        let (base_opt, mults) = compute_wb_empirical_multipliers(&items);
        let base = base_opt.expect("median base");
        assert!((base - 2.0).abs() < 1e-9, "base={base}");
        assert!((mults["flash"].0 - 0.11).abs() < 1e-9);
        assert!(mults["flash"].1.unwrap().abs() < 1e-9);
        assert!((mults["mid"].0 - 0.65).abs() < 1e-9);
        assert!((mults["mid"].1.unwrap() - 30.0).abs() < 1e-6);
        assert!((mults["pro"].0 - 2.00).abs() < 1e-9);
        assert!(mults["pro"].1.unwrap().abs() < 1e-9);
        assert!(!mults.contains_key("noisy"));
        assert!(!mults.contains_key("few"));

        // 不足 3 个达标模型（仅 2 个高可信 + 1 个样本不足/低 R²）-> 返回 (None, empty)，不输出假偏离
        let insufficient = vec![
            ("a".to_string(), 0.22, Some(0.11), 0.95, 10),
            ("b".to_string(), 1.80, Some(0.50), 0.80, 8),
            ("c".to_string(), 2.00, Some(1.00), 0.55, 10), // r_squared < 0.60
            ("d".to_string(), 2.00, Some(1.00), 0.95, 5),  // sample_count < 6
        ];
        let (base_insuff, mults_insuff) = compute_wb_empirical_multipliers(&insufficient);
        assert!(base_insuff.is_none());
        assert!(mults_insuff.is_empty());
    }

    #[test]
    fn test_fit_three_rates_tau_5d_decay_and_legacy_ts_zero_compat() {
        let now = 1_750_000_000.0_f64;
        let old_ts = now - 15.0 * 86_400.0;

        // 15 天前旧样本按低单价 (1.0, 0.1, 4.0) 构造，当日新样本按高单价 (3.0, 0.3, 15.0) 构造
        let mut mixed_obs = Vec::new();
        for i in 0..8 {
            let d_in = (60_000 + (i % 4) * 30_000) as f64;
            let d_cr = (300_000 + ((i * 3) % 5) * 150_000) as f64;
            let d_out = (10_000 + ((i * 2) % 3) * 10_000) as f64;
            let d_pct_old = (d_in * 1.0 + d_cr * 0.1 + d_out * 4.0) / 1_000_000.0;
            mixed_obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct: d_pct_old,
                ts: old_ts + (i as f64) * 60.0,
            });
        }
        for i in 0..8 {
            let d_in = (60_000 + (i % 4) * 30_000) as f64;
            let d_cr = (300_000 + ((i * 3) % 5) * 150_000) as f64;
            let d_out = (10_000 + ((i * 2) % 3) * 10_000) as f64;
            let d_pct_new = (d_in * 3.0 + d_cr * 0.3 + d_out * 15.0) / 1_000_000.0;
            mixed_obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct: d_pct_new,
                ts: now - 300.0 + (i as f64) * 30.0,
            });
        }
        let mixed_fit = fit_three_rates_with_prior(&mixed_obs, Some((1.0, 0.1, 5.0)))
            .expect("mixed ts fit should succeed");
        // tau=5d 下 15 天前权重仅 exp(-3)≈0.0498，拟合结果应显著偏向当日新单价 (3.0 / 0.3 / 15.0)
        assert!(
            mixed_fit.in_per_m > 2.6 && mixed_fit.in_per_m < 3.2,
            "in_per_m={}",
            mixed_fit.in_per_m
        );
        assert!(
            mixed_fit.out_per_m > 12.5 && mixed_fit.out_per_m < 16.0,
            "out_per_m={}",
            mixed_fit.out_per_m
        );

        // 全 ts = 0.0 旧 JSON 兼容：全部 tw = 1.0，可正常反序列化并拟合
        let legacy_json = r#"{"d_in":100000,"d_cr":500000,"d_out":20000,"d_pct":0.35}"#;
        let parsed: RawCalibObs = serde_json::from_str(legacy_json).expect("legacy json deser");
        assert_eq!(parsed.ts, 0.0);

        let legacy_obs: Vec<RawCalibObs> = (0..8)
            .map(|i| {
                let d_in = (60_000 + (i % 4) * 30_000) as f64;
                let d_cr = (300_000 + ((i * 3) % 5) * 150_000) as f64;
                let d_out = (10_000 + ((i * 2) % 3) * 10_000) as f64;
                let d_pct = (d_in * 2.0 + d_cr * 0.2 + d_out * 8.0) / 1_000_000.0;
                RawCalibObs {
                    d_in,
                    d_cr,
                    d_out,
                    d_pct,
                    ts: 0.0,
                }
            })
            .collect();
        let legacy_fit = fit_three_rates_with_prior(&legacy_obs, Some((1.0, 0.1, 4.0)))
            .expect("legacy ts=0 fit should succeed");
        assert!((legacy_fit.in_per_m - 2.0).abs() < 0.05, "in={}", legacy_fit.in_per_m);
        assert!((legacy_fit.out_per_m - 8.0).abs() < 0.2, "out={}", legacy_fit.out_per_m);
    }

    #[test]
    fn test_weighted_median_and_long_absence_huber() {
        let pairs = vec![(1.0, 0.001), (1.0, 0.001), (1.0, 0.001), (10.0, 1.0)];
        let wm = weighted_median_f64(&pairs).unwrap();
        assert!((wm - 10.0).abs() < 1e-9, "wm={}", wm);

        // 100 天前 20 条旧费率样本 (1.0/0.1/4.0)，今天刚产生 6 条 3 倍费率新样本 (3.0/0.3/12.0)
        // 验证加权 MAD 不会被老样本锁死而误杀新样本
        let now = 1_750_000_000.0;
        let mut obs = Vec::new();
        for i in 0..20 {
            let d_in = (50_000 + (i % 5) * 20_000) as f64;
            let d_cr = (200_000 + ((i * 2) % 5) * 100_000) as f64;
            let d_out = (10_000 + (i % 3) * 8_000) as f64;
            let d_pct = (d_in * 1.0 + d_cr * 0.1 + d_out * 4.0) / 1_000_000.0;
            obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: now - 100.0 * 86_400.0 + (i as f64) * 60.0,
            });
        }
        for i in 0..6 {
            let d_in = (50_000 + (i % 4) * 25_000) as f64;
            let d_cr = (200_000 + ((i * 3) % 5) * 120_000) as f64;
            let d_out = (10_000 + (i % 3) * 10_000) as f64;
            let d_pct = (d_in * 3.0 + d_cr * 0.3 + d_out * 12.0) / 1_000_000.0;
            obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: now - 600.0 + (i as f64) * 60.0,
            });
        }
        let fit = fit_three_rates_with_prior(&obs, Some((1.0, 0.1, 4.0))).expect("fit");
        assert!(fit.in_per_m > 2.5, "new rate should dominate: in={}", fit.in_per_m);
        assert!(fit.out_per_m > 10.0, "new rate should dominate: out={}", fit.out_per_m);
        assert_eq!(fit.holdout_min_samples, MIN_THREE_RATE_FIT_SAMPLES + 2);
    }

    #[test]
    fn test_holdout_eval_thresholds_and_coverage() {
        let short = [1.0, 2.0, 3.0, 4.0];
        let res_short = holdout_eval(&short, 3, |_| Some(1.0), |_, x| Some(*x));
        assert!(res_short.error.is_none());
        assert_eq!(res_short.tested, 0);
        assert_eq!(res_short.current, 4);
        assert_eq!(res_short.min_needed, 5);

        // 5 项，测试集 2 项，仅 1 项有效 (<80%) => error 为 None
        let partial = [1.0, 1.0, 1.0, 0.2, f64::NAN];
        let res_cov = holdout_eval(&partial, 3, |_| Some(1.0), |_, x| (!x.is_nan()).then_some(*x));
        assert!(res_cov.error.is_none());
        assert_eq!(res_cov.tested, 1);

        // 10 项，测试集 2 项，全部有效 => 计算平均误差
        let full = [0.0; 10];
        let res_ok = holdout_eval(&full, 3, |_| Some(0.1), |m, _| Some(*m));
        assert_eq!(res_ok.tested, 2);
        assert!((res_ok.error.unwrap() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn test_fit_three_rates_computes_holdout_without_recursion() {
        let mut obs = Vec::new();
        for i in 0..12 {
            let d_in = (100_000 + (i % 5) * 40_000) as f64;
            let d_cr = (300_000 + ((i * 2) % 7) * 150_000) as f64;
            let d_out = (10_000 + (i % 4) * 15_000) as f64;
            let d_pct = (d_in * 2.0 + d_cr * 0.2 + d_out * 10.0) / 1_000_000.0;
            obs.push(RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: 1_750_000_000.0 + (i as f64) * 60.0,
            });
        }
        let fit = fit_three_rates_with_prior(&obs, Some((2.0, 0.2, 10.0))).expect("fit");
        assert_eq!(fit.holdout_min_samples, 8);
        assert!(fit.holdout_tested >= 2);
        assert!(fit.holdout_error.expect("holdout error") < 0.05);
    }
}
