//! 纯数学拟合与统计工具函数：稳健回归 (Huber IRLS)、中位数、加权等效与统一综合公式。

use serde::{Deserialize, Serialize};

pub const MIN_WEIGHT_SOLVE_SAMPLES: usize = 15;

/// 统一综合倍率/费率公式权重（预留给阶段 2/3 跨源模型拟合）
#[allow(dead_code)]
pub const COMPOSITE_IN_WEIGHT: f64 = 0.99 * 0.05;
#[allow(dead_code)]
pub const COMPOSITE_CACHE_WEIGHT: f64 = 0.99 * 0.95;
#[allow(dead_code)]
pub const COMPOSITE_OUT_WEIGHT: f64 = 0.01;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RawCalibObs {
    pub d_in: f64,
    pub d_cr: f64,
    pub d_out: f64,
    pub d_pct: f64,
}

#[allow(dead_code)]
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
            });
        }
        obs.push(RawCalibObs {
            d_in: 50_000.0,
            d_cr: 100_000.0,
            d_out: 30_000.0,
            d_pct: 6.5,
        });
        obs.push(RawCalibObs {
            d_in: 80_000.0,
            d_cr: 1_200_000.0,
            d_out: 10_000.0,
            d_pct: 5.5,
        });
        let (in_w, cr_w, out_w) = solve_three_weights(&obs).expect("Huber IRLS should solve");
        assert!((in_w - 1.0).abs() < 1e-9);
        assert!((cr_w - 0.1).abs() < 0.05, "cr_w={}", cr_w);
        assert!((out_w - 4.0).abs() < 0.25, "out_w={}", out_w);
    }
}
