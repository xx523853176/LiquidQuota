use super::*;
use crate::analytics::{estimate_weekly_ratio_k, median_f64, weighted_equiv_tokens};
use crate::config::atomic_write_json;
use crate::pricing::{
    classify_model_pool, estimate_event_usd_with_pricing, model_rates_with_pricing,
};
use std::collections::BTreeMap;
use std::path::Path;
/// Same currency estimator for direct AGY and Codex observations. A fractional
/// step is accepted only after two independent, clean sub-unit increments.
pub(crate) fn assess_fees(rows: &[&PoolCapSample]) -> serde_json::Value {
    use serde_json::json;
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

fn fuse_5h_7d_cap(
    self_val: Option<f64>,
    val_5h: Option<f64>,
    k: f64,
    n_7d_samples: u32,
) -> Option<f64> {
    let v5 = val_5h.filter(|&v| v > 0.0)?;
    let derived = v5 * k;
    let w_self = (n_7d_samples as f64) / (n_7d_samples as f64 + 8.0);
    Some(match self_val {
        Some(sv) if sv > 0.0 => w_self * sv + (1.0 - w_self) * derived,
        _ => derived,
    })
}

fn merge_model_calib_entry(dst: &mut ModelCalibEntry, src: ModelCalibEntry) {
    dst.sum_weighted += src.sum_weighted;
    dst.sum_usd += src.sum_usd;
    dst.sum_pct += src.sum_pct;
    dst.sum_pct_usd += src.sum_pct_usd;
    dst.samples = dst.samples.saturating_add(src.samples);
    if !src.raw_obs.is_empty() {
        dst.raw_obs.extend(src.raw_obs);
        if dst.raw_obs.len() > MAX_RAW_OBS_PER_MODEL {
            let excess = dst.raw_obs.len() - MAX_RAW_OBS_PER_MODEL;
            dst.raw_obs.drain(0..excess);
        }
    }
}

impl super::LocalTelemetry {
    pub(super) fn backfill_initial_pool_plans(&mut self, data_dir: &Path) {
        let candidates: Vec<(String, String)> = self
            .calib
            .pool_plans
            .iter()
            .filter(|(_, ep)| ep.epoch <= 1 && ep.history.is_empty() && !ep.plan.trim().is_empty())
            .map(|(pool, ep)| (pool.clone(), ep.plan.trim().to_ascii_uppercase()))
            .collect();
        for (pool, norm_plan) in candidates {
            self.backfill_empty_plan_for_pool(data_dir, &pool, &norm_plan);
        }
    }

    /// 首个纪元内把空 `plan` 的样本与日容量点无条件回填为当前套餐，并累加合并同日同池同套餐记录后同时落盘。
    pub(super) fn backfill_empty_plan_for_pool(
        &mut self,
        data_dir: &Path,
        event_pool: &str,
        norm_plan: &str,
    ) -> bool {
        let norm_plan = norm_plan.trim().to_ascii_uppercase();
        if norm_plan.is_empty() {
            return false;
        }
        let is_first_epoch = self
            .calib
            .pool_plans
            .get(event_pool)
            .map_or(true, |ep| ep.epoch <= 1 && ep.history.is_empty());
        if !is_first_epoch {
            return false;
        }

        let wk_pool = format!("{event_pool}_wk");
        let mut changed = false;

        for key in [event_pool, wk_pool.as_str()] {
            if let Some(samples) = self.calib.recent_samples.get_mut(key) {
                for sample in samples.iter_mut() {
                    if sample.plan.trim().is_empty() {
                        sample.plan = norm_plan.clone();
                        changed = true;
                    }
                }
            }
        }

        let mut merged_caps: Vec<DailyPoolCap> =
            Vec::with_capacity(self.history.daily_pool_caps.len());
        let mut target_idx: HashMap<(String, String, String), usize> = HashMap::new();
        for mut cap in self.history.daily_pool_caps.drain(..) {
            if cap.pool == event_pool || cap.pool == wk_pool {
                if cap.plan.trim().is_empty() {
                    cap.plan = norm_plan.clone();
                    changed = true;
                }
                let norm_cap_plan = cap.plan.trim().to_ascii_uppercase();
                let key = (cap.date_ymd.clone(), cap.pool.clone(), norm_cap_plan);
                if let Some(&idx) = target_idx.get(&key) {
                    let dst = &mut merged_caps[idx];
                    dst.sum_weighted += cap.sum_weighted;
                    dst.sum_usd += cap.sum_usd;
                    dst.sum_pct += cap.sum_pct;
                    dst.samples = dst.samples.saturating_add(cap.samples);
                    changed = true;
                } else {
                    let idx = merged_caps.len();
                    target_idx.insert(key, idx);
                    merged_caps.push(cap);
                }
            } else {
                merged_caps.push(cap);
            }
        }
        self.history.daily_pool_caps = merged_caps;

        // 将属于该池的旧无套餐单模型校准平滑迁移到 plan_models[norm_plan] / plan_weekly_models[norm_plan]
        let legacy_5h_keys: Vec<String> = self
            .calib
            .models
            .keys()
            .filter(|mid| classify_model_pool(mid) == event_pool)
            .cloned()
            .collect();
        for mid in legacy_5h_keys {
            if let Some(src) = self.calib.models.remove(&mid) {
                let dst = self
                    .calib
                    .plan_models
                    .entry(norm_plan.clone())
                    .or_default()
                    .entry(mid)
                    .or_default();
                merge_model_calib_entry(dst, src);
                changed = true;
            }
        }
        let legacy_wk_keys: Vec<String> = self
            .calib
            .weekly_models
            .keys()
            .filter(|mid| classify_model_pool(mid) == event_pool)
            .cloned()
            .collect();
        for mid in legacy_wk_keys {
            if let Some(src) = self.calib.weekly_models.remove(&mid) {
                let dst = self
                    .calib
                    .plan_weekly_models
                    .entry(norm_plan.clone())
                    .or_default()
                    .entry(mid)
                    .or_default();
                merge_model_calib_entry(dst, src);
                changed = true;
            }
        }

        if changed {
            let _ = atomic_write_json(&data_dir.join("telemetry_calib.json"), &self.calib);
            let _ = atomic_write_json(&data_dir.join("telemetry_history.json"), &self.history);
        }
        changed
    }

    pub(super) fn update_ratio_window_state(&mut self, base_pool: &str, now_ts: f64) {
        let wk_pool = format!("{base_pool}_wk");
        let Some(a5) = self.calib.pool_anchors.get(base_pool).cloned() else {
            return;
        };
        let Some(a7) = self.calib.pool_anchors.get(&wk_pool).cloned() else {
            return;
        };
        let r5 = a5.reset_ts;
        let r7 = a7.reset_ts;
        let reset_diff = |a: Option<f64>, b: Option<f64>| -> bool {
            match (a, b) {
                (Some(x), Some(y)) => (x - y).abs() > 120.0,
                _ => false,
            }
        };
        let Some((start_5h, start_7d, anc_r5, anc_r7)) =
            self.calib.ratio_window_anchors.get(base_pool).copied()
        else {
            self.calib
                .ratio_window_anchors
                .insert(base_pool.to_string(), (a5.pct, a7.pct, r5, r7));
            return;
        };
        let crossed_prev_reset = matches!(anc_r5, Some(x) if now_ts > x + 120.0)
            || matches!(anc_r7, Some(x) if now_ts > x + 120.0);
        if reset_diff(anc_r5, r5)
            || reset_diff(anc_r7, r7)
            || crossed_prev_reset
            || a5.pct < start_5h - 2.0
            || a7.pct < start_7d - 2.0
        {
            self.calib
                .ratio_window_anchors
                .insert(base_pool.to_string(), (a5.pct, a7.pct, r5, r7));
            return;
        }
        let merged_r5 = r5.or(anc_r5);
        let merged_r7 = r7.or(anc_r7);
        if merged_r5 != anc_r5 || merged_r7 != anc_r7 {
            self.calib.ratio_window_anchors.insert(
                base_pool.to_string(),
                (start_5h, start_7d, merged_r5, merged_r7),
            );
        }
        let cum_5h = a5.pct - start_5h;
        let cum_7d = a7.pct - start_7d;
        if cum_5h >= 15.0 && cum_7d > 0.0 && (1.0..=50.0).contains(&(cum_5h / cum_7d)) {
            let wlist = self
                .calib
                .ratio_window_samples
                .entry(base_pool.to_string())
                .or_default();
            let same_window = wlist.last().map_or(false, |&(p5, p7, pts)| {
                let mono = cum_5h >= p5 - 1e-6 && cum_7d >= p7 - 1e-6;
                let within_5h = (now_ts - pts).abs() <= 18_120.0;
                let same_reset = match merged_r5 {
                    Some(rv) => pts >= rv - 18_060.0,
                    None => true,
                };
                mono && within_5h && same_reset
            });
            if same_window {
                if let Some(last) = wlist.last_mut() {
                    *last = (cum_5h, cum_7d, now_ts);
                }
            } else {
                wlist.push((cum_5h, cum_7d, now_ts));
                if wlist.len() > 60 {
                    let excess = wlist.len() - 60;
                    wlist.drain(0..excess);
                }
            }
        }
    }

    #[cfg(test)]
    pub fn record_quota_observation(
        &mut self,
        data_dir: &Path,
        obs_pool: &str,
        new_pct: f64,
        reset_ts: Option<f64>,
        now_ts: f64,
    ) -> bool {
        self.record_quota_observation_with_plan(data_dir, obs_pool, new_pct, reset_ts, now_ts, "")
    }

    pub fn record_quota_observation_with_plan(
        &mut self,
        data_dir: &Path,
        obs_pool: &str,
        new_pct: f64,
        reset_ts: Option<f64>,
        now_ts: f64,
        plan: &str,
    ) -> bool {
        if !new_pct.is_finite() || !now_ts.is_finite() {
            return false;
        }
        let new_pct = new_pct.clamp(0.0, 100.0);
        let save_calib = |calib: &TelemetryCalib| {
            let _ = atomic_write_json(&data_dir.join("telemetry_calib.json"), calib);
        };

        let base_pool = obs_pool.strip_suffix("_wk").unwrap_or(obs_pool);
        let norm_plan = plan.trim().to_ascii_uppercase();
        if !norm_plan.is_empty() {
            let existing = self
                .calib
                .pool_plans
                .get(base_pool)
                .cloned()
                .unwrap_or_default();
            if existing.plan.trim().is_empty() {
                self.calib.pool_plans.insert(
                    base_pool.to_string(),
                    PoolPlanEpoch {
                        plan: norm_plan.clone(),
                        epoch: existing.epoch.max(1),
                        since_ts: if existing.since_ts > 0.0 {
                            existing.since_ts
                        } else {
                            now_ts
                        },
                        history: existing.history,
                    },
                );
                // 升级前落盘的历史样本与日容量点没有套餐标签：首次识别到套餐时立即回填并落盘，
                // 避免后续 delta_pct / dt 提前返回导致档案或迁移未持久化。
                if !self.backfill_empty_plan_for_pool(data_dir, base_pool, &norm_plan) {
                    save_calib(&self.calib);
                }
            } else if existing.plan.trim().eq_ignore_ascii_case(&norm_plan) {
                self.backfill_empty_plan_for_pool(data_dir, base_pool, &norm_plan);
            } else {
                let epoch = existing.epoch.saturating_add(1).max(2);
                let mut history = existing.history.clone();
                history.push(PlanChangePoint {
                    ts: now_ts,
                    plan: norm_plan.clone(),
                });
                if history.len() > 24 {
                    let cut = history.len() - 24;
                    history.drain(0..cut);
                }
                self.calib.pool_plans.insert(
                    base_pool.to_string(),
                    PoolPlanEpoch {
                        plan: norm_plan,
                        epoch,
                        since_ts: now_ts,
                        history,
                    },
                );
                // 历史单模型数据按套餐保留，联合样本与基准只属于当前纪元。
                for key in [base_pool.to_string(), format!("{base_pool}_wk")] {
                    self.calib.pool_anchors.remove(&key);
                    self.calib.joint_samples.remove(&key);
                    self.calib.baseline_ids.remove(&key);
                    self.calib.recent_samples.remove(&key);
                    self.calib.price_models.remove(&key);
                }
                self.calib.ratio_5h_7d_samples.remove(base_pool);
                self.calib.ratio_window_anchors.remove(base_pool);
                self.calib.ratio_window_samples.remove(base_pool);
            }
        }
        let active_plan = self
            .calib
            .pool_plans
            .get(base_pool)
            .map(|e| e.plan.clone())
            .unwrap_or_default();

        let Some(prev) = self.calib.pool_anchors.get(obs_pool).cloned() else {
            self.calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts,
                    cold_anchor: true,
                },
            );
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        };

        if now_ts <= prev.ts {
            return false;
        }
        use crate::quota_log::events::{compare, Change};
        let change = compare(prev.pct, new_pct, prev.reset_ts, reset_ts, now_ts);
        if matches!(
            change,
            Change::Reset | Change::Moved(_) | Change::Recovery(_)
        ) {
            // A partial recovery can stay above the original ratio start. Cut
            // that span too, or it can be counted in a later 5h/7d ratio.
            self.calib.ratio_window_anchors.remove(base_pool);
            self.calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts,
                    cold_anchor: true,
                },
            );
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        }
        if new_pct < prev.pct && change == Change::Hold {
            if prev.reset_ts.is_none() && reset_ts.is_some() {
                if let Some(a) = self.calib.pool_anchors.get_mut(obs_pool) {
                    a.reset_ts = reset_ts;
                    save_calib(&self.calib);
                }
            }
            return false;
        }

        let merged_reset_ts = reset_ts.or(prev.reset_ts);
        let advance_anchor = |calib: &mut TelemetryCalib| {
            calib.pool_anchors.insert(
                obs_pool.to_string(),
                PoolObsAnchor {
                    pct: new_pct,
                    ts: now_ts,
                    reset_ts: merged_reset_ts,
                    cold_anchor: false,
                },
            );
        };

        // 额度耗尽（>=99.9%，可能开启了 AI 积分超额）：更新锚点后停止该周期后续容量样本累计
        if new_pct >= 99.9 {
            if prev.pct < 99.9
                || (prev.reset_ts.is_none() && reset_ts.is_some())
                || prev.cold_anchor
            {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        }

        let is_weekly = obs_pool.ends_with("_wk");
        let min_delta_pct = if is_weekly { 0.3 } else { 0.5 };
        let dt = now_ts - prev.ts;
        let delta_pct = new_pct - prev.pct;
        if delta_pct < min_delta_pct {
            if prev.reset_ts.is_none() && reset_ts.is_some() {
                if let Some(a) = self.calib.pool_anchors.get_mut(obs_pool) {
                    a.reset_ts = reset_ts;
                    save_calib(&self.calib);
                }
            }
            return false;
        }
        if dt < 5.0 {
            return false;
        }

        if prev.cold_anchor && delta_pct >= 0.9 && (delta_pct - delta_pct.round()).abs() < 0.05 {
            advance_anchor(&mut self.calib);
            self.update_ratio_window_state(base_pool, now_ts);
            save_calib(&self.calib);
            return false;
        }

        let event_pool = obs_pool.strip_suffix("_wk").unwrap_or(obs_pool);

        let mut per_model = std::collections::BTreeMap::<String, f64>::new();
        let mut total_weighted = 0.0_f64;
        let mut sum_usd = 0.0_f64;
        let mut sum_in = 0.0_f64;
        let mut sum_cr = 0.0_f64;
        let mut sum_out = 0.0_f64;

        for ev in &self.events {
            if ev.pool == event_pool && ev.ts > prev.ts && ev.ts <= now_ts {
                let w =
                    weighted_equiv_tokens(ev.input_tokens, ev.cache_read_tokens, ev.output_tokens);
                let usd = estimate_event_usd_with_pricing(
                    self.pricing.at(ev.ts),
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                total_weighted += w;
                sum_usd += usd;
                sum_in += ev.input_tokens as f64;
                sum_cr += ev.cache_read_tokens as f64;
                sum_out += ev.output_tokens as f64;
                if w > 0.0 {
                    *per_model.entry(ev.model.clone()).or_default() += w;
                }
            }
        }

        if per_model.is_empty() || (total_weighted <= 1_000.0 && sum_usd <= 0.0005) {
            if delta_pct >= 1.0 {
                advance_anchor(&mut self.calib);
                save_calib(&self.calib);
            }
            return false;
        }
        let attributable = per_model.keys().all(|id| {
            !matches!(
                id.trim().to_ascii_lowercase().as_str(),
                "" | "unknown" | "n/a" | "unknown_model" | "unknown-model"
            ) && classify_model_pool(id) == event_pool
        });
        let pure_model = per_model
            .keys()
            .next()
            .filter(|_| attributable && per_model.len() == 1)
            .cloned();

        let price_since = per_model
            .keys()
            .map(|id| self.pricing.model_since(id, now_ts))
            .fold(0., f64::max);
        self.calib
            .price_models
            .entry(obs_pool.into())
            .or_default()
            .extend(per_model.keys().cloned());
        if price_since > prev.ts {
            // No defensible split of the quota delta across different prices.
            advance_anchor(&mut self.calib);
            save_calib(&self.calib);
            return false;
        }
        let est_usd = (sum_usd / delta_pct) * 100.0;
        let est_tok = (total_weighted / delta_pct) * 100.0;

        if is_weekly {
            let caps_5h = self.build_pool_caps_map(false);
            if let Some(cap_5h) = caps_5h.get(event_pool) {
                if let Some(cap_5h_usd) = cap_5h.est_capacity_usd.filter(|&v| v > 0.0) {
                    if est_usd > 0.0 && est_usd < cap_5h_usd * 0.8 {
                        if delta_pct >= 1.0 {
                            advance_anchor(&mut self.calib);
                            save_calib(&self.calib);
                        }
                        return false;
                    }
                } else if let Some(cap_5h_tok) = cap_5h.est_capacity_tokens.filter(|&v| v > 0.0) {
                    if est_tok > 0.0 && est_tok < cap_5h_tok * 0.8 {
                        if delta_pct >= 1.0 {
                            advance_anchor(&mut self.calib);
                            save_calib(&self.calib);
                        }
                        return false;
                    }
                }
            }
        }

        if let Some(existing) = self.calib.recent_samples.get(obs_pool) {
            if existing.len() >= 3 {
                let mut usd_vals: Vec<f64> = existing
                    .iter()
                    .filter(|s| s.ts >= price_since && s.delta_pct > 0.0 && s.delta_usd > 0.0)
                    .map(|s| (s.delta_usd / s.delta_pct) * 100.0)
                    .collect();
                if usd_vals.len() >= 3 && est_usd > 0.0 {
                    if let Some(med) = median_f64(&mut usd_vals) {
                        if med > 0.0 && (est_usd > med * 3.5 || est_usd < med / 3.5) {
                            if delta_pct >= 1.0 {
                                advance_anchor(&mut self.calib);
                                save_calib(&self.calib);
                            }
                            return false;
                        }
                    }
                } else {
                    let mut tok_vals: Vec<f64> = existing
                        .iter()
                        .filter(|s| s.delta_pct > 0.0 && s.delta_weighted > 0.0)
                        .map(|s| (s.delta_weighted / s.delta_pct) * 100.0)
                        .collect();
                    if tok_vals.len() >= 3 && est_tok > 0.0 {
                        if let Some(med) = median_f64(&mut tok_vals) {
                            if med > 0.0 && (est_tok > med * 3.5 || est_tok < med / 3.5) {
                                if delta_pct >= 1.0 {
                                    advance_anchor(&mut self.calib);
                                    save_calib(&self.calib);
                                }
                                return false;
                            }
                        }
                    }
                }
            }
        }

        advance_anchor(&mut self.calib);
        self.update_ratio_window_state(base_pool, now_ts);

        if let Some(model) = pure_model {
            let entry = if !active_plan.is_empty() {
                let plan_bucket = if is_weekly {
                    &mut self.calib.plan_weekly_models
                } else {
                    &mut self.calib.plan_models
                };
                plan_bucket
                    .entry(active_plan.clone())
                    .or_default()
                    .entry(model)
                    .or_default()
            } else {
                let target_map = if is_weekly {
                    &mut self.calib.weekly_models
                } else {
                    &mut self.calib.models
                };
                target_map.entry(model).or_default()
            };
            entry.sum_weighted += total_weighted;
            entry.sum_usd += sum_usd;
            entry.sum_pct += delta_pct;
            if sum_usd > 0.0 {
                entry.sum_pct_usd += delta_pct;
            }
            entry.samples = entry.samples.saturating_add(1);
            entry.raw_obs.push(RawCalibObs {
                d_in: sum_in,
                d_cr: sum_cr,
                d_out: sum_out,
                d_pct: delta_pct,
                ts: now_ts,
            });
            if entry.raw_obs.len() > MAX_RAW_OBS_PER_MODEL {
                let excess = entry.raw_obs.len() - MAX_RAW_OBS_PER_MODEL;
                entry.raw_obs.drain(0..excess);
            }
        }

        if attributable {
            self.add_joint_sample(obs_pool, now_ts, delta_pct, per_model);
        }

        if is_weekly {
            let anchor_5h_ok = self
                .calib
                .pool_anchors
                .get(event_pool)
                .map_or(false, |a| !a.cold_anchor);
            if anchor_5h_ok {
                let d_5h: f64 = self
                    .calib
                    .recent_samples
                    .get(event_pool)
                    .map(|rs| {
                        rs.iter()
                            .filter(|s| {
                                s.ts > prev.ts
                                    && s.ts <= now_ts + 1e-6
                                    && s.delta_pct > 0.0
                                    && (active_plan.is_empty()
                                        || s.plan.is_empty()
                                        || s.plan.eq_ignore_ascii_case(&active_plan))
                            })
                            .map(|s| s.delta_pct)
                            .sum()
                    })
                    .unwrap_or(0.0);
                if d_5h > 0.0 && delta_pct > 0.0 && (1.0..=50.0).contains(&(d_5h / delta_pct)) {
                    let rlist = self
                        .calib
                        .ratio_5h_7d_samples
                        .entry(base_pool.to_string())
                        .or_default();
                    rlist.push((d_5h, delta_pct, now_ts));
                    if rlist.len() > 60 {
                        let excess = rlist.len() - 60;
                        rlist.drain(0..excess);
                    }
                }
            }
        }

        let date_ymd = unix_secs_to_ymd(now_ts);
        let q = self
            .calib
            .recent_samples
            .entry(obs_pool.to_string())
            .or_default();
        crate::quota_log::ledger::record_group(
            data_dir,
            obs_pool,
            &active_plan,
            prev.ts,
            now_ts,
            delta_pct,
            sum_usd,
            [sum_in, sum_cr, sum_out],
            &self.events,
            event_pool,
        );
        q.push(PoolCapSample {
            ts: now_ts,
            date_ymd: date_ymd.clone(),
            delta_pct,
            delta_usd: sum_usd,
            delta_weighted: total_weighted,
            plan: active_plan.clone(),
        });
        if q.len() > MAX_RECENT_POOL_SAMPLES {
            let excess = q.len() - MAX_RECENT_POOL_SAMPLES;
            q.drain(0..excess);
        }

        if let Some(cap) = self
            .history
            .daily_pool_caps
            .iter_mut()
            .find(|c| c.date_ymd == date_ymd && c.pool == obs_pool && c.plan == active_plan)
        {
            cap.sum_weighted += total_weighted;
            cap.sum_usd += sum_usd;
            cap.sum_pct += delta_pct;
            cap.samples = cap.samples.saturating_add(1);
        } else {
            self.history.daily_pool_caps.push(DailyPoolCap {
                date_ymd,
                pool: obs_pool.to_string(),
                sum_weighted: total_weighted,
                sum_usd,
                sum_pct: delta_pct,
                samples: 1,
                plan: active_plan,
            });
        }

        save_calib(&self.calib);
        let _ = atomic_write_json(&data_dir.join("telemetry_history.json"), &self.history);
        true
    }

    pub(super) fn active_plan_for_pool(&self, pool: &str) -> String {
        self.calib
            .pool_plans
            .get(pool)
            .map(|ep| ep.plan.trim().to_ascii_uppercase())
            .unwrap_or_default()
    }

    pub(super) fn is_first_epoch_for_pool(&self, pool: &str) -> bool {
        self.calib
            .pool_plans
            .get(pool)
            .map_or(true, |ep| ep.epoch <= 1 && ep.history.is_empty())
    }

    pub(super) fn get_model_calib(
        &self,
        pool: &str,
        model_id: &str,
        is_weekly: bool,
    ) -> Option<&ModelCalibEntry> {
        let active_plan = self.active_plan_for_pool(pool);
        if !active_plan.is_empty() {
            let plan_bucket = if is_weekly {
                &self.calib.plan_weekly_models
            } else {
                &self.calib.plan_models
            };
            if let Some(entry) = plan_bucket.get(&active_plan).and_then(|m| m.get(model_id)) {
                return Some(entry);
            }
            if !self.is_first_epoch_for_pool(pool) {
                return None;
            }
        }
        let legacy_map = if is_weekly {
            &self.calib.weekly_models
        } else {
            &self.calib.models
        };
        legacy_map.get(model_id)
    }

    pub(super) fn active_model_calib_map_for_pool(
        &self,
        pool: &str,
        is_weekly: bool,
    ) -> Option<&HashMap<String, ModelCalibEntry>> {
        let active_plan = self.active_plan_for_pool(pool);
        if !active_plan.is_empty() {
            let plan_bucket = if is_weekly {
                &self.calib.plan_weekly_models
            } else {
                &self.calib.plan_models
            };
            if let Some(m) = plan_bucket.get(&active_plan) {
                if m.keys().any(|mid| classify_model_pool(mid) == pool) {
                    return Some(m);
                }
            }
            if !self.is_first_epoch_for_pool(pool) {
                return None;
            }
        }
        Some(if is_weekly {
            &self.calib.weekly_models
        } else {
            &self.calib.models
        })
    }

    pub(super) fn build_pool_caps_pair(
        &self,
    ) -> (
        HashMap<String, PoolCapacitySummary>,
        HashMap<String, PoolCapacitySummary>,
    ) {
        let caps_5h = self.build_pool_caps_map_with_5h(false, None);
        let caps_wk = self.build_pool_caps_map_with_5h(true, Some(&caps_5h));
        (caps_5h, caps_wk)
    }

    pub(super) fn build_pool_caps_map(
        &self,
        is_weekly: bool,
    ) -> HashMap<String, PoolCapacitySummary> {
        if is_weekly {
            let caps_5h = self.build_pool_caps_map_with_5h(false, None);
            self.build_pool_caps_map_with_5h(true, Some(&caps_5h))
        } else {
            self.build_pool_caps_map_with_5h(false, None)
        }
    }

    pub(super) fn build_pool_caps_map_with_5h(
        &self,
        is_weekly: bool,
        caps_5h_map: Option<&HashMap<String, PoolCapacitySummary>>,
    ) -> HashMap<String, PoolCapacitySummary> {
        let now = now_unix_secs();
        let ready_fn = if is_weekly {
            is_weekly_calib_ready
        } else {
            is_calib_ready
        };
        let mut pool_caps = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let plan_state = self.calib.pool_plans.get(pool).cloned().unwrap_or_default();
            let calib_map_opt = self.active_model_calib_map_for_pool(pool, is_weekly);
            let rates = self.window_rates(pool, is_weekly, now);
            let reference_id = rates.base.as_ref().map(|(_, id)| id.clone());
            let base = rates.base;
            let mut total_samples = 0u32;
            let mut total_sum_pct = 0.0_f64;
            let mut total_sum_pct_usd = 0.0_f64;
            let mut total_sum_weighted = 0.0_f64;
            let mut total_sum_usd = 0.0_f64;
            if let Some(calib_map) = calib_map_opt {
                for (mid, c) in calib_map {
                    if classify_model_pool(mid) == pool {
                        total_samples = total_samples.saturating_add(c.samples);
                        total_sum_pct += c.sum_pct;
                        total_sum_pct_usd += c.sum_pct_usd;
                        total_sum_weighted += c.sum_weighted;
                        total_sum_usd += c.sum_usd;
                    }
                }
            }
            let cap_pool_key = if is_weekly {
                format!("{pool}_wk")
            } else {
                pool.to_string()
            };
            let recent_all = self.calib.recent_samples.get(&cap_pool_key);
            let mut observed = std::collections::BTreeSet::new();
            if !self.pricing.snapshots.is_empty() {
                for e in self.events.iter().filter(|e| {
                    e.pool == pool && e.ts >= plan_state.since_ts && e.ts >= now - 14. * 86400.
                }) {
                    observed.insert(e.model.as_str());
                }
                if observed.is_empty() {
                    observed.extend(
                        self.calib
                            .price_models
                            .get(&cap_pool_key)
                            .into_iter()
                            .flatten()
                            .map(|m| m.as_str()),
                    );
                }
            }
            let price_since = observed
                .iter()
                .map(|id| self.pricing.model_since(id, now))
                .fold(0., f64::max);

            let is_first_epoch = plan_state.epoch <= 1;
            let sample_in_plan = |s: &PoolCapSample| -> bool {
                let s_plan = s.plan.trim();
                let cur_plan = plan_state.plan.trim();
                let plan_matches = if cur_plan.is_empty() {
                    is_first_epoch
                } else if is_first_epoch {
                    s_plan.is_empty() || s_plan.eq_ignore_ascii_case(cur_plan)
                } else {
                    !s_plan.is_empty() && s_plan.eq_ignore_ascii_case(cur_plan)
                };
                plan_matches
                    && (is_first_epoch
                        || plan_state.since_ts <= 0.0
                        || s.ts >= plan_state.since_ts - 1.0)
            };
            if plan_state.epoch >= 2 && !plan_state.plan.is_empty() {
                // 新纪元：容量校准只看本纪元样本，不混入旧套餐的模型校准总量
                let rs = recent_all.map(|v| v.as_slice()).unwrap_or(&[]);
                let epoch_samples: Vec<&PoolCapSample> = rs
                    .iter()
                    .filter(|s| s.delta_pct > 0.0 && sample_in_plan(s))
                    .collect();
                total_samples = epoch_samples.len() as u32;
                total_sum_pct = epoch_samples.iter().map(|s| s.delta_pct).sum();
            } else if let Some(rs) = recent_all {
                let r_cnt = rs.len() as u32;
                let r_pct: f64 = rs.iter().map(|s| s.delta_pct.max(0.0)).sum();
                total_samples = total_samples.max(r_cnt);
                total_sum_pct = total_sum_pct.max(r_pct);
            }

            let priced: Vec<_> = recent_all
                .into_iter()
                .flatten()
                .filter(|s| {
                    s.ts >= price_since.max(now - 14. * 86400.)
                        && s.delta_usd > 0.
                        && s.delta_pct > 0.
                        && sample_in_plan(s)
                })
                .collect();
            let fee_check = assess_fees(&priced);
            let pool_ready = ready_fn(total_samples, total_sum_pct);
            let mut est_capacity_tokens: Option<f64> = None;
            let mut est_capacity_usd: Option<f64> = None;
            let mut baseline_model: Option<String> = None;
            let mut n_7d_samples: u32 = if pool_ready { total_samples } else { 0 };

            if pool_ready {
                let active_samples: Vec<&PoolCapSample> = recent_all
                    .map(|rs| {
                        rs.iter()
                            .filter(|s| {
                                s.delta_pct > 0.0
                                    && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                    && sample_in_plan(s)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let active_sum_pct: f64 = active_samples.iter().map(|s| s.delta_pct).sum();
                if active_samples.len() >= 3 && active_sum_pct >= 2.0 {
                    n_7d_samples = active_samples.len() as u32;
                    let (tok_est, usd_est) = estimate_trimmed_pool_cap(&active_samples, is_weekly);
                    if tok_est.is_some() {
                        est_capacity_tokens = tok_est;
                    }
                    if usd_est.is_some() {
                        est_capacity_usd = usd_est;
                    }
                    baseline_model = if plan_state.epoch >= 2 {
                        Some("多模型综合估算".to_string())
                    } else {
                        base.as_ref()
                            .map(|(_, mid)| format_model_display_name(mid))
                            .or_else(|| Some("多模型综合估算".to_string()))
                    };
                }

                if est_capacity_tokens.is_none() && plan_state.epoch < 2 {
                    let (legacy_tok, legacy_disp, legacy_raw) = if let Some((tpp, mid)) = base {
                        (
                            Some(tpp * 100.0),
                            Some(format_model_display_name(&mid)),
                            Some(mid),
                        )
                    } else if total_sum_weighted > 0.0 && total_sum_pct > 0.0 {
                        (
                            Some((total_sum_weighted / total_sum_pct) * 100.0),
                            Some("多模型综合估算".to_string()),
                            None,
                        )
                    } else {
                        (None, None, None)
                    };
                    est_capacity_tokens = legacy_tok;
                    if baseline_model.is_none() {
                        baseline_model = legacy_disp;
                    }
                    if est_capacity_usd.is_none() {
                        if let Some(cap_tok) = legacy_tok.filter(|&v| v > 0.0) {
                            if total_sum_usd > 0.0 && total_sum_pct_usd >= 2.0 {
                                est_capacity_usd =
                                    Some((total_sum_usd / total_sum_pct_usd) * 100.0);
                            } else if let Some(ref raw_mid) = legacy_raw {
                                let (input_per_m, _, _) =
                                    model_rates_with_pricing(&self.pricing, raw_mid);
                                est_capacity_usd = Some((cap_tok / 1_000_000.0) * input_per_m);
                            } else {
                                let mut sum_w = 0.0_f64;
                                let mut sum_usd = 0.0_f64;
                                for ev in &self.events {
                                    if ev.pool == pool {
                                        sum_w += weighted_equiv_tokens(
                                            ev.input_tokens,
                                            ev.cache_read_tokens,
                                            ev.output_tokens,
                                        );
                                        sum_usd += estimate_event_usd_with_pricing(
                                            self.pricing.at(ev.ts),
                                            &ev.model,
                                            ev.input_tokens,
                                            ev.cache_read_tokens,
                                            ev.output_tokens,
                                        );
                                    }
                                }
                                if sum_w <= 0.0 {
                                    for rec in &self.history.daily_records {
                                        if rec.pool == pool {
                                            sum_w += weighted_equiv_tokens(
                                                rec.input_tokens,
                                                rec.cache_read_tokens,
                                                rec.output_tokens,
                                            );
                                            sum_usd += rec.equiv_usd;
                                        }
                                    }
                                }
                                if sum_w > 0.0 && sum_usd > 0.0 {
                                    est_capacity_usd = Some((sum_usd / sum_w) * cap_tok);
                                } else {
                                    let fallback_rate = if pool == "ag_cg" { 3.0 } else { 1.25 };
                                    est_capacity_usd =
                                        Some((cap_tok / 1_000_000.0) * fallback_rate);
                                }
                            }
                        }
                    }
                }
            }

            let (ratio_5h_7d_k, window_ratio_sample_count) = if is_weekly {
                let filter_epoch = |vec: &Vec<(f64, f64, f64)>| -> Vec<(f64, f64)> {
                    vec.iter()
                        .filter(|(_, _, ts)| {
                            plan_state.epoch < 2
                                || plan_state.since_ts <= 0.0
                                || *ts >= plan_state.since_ts - 1.0
                        })
                        .map(|&(d5, d7, _)| (d5, d7))
                        .collect()
                };
                let win_pairs = self
                    .calib
                    .ratio_window_samples
                    .get(pool)
                    .map(filter_epoch)
                    .unwrap_or_default();
                let win_cnt = win_pairs.len() as u32;
                let win_k = if win_pairs.len() >= 2 {
                    estimate_weekly_ratio_k(&win_pairs).map(|(k, _)| k)
                } else {
                    None
                };
                let k = win_k.or_else(|| {
                    self.calib.ratio_5h_7d_samples.get(pool).and_then(|vec| {
                        let pairs = filter_epoch(vec);
                        estimate_weekly_ratio_k(&pairs).map(|(k, _)| k)
                    })
                });
                (k, win_cnt)
            } else {
                (None, 0)
            };

            let today_ymd = unix_secs_to_ymd(now);
            let cap_5h_ref = caps_5h_map.and_then(|m| m.get(pool));
            let mut daily_series: Vec<DailyCapPoint> = {
                let fallback_hist_plan = plan_state
                    .history
                    .first()
                    .map(|p| p.plan.trim().to_ascii_uppercase())
                    .filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(&plan_state.plan))
                    .unwrap_or_else(|| "历史".to_string());
                let mut daily_map: BTreeMap<(String, String), DailyPoolCap> = BTreeMap::new();
                for cap in &self.history.daily_pool_caps {
                    if cap.pool != cap_pool_key {
                        continue;
                    }
                    let trimmed_plan = cap.plan.trim();
                    let resolved_plan = if !trimmed_plan.is_empty() {
                        trimmed_plan.to_ascii_uppercase()
                    } else if is_first_epoch {
                        plan_state.plan.trim().to_ascii_uppercase()
                    } else {
                        fallback_hist_plan.clone()
                    };
                    let key = (cap.date_ymd.clone(), resolved_plan.clone());
                    let agg = daily_map.entry(key).or_insert_with(|| DailyPoolCap {
                        date_ymd: cap.date_ymd.clone(),
                        pool: cap.pool.clone(),
                        sum_weighted: 0.0,
                        sum_usd: 0.0,
                        sum_pct: 0.0,
                        samples: 0,
                        plan: resolved_plan,
                    });
                    agg.sum_weighted += cap.sum_weighted;
                    agg.sum_usd += cap.sum_usd;
                    agg.sum_pct += cap.sum_pct;
                    agg.samples = agg.samples.saturating_add(cap.samples);
                }
                let days: Vec<((String, String), DailyPoolCap)> = daily_map.into_iter().collect();
                let sample_matches_day_plan = |s: &PoolCapSample, target_plan: &str| -> bool {
                    let sp = s.plan.trim();
                    if target_plan == "历史" {
                        return sp.is_empty();
                    }
                    let plan_ok =
                        if is_first_epoch && target_plan.eq_ignore_ascii_case(&plan_state.plan) {
                            sp.is_empty() || sp.eq_ignore_ascii_case(target_plan)
                        } else {
                            sp.eq_ignore_ascii_case(target_plan)
                        };
                    if !plan_ok {
                        return false;
                    }
                    if !is_first_epoch
                        && target_plan.eq_ignore_ascii_case(&plan_state.plan)
                        && plan_state.since_ts > 0.0
                    {
                        return s.ts >= plan_state.since_ts - 1.0;
                    }
                    true
                };
                let mut pts = Vec::with_capacity(days.len());
                for i in 0..days.len() {
                    let cap = &days[i].1;
                    let date_ymd = &cap.date_ymd;
                    if cap.samples == 0 || cap.sum_pct <= 0.0 || cap.sum_weighted <= 0.0 {
                        continue;
                    }
                    let day_end_ts = end_of_ymd_unix_secs(date_ymd);
                    let rolling_samples: Vec<&PoolCapSample> = match (recent_all, day_end_ts) {
                        (Some(rs), Some(end_ts)) => rs
                            .iter()
                            .filter(|s| {
                                s.delta_pct > 0.0
                                    && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                    && s.ts <= end_ts
                                    && sample_matches_day_plan(s, &cap.plan)
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    let (mut est_tok_opt, mut est_usd_opt) =
                        estimate_trimmed_pool_cap(&rolling_samples, is_weekly);
                    let mut win_samples: u32 = if est_tok_opt.is_some() {
                        (rolling_samples.len() as u32).max(cap.samples)
                    } else {
                        0
                    };

                    if est_tok_opt.is_none() {
                        let is_today_sparse =
                            date_ymd == &today_ymd && cap.samples <= 1 && cap.sum_pct < 0.3;
                        let cur_date = NaiveDate::parse_from_str(date_ymd, "%Y-%m-%d").ok();
                        let mut m_w = 0.0_f64;
                        let mut m_usd = 0.0_f64;
                        let mut m_pct = 0.0_f64;
                        let mut m_samples = 0u32;
                        for (_, prev_cap) in &days[..=i] {
                            let within_7d = match (
                                cur_date,
                                NaiveDate::parse_from_str(&prev_cap.date_ymd, "%Y-%m-%d").ok(),
                            ) {
                                (Some(cd), Some(pd)) => {
                                    let diff = (cd - pd).num_days();
                                    (0..=6).contains(&diff)
                                }
                                _ => prev_cap.date_ymd == *date_ymd,
                            };
                            if within_7d
                                && prev_cap.plan == cap.plan
                                && prev_cap.samples > 0
                                && prev_cap.sum_pct > 0.0
                                && prev_cap.sum_weighted > 0.0
                            {
                                m_w += prev_cap.sum_weighted;
                                m_usd += prev_cap.sum_usd;
                                m_pct += prev_cap.sum_pct;
                                m_samples = m_samples.saturating_add(prev_cap.samples);
                            }
                        }
                        if (!is_today_sparse || m_pct >= 0.3 || m_samples >= 2)
                            && m_pct > 0.0
                            && m_w > 0.0
                        {
                            est_tok_opt = Some((m_w / m_pct) * 100.0);
                            if m_usd > 0.0 {
                                est_usd_opt = Some((m_usd / m_pct) * 100.0);
                            }
                            win_samples = m_samples.max(cap.samples);
                        }
                    }

                    if is_weekly && win_samples < 15 {
                        let day_plan_matches = is_first_epoch
                            || plan_state.plan.trim().is_empty()
                            || cap.plan.eq_ignore_ascii_case(&plan_state.plan);
                        if day_plan_matches {
                            if let (Some(k), Some(cap_5h)) = (ratio_5h_7d_k, cap_5h_ref) {
                                let pt_5h = cap_5h.daily_series.iter().find(|p| {
                                    p.date_ymd == *date_ymd
                                        && (cap.plan.trim().is_empty()
                                            || p.plan.trim().is_empty()
                                            || p.plan.eq_ignore_ascii_case(&cap.plan))
                                });
                                let tok_5h_day =
                                    pt_5h.and_then(|p| p.est_capacity_tokens).or_else(|| {
                                        if *date_ymd == today_ymd {
                                            cap_5h.est_capacity_tokens
                                        } else {
                                            None
                                        }
                                    });
                                let usd_5h_day =
                                    pt_5h.and_then(|p| p.est_capacity_usd).or_else(|| {
                                        if *date_ymd == today_ymd {
                                            cap_5h.est_capacity_usd
                                        } else {
                                            None
                                        }
                                    });
                                if let Some(fused_tok) =
                                    fuse_5h_7d_cap(est_tok_opt, tok_5h_day, k, win_samples)
                                {
                                    est_tok_opt = Some(fused_tok);
                                }
                                if let Some(fused_usd) =
                                    fuse_5h_7d_cap(est_usd_opt, usd_5h_day, k, win_samples)
                                {
                                    est_usd_opt = Some(fused_usd);
                                }
                            }
                        }
                    }

                    // A day may be materialized for the first time *after* a price change.
                    // Reuse its own rates and never let a pre-change daily aggregate backfill it.
                    if let Some(end) = day_end_ts {
                        let boundary = observed
                            .iter()
                            .map(|id| self.pricing.model_since(id, end))
                            .fold(0., f64::max);
                        if boundary > 0. {
                            let same: Vec<_> = rolling_samples
                                .iter()
                                .copied()
                                .filter(|s| {
                                    s.ts >= boundary.max(end - 14. * 86400.) && s.delta_usd > 0.
                                })
                                .collect();
                            est_usd_opt = if same.len() >= 5 {
                                assess_fees(&same)["usd"].as_f64()
                            } else {
                                None
                            };
                        }
                    }
                    let Some(est) = est_tok_opt.filter(|&v| v.is_finite() && v > 0.0) else {
                        continue;
                    };
                    pts.push(DailyCapPoint {
                        date_ymd: date_ymd.clone(),
                        est_capacity_tokens: Some(est),
                        est_capacity_usd: est_usd_opt.filter(|&v| v.is_finite() && v > 0.0),
                        samples: cap.samples,
                        window_samples: win_samples,
                        plan: cap.plan.clone(),
                    });
                }
                // 同一天跨套餐切换时只保留一个点：优先当前套餐，其次非占位历史套餐
                let current_plan = plan_state.plan.clone();
                let is_placeholder = |pl: &str| pl.trim().is_empty() || pl.trim() == "历史";
                let mut by_date: BTreeMap<String, DailyCapPoint> = BTreeMap::new();
                for p in pts {
                    let keep_new = match by_date.get(&p.date_ymd) {
                        None => true,
                        Some(existing) => {
                            if !current_plan.is_empty()
                                && existing.plan.eq_ignore_ascii_case(&current_plan)
                                && !p.plan.eq_ignore_ascii_case(&current_plan)
                            {
                                false
                            } else if !is_placeholder(&existing.plan) && is_placeholder(&p.plan) {
                                false
                            } else {
                                true
                            }
                        }
                    };
                    if keep_new {
                        by_date.insert(p.date_ymd.clone(), p);
                    }
                }
                by_date.into_values().collect()
            };

            if is_weekly && n_7d_samples < 15 {
                if let (Some(k), Some(cap_5h)) = (ratio_5h_7d_k, cap_5h_ref) {
                    if let Some(fused_tok) = fuse_5h_7d_cap(
                        est_capacity_tokens,
                        cap_5h.est_capacity_tokens,
                        k,
                        n_7d_samples,
                    ) {
                        est_capacity_tokens = Some(fused_tok);
                        if baseline_model.is_none() {
                            baseline_model = Some("5h/7d 联动估算".to_string());
                        }
                    }
                    if let Some(fused_usd) =
                        fuse_5h_7d_cap(est_capacity_usd, cap_5h.est_capacity_usd, k, n_7d_samples)
                    {
                        est_capacity_usd = Some(fused_usd);
                    }
                }
            }

            if price_since > 0. {
                est_capacity_usd = fee_check["usd"].as_f64().filter(|_| priced.len() >= 5);
                if is_weekly && priced.len() < 15 && est_capacity_usd.is_some() {
                    if let (Some(k), Some(short)) = (ratio_5h_7d_k, cap_5h_ref) {
                        if short.price_since == price_since && short.priced_samples >= 5 {
                            est_capacity_usd = fuse_5h_7d_cap(
                                est_capacity_usd,
                                short.est_capacity_usd,
                                k,
                                priced.len() as u32,
                            )
                            .or(est_capacity_usd);
                        }
                    }
                }
                // Never apply today's exchange to a historical period after a price change.
                if let Some(last) = daily_series.last_mut().filter(|p| p.date_ymd == today_ymd) {
                    last.est_capacity_usd = est_capacity_usd;
                }
            }
            if let Some(last) = daily_series.last_mut() {
                if last.date_ymd == today_ymd
                    && (plan_state.plan.is_empty()
                        || last.plan.is_empty()
                        || last.plan.eq_ignore_ascii_case(&plan_state.plan))
                {
                    if let Some(top_tok) = est_capacity_tokens {
                        last.est_capacity_tokens = Some(top_tok);
                        last.window_samples = if n_7d_samples > 0 {
                            n_7d_samples.max(last.samples)
                        } else {
                            last.window_samples.max(last.samples)
                        };
                    }
                    if let Some(top_usd) = est_capacity_usd {
                        last.est_capacity_usd = Some(top_usd);
                    }
                }
            }

            let window_start_ymd = if total_samples > 0 {
                recent_all.and_then(|rs| {
                    rs.iter()
                        .filter(|s| {
                            s.delta_pct > 0.0
                                && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                && sample_in_plan(s)
                        })
                        .min_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal))
                        .map(|s| {
                            if !s.date_ymd.trim().is_empty() {
                                s.date_ymd.clone()
                            } else {
                                unix_secs_to_ymd(s.ts)
                            }
                        })
                })
            } else {
                None
            };

            crate::quota_log::ledger::freeze_agy(
                &self.data_dir,
                &cap_pool_key,
                &today_ymd,
                &mut daily_series,
            );
            pool_caps.insert(
                pool.to_string(),
                PoolCapacitySummary {
                    price_since,
                    priced_samples: priced.len(),
                    fee_check,
                    pool: pool.to_string(),
                    reference_id,
                    reference_options: rates.ids,
                    reference_history: if is_weekly {
                        Vec::new()
                    } else {
                        self.calib
                            .baseline_history
                            .get(pool)
                            .cloned()
                            .unwrap_or_default()
                    },
                    est_capacity_tokens,
                    est_capacity_usd,
                    baseline_model,
                    total_samples,
                    total_sum_pct: (total_sum_pct * 100.0).round() / 100.0,
                    window_samples: n_7d_samples,
                    window_ratio_sample_count,
                    daily_series,
                    plan: plan_state.plan.clone(),
                    plan_epoch: plan_state.epoch,
                    plan_since_ts: if plan_state.since_ts > 0.0 {
                        Some(plan_state.since_ts)
                    } else {
                        None
                    },
                    plan_history: plan_state.history.clone(),
                    ratio_5h_7d_k,
                    window_start_ymd,
                    latest_sample_ts: recent_all.and_then(|rs| {
                        rs.iter()
                            .filter(|s| {
                                s.ts > 0.0
                                    && s.delta_pct > 0.0
                                    && (s.delta_usd > 0.0 || s.delta_weighted > 0.0)
                                    && sample_in_plan(s)
                            })
                            .map(|s| s.ts)
                            .fold(None, |acc: Option<f64>, t| {
                                Some(acc.map_or(t, |m| m.max(t)))
                            })
                    }),
                },
            );
        }
        pool_caps
    }
}
