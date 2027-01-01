use super::db::ts_secs_to_ymd;
use super::types::{
    SessionRow, WbDailyModelRate, WbDailyPoint, WbModelStat, WbRecentRequest, WbRequestStat,
    WbSessionMetaOut, WbTierPreset, WorkbuddySummary, WorkbuddyTelemetry,
};
use super::{base_model_id, is_wb_route_tier, round2, round4, select_recent_window, unix_now_secs};
use crate::analytics::{
    compute_wb_empirical_multipliers_normalized, compute_wb_k_dispersion_pct,
    estimate_weighted_composite_per_m, fit_three_rates_with_prior, median_f64, RawCalibObs,
    ThreeRateFit,
};
use crate::models::UnifiedTurn;
use crate::pricing::{builtin_fallback_pricing, load_pricing, lookup_model_rates, PricingCache};
use chrono::Local;
use std::collections::{BTreeMap, HashMap, HashSet};
impl WorkbuddyTelemetry {
    pub fn summary(&self) -> WorkbuddySummary {
        {
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                return cached.clone();
            }
        }
        let built = self.compute_summary();
        if let Ok(mut guard) = self.cached_summary.lock() {
            *guard = Some(built.clone());
        }
        built
    }

    pub(super) fn compute_summary(&self) -> WorkbuddySummary {
        let now_secs = unix_now_secs();
        let today_ymd = Local::now().format("%Y-%m-%d").to_string();
        // (credits, requests, prompt_tokens, cache_hit_tokens, completion_tokens, steps)
        let mut models_acc: HashMap<String, (f64, u32, u64, u64, u64, u32)> = HashMap::new();
        let mut model_obs_acc: HashMap<String, Vec<(f64, String, (RawCalibObs, Option<f64>))>> =
            HashMap::new();
        let mut daily_obs_acc: HashMap<(String, String), Vec<(RawCalibObs, Option<f64>)>> =
            HashMap::new();
        let mut daily_nominals_acc: HashMap<(String, String), Vec<f64>> = HashMap::new();
        let mut req_timestamps: Vec<f64> = Vec::new();
        let mut daily_acc: HashMap<String, (f64, u32)> = HashMap::new();
        let mut daily_model_acc: HashMap<String, BTreeMap<String, f64>> = HashMap::new();
        let mut recent: Vec<WbRecentRequest> = Vec::new();
        let mut requests_out: Vec<WbRequestStat> = Vec::new();
        let mut total_credits = 0.0_f64;
        let mut total_requests = 0_u32;
        let mut today_credits = 0.0_f64;
        let mut today_requests = 0_u32;
        let mut total_prompt = 0_u64;
        let mut total_hit = 0_u64;
        let mut total_comp = 0_u64;
        let session_model_map = self.build_session_model_map();

        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(session_id.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let sm = self.session_meta.get(&session_id);
            let (model, display_name, nominal_multiplier, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let persisted_snap = self
                .persisted_wb_nominals
                .get(rid)
                .copied()
                .flatten()
                .filter(|_| {
                    self.persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false)
                });
            let turn_nominal = persisted_snap.or(nominal_multiplier);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let completion_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
            let title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();

            total_credits += ce.credits;
            total_requests += 1;
            total_prompt = total_prompt.saturating_add(prompt_tokens);
            total_hit = total_hit.saturating_add(cache_hit_tokens);
            total_comp = total_comp.saturating_add(completion_tokens);

            let e = models_acc.entry(model.clone()).or_insert((0.0, 0, 0, 0, 0, 0));
            e.0 += ce.credits;
            e.1 += 1;
            e.2 = e.2.saturating_add(prompt_tokens);
            e.3 = e.3.saturating_add(cache_hit_tokens);
            e.4 = e.4.saturating_add(completion_tokens);
            e.5 = e.5.saturating_add(steps);

            let ymd = ts_secs_to_ymd(ts);
            if ts > 0.0 {
                req_timestamps.push(ts);
            }
            if ce.credits > 0.0 && prompt_tokens.saturating_add(completion_tokens) > 0 {
                let miss = prompt_tokens.saturating_sub(cache_hit_tokens);
                let obs = RawCalibObs {
                    d_in: miss as f64,
                    d_cr: cache_hit_tokens as f64,
                    d_out: completion_tokens as f64,
                    d_pct: ce.credits,
                    ts,
                };
                model_obs_acc
                    .entry(model.clone())
                    .or_default()
                    .push((ts, ymd.clone(), (obs.clone(), persisted_snap)));
                if !ymd.is_empty() {
                    daily_obs_acc
                        .entry((ymd.clone(), model.clone()))
                        .or_default()
                        .push((obs, persisted_snap));
                    if let Some(k_val) = turn_nominal.filter(|k| k.is_finite()) {
                        daily_nominals_acc
                            .entry((ymd.clone(), model.clone()))
                            .or_default()
                            .push(k_val);
                    }
                }
            }
            if !ymd.is_empty() {
                let d = daily_acc.entry(ymd.clone()).or_insert((0.0, 0));
                d.0 += ce.credits;
                d.1 += 1;
                let dm = daily_model_acc.entry(ymd.clone()).or_default();
                *dm.entry(model.clone()).or_insert(0.0) += ce.credits;
                if ymd == today_ymd {
                    today_credits += ce.credits;
                    today_requests += 1;
                }
            }
            recent.push(WbRecentRequest {
                ts,
                model: model.clone(),
                display_name: display_name.clone(),
                credits: round2(ce.credits),
                nominal_multiplier: turn_nominal,
            });
            let hit_pct = if prompt_tokens > 0 {
                round2(cache_hit_tokens as f64 / prompt_tokens as f64 * 100.0)
            } else {
                0.0
            };
            requests_out.push(WbRequestStat {
                request_id: rid.clone(),
                session_id,
                title,
                workspace_name,
                ts,
                model,
                display_name,
                nominal_multiplier: turn_nominal,
                credits: round2(ce.credits),
                prompt_tokens,
                cache_hit_tokens,
                completion_tokens,
                total_tokens: prompt_tokens.saturating_add(completion_tokens),
                cache_hit_pct: hit_pct,
                steps,
                api_equiv_usd: 0.0,
                routed_model,
                missing_detail: meta.is_none()
                    || (prompt_tokens == 0 && completion_tokens == 0 && ce.credits > 0.0),
            });
        }

        let pricing = self
            .data_dir
            .as_deref()
            .map(load_pricing)
            .unwrap_or_else(builtin_fallback_pricing);
        struct ModelFitEntry {
            display_fit: ThreeRateFit,
            norm_comp: f64,
            display_nom: Option<f64>,
            is_normalized: bool,
        }
        let mut model_fits: HashMap<String, ModelFitEntry> = HashMap::new();
        for (model, mut rows) in model_obs_acc {
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            let prior = lookup_model_rates(&pricing, base_model_id(&model));
            let snap_rows: Vec<(f64, String, (RawCalibObs, f64))> = rows
                .iter()
                .filter_map(|(ts, y, (o, nom))| {
                    nom.filter(|r| r.is_finite() && *r > 0.0)
                        .map(|r| (*ts, y.clone(), (o.clone(), r)))
                })
                .collect();
            if !snap_rows.is_empty() {
                let chosen_snaps = select_recent_window(&snap_rows, &today_ymd, now_secs);
                if let Some((_, latest_snap_nom)) = chosen_snaps.first() {
                    let latest_snap_nom = *latest_snap_nom;
                    let q_obs: Vec<RawCalibObs> = chosen_snaps
                        .iter()
                        .map(|(o, r_j)| RawCalibObs {
                            d_in: o.d_in,
                            d_cr: o.d_cr,
                            d_out: o.d_out,
                            d_pct: o.d_pct / r_j,
                            ts: o.ts,
                        })
                        .collect();
                    if let Some(q_fit) = fit_three_rates_with_prior(&q_obs, prior) {
                        let norm_comp = q_fit.composite_per_m;
                        let mut display_fit = q_fit;
                        display_fit.in_per_m *= latest_snap_nom;
                        display_fit.cache_per_m *= latest_snap_nom;
                        display_fit.out_per_m *= latest_snap_nom;
                        display_fit.composite_per_m *= latest_snap_nom;
                        model_fits.insert(
                            model,
                            ModelFitEntry {
                                display_fit,
                                norm_comp,
                                display_nom: Some(latest_snap_nom),
                                is_normalized: true,
                            },
                        );
                    }
                }
            } else {
                let legacy_rows: Vec<(f64, String, RawCalibObs)> =
                    rows.into_iter().map(|(ts, y, (o, _))| (ts, y, o)).collect();
                let chosen_obs = select_recent_window(&legacy_rows, &today_ymd, now_secs);
                if let Some(fit) = fit_three_rates_with_prior(&chosen_obs, prior) {
                    let norm_comp = fit.composite_per_m;
                    let display_nom = self
                        .lookup_model_cfg(base_model_id(&model))
                        .and_then(|c| c.nominal_multiplier);
                    model_fits.insert(
                        model,
                        ModelFitEntry {
                            display_fit: fit,
                            norm_comp,
                            display_nom,
                            is_normalized: false,
                        },
                    );
                }
            }
        }

        let mult_items: Vec<(String, f64, Option<f64>, f64, u32, bool)> = models_acc
            .keys()
            .filter_map(|model| {
                if is_wb_route_tier(model) {
                    return None;
                }
                let entry = model_fits.get(model)?;
                Some((
                    model.clone(),
                    entry.norm_comp,
                    entry.display_nom,
                    entry.display_fit.r_squared,
                    entry.display_fit.sample_count,
                    entry.is_normalized,
                ))
            })
            .collect();
        let (empirical_base_credits_per_m, mult_map) =
            compute_wb_empirical_multipliers_normalized(&mult_items);
        let k_dispersion_pct = compute_wb_k_dispersion_pct(&mult_map).map(round2);

        let mut models: Vec<WbModelStat> = models_acc
            .into_iter()
            .map(|(model, (credits, requests, prompt, hit, comp, steps))| {
                let (display_name, vendor, nominal_multiplier) = self.resolve_model_display(&model);
                let hit_pct = if prompt > 0 {
                    round2(hit as f64 / prompt as f64 * 100.0)
                } else {
                    0.0
                };
                let fit = model_fits.get(&model).map(|e| &e.display_fit);
                let mult_entry = mult_map.get(&model);
                WbModelStat {
                    display_name,
                    vendor,
                    nominal_multiplier,
                    model,
                    requests,
                    credits: round2(credits),
                    avg_credits: if requests > 0 { round2(credits / requests as f64) } else { 0.0 },
                    share_pct: if total_credits > 0.0 { round2(credits / total_credits * 100.0) } else { 0.0 },
                    prompt_tokens: prompt,
                    cache_hit_tokens: hit,
                    completion_tokens: comp,
                    total_tokens: prompt.saturating_add(comp),
                    cache_hit_pct: hit_pct,
                    steps,
                    api_equiv_usd: 0.0,
                    usd_per_credit: None,
                    in_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.in_per_m)),
                    cache_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.cache_per_m)),
                    out_per_m: fit.filter(|f| f.three_rate_reliable).map(|f| round4(f.out_per_m)),
                    composite_per_m: fit.map(|f| round4(f.composite_per_m)),
                    est_multiplier: mult_entry.map(|(m, _)| round4(*m)),
                    multiplier_dev_pct: mult_entry.and_then(|(_, d)| d.map(round2)),
                    r_squared: fit.map(|f| round4(f.r_squared)),
                    display_r_squared: fit.map(|f| round4(f.display_r_squared)),
                    fit_confidence: fit.map(|f| f.confidence.clone()).unwrap_or_default(),
                    fit_samples: fit.map(|f| f.sample_count).unwrap_or(0),
                    fit_mode: fit.map(|f| f.fit_mode.clone()).unwrap_or_default(),
                    validation_error: fit.and_then(|f| f.holdout_error.map(round4)),
                    validation_tested: fit.map(|f| f.holdout_tested).unwrap_or(0),
                    validation_min_samples: fit
                        .map(|f| f.holdout_min_samples)
                        .unwrap_or(crate::analytics::MIN_THREE_RATE_FIT_SAMPLES + 2),
                }
            })
            .collect();
        models.sort_by(|a, b| b.credits.partial_cmp(&a.credits).unwrap_or(std::cmp::Ordering::Equal));

        let mut daily: Vec<WbDailyPoint> = daily_acc
            .into_iter()
            .map(|(date_ymd, (credits, requests))| {
                let by_model = daily_model_acc
                    .get(&date_ymd)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), round2(*v))).collect())
                    .unwrap_or_default();
                WbDailyPoint {
                    date_ymd,
                    credits: round2(credits),
                    requests,
                    by_model,
                }
            })
            .collect();
        daily.sort_by(|a, b| a.date_ymd.cmp(&b.date_ymd));
        if daily.len() > 60 {
            daily = daily.split_off(daily.len() - 60);
        }
        let min_daily_ymd = daily.first().map(|d| d.date_ymd.clone());

        let mut daily_model_rates: Vec<WbDailyModelRate> = daily_obs_acc
            .into_iter()
            .filter_map(|((date_ymd, model), obs_pairs)| {
                if let Some(ref min_ymd) = min_daily_ymd {
                    if &date_ymd < min_ymd {
                        return None;
                    }
                }
                let sample_count = obs_pairs.len() as u32;
                let prior = lookup_model_rates(&pricing, base_model_id(&model));
                let obs_vec: Vec<RawCalibObs> = obs_pairs.iter().map(|(o, _)| o.clone()).collect();
                let snap_vals: Vec<f64> = obs_pairs
                    .iter()
                    .filter_map(|(_, snap)| snap.filter(|r| r.is_finite() && *r > 0.0))
                    .collect();
                let day_snap_q: Vec<RawCalibObs> = obs_pairs
                    .iter()
                    .filter_map(|(o, snap)| {
                        snap.filter(|r| r.is_finite() && *r > 0.0)
                            .map(|r| RawCalibObs {
                                d_in: o.d_in,
                                d_cr: o.d_cr,
                                d_out: o.d_out,
                                d_pct: o.d_pct / r,
                                ts: o.ts,
                            })
                    })
                    .collect();
                let day_nominal = daily_nominals_acc
                    .get(&(date_ymd.clone(), model.clone()))
                    .and_then(|vals| {
                        let mut copy: Vec<f64> =
                            vals.iter().copied().filter(|v| v.is_finite()).collect();
                        median_f64(&mut copy)
                    });
                let all_have_snap = day_snap_q.len() == obs_pairs.len();
                let snap_dn = day_nominal.filter(|dn| dn.is_finite() && *dn > 0.0);
                let is_single_regime = all_have_snap
                    && snap_vals
                        .first()
                        .map(|first| snap_vals.iter().all(|v| (v - first).abs() <= 1e-9))
                        .unwrap_or(false);

                let (comp_opt, r2, disp_r2) = if obs_pairs.len() >= 6 {
                    if all_have_snap {
                        if let (Some(dn), Some(f)) =
                            (snap_dn, fit_three_rates_with_prior(&day_snap_q, prior))
                        {
                            (Some(f.composite_per_m * dn), f.r_squared, f.display_r_squared)
                        } else {
                            (None, 0.0, 0.0)
                        }
                    } else if let Some(f) = fit_three_rates_with_prior(&obs_vec, prior) {
                        (Some(f.composite_per_m), f.r_squared, f.display_r_squared)
                    } else {
                        (None, 0.0, 0.0)
                    }
                } else {
                    (None, 0.0, 0.0)
                };
                let composite_per_m = match comp_opt {
                    Some(c) if c.is_finite() && c > 0.0 => c,
                    _ => {
                        let fallback_day_est = || -> Option<f64> {
                            if all_have_snap {
                                if let Some(dn) = snap_dn {
                                    return estimate_weighted_composite_per_m(&day_snap_q, prior)
                                        .map(|q| q * dn);
                                }
                            }
                            estimate_weighted_composite_per_m(&obs_vec, prior)
                        };
                        if all_have_snap && !is_single_regime {
                            match fallback_day_est() {
                                Some(v) => v,
                                None => return None,
                            }
                        } else {
                            let sum_cr: f64 = obs_vec.iter().map(|o| o.d_pct).sum();
                            let sum_in: f64 = obs_vec.iter().map(|o| o.d_in).sum();
                            let sum_hit: f64 = obs_vec.iter().map(|o| o.d_cr).sum();
                            let sum_out: f64 = obs_vec.iter().map(|o| o.d_out).sum();
                            if let Some(gf) = model_fits
                                .get(&model)
                                .map(|e| &e.display_fit)
                                .filter(|gf| gf.three_rate_reliable && gf.composite_per_m > 0.0)
                            {
                                let expected = (sum_in * gf.in_per_m
                                    + sum_hit * gf.cache_per_m
                                    + sum_out * gf.out_per_m)
                                    / 1_000_000.0;
                                if expected > 0.0 {
                                    gf.composite_per_m * (sum_cr / expected)
                                } else {
                                    match fallback_day_est() {
                                        Some(v) => v,
                                        None => return None,
                                    }
                                }
                            } else {
                                match fallback_day_est() {
                                    Some(v) => v,
                                    None => return None,
                                }
                            }
                        }
                    }
                };
                if !composite_per_m.is_finite() || composite_per_m <= 0.0 {
                    return None;
                }
                let (display_name, _, _) = self.resolve_model_display(&model);
                let total_credits: f64 = obs_vec.iter().map(|o| o.d_pct).sum();
                let api_equiv_usd: f64 =
                    if let Some((in_r, cr_r, out_r)) = prior {
                        obs_vec
                            .iter()
                            .map(|o| {
                                (o.d_in.max(0.0) * in_r
                                    + o.d_cr.max(0.0) * cr_r
                                    + o.d_out.max(0.0) * out_r)
                                    / 1_000_000.0
                            })
                            .sum()
                    } else {
                        0.0
                    };
                let usd_per_credit = if total_credits > 1e-9 && api_equiv_usd > 0.0 {
                    Some(round4(api_equiv_usd / total_credits))
                } else {
                    None
                };
                let rate_quality = if sample_count >= 6 && disp_r2 > 0.0 {
                    "measured".to_string()
                } else if (3..6).contains(&sample_count) {
                    "prior".to_string()
                } else {
                    "fallback".to_string()
                };
                let low_sample = rate_quality != "measured";
                Some(WbDailyModelRate {
                    date_ymd,
                    model,
                    display_name,
                    composite_per_m: round4(composite_per_m),
                    r_squared: round4(r2),
                    display_r_squared: round4(disp_r2),
                    sample_count,
                    total_credits: round2(total_credits),
                    api_equiv_usd: round4(api_equiv_usd),
                    usd_per_credit,
                    nominal_multiplier: day_nominal,
                    low_sample,
                    rate_quality,
                })
            })
            .collect();
        daily_model_rates.sort_by(|a, b| {
            a.date_ymd
                .cmp(&b.date_ymd)
                .then_with(|| a.model.cmp(&b.model))
        });

        let active_secs = {
            let mut active_f = 0.0_f64;
            if !req_timestamps.is_empty() {
                req_timestamps
                    .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let mut cluster_span = 0.0_f64;
                let mut cluster_count = 1u32;
                for w in req_timestamps.windows(2) {
                    let dt = w[1] - w[0];
                    if dt <= 300.0 {
                        if dt > 0.0 {
                            cluster_span += dt;
                        }
                        cluster_count = cluster_count.saturating_add(1);
                    } else {
                        active_f += if cluster_count == 1 || cluster_span <= 0.0 {
                            30.0
                        } else {
                            cluster_span
                        };
                        cluster_span = 0.0;
                        cluster_count = 1;
                    }
                }
                active_f += if cluster_count == 1 || cluster_span <= 0.0 {
                    30.0
                } else {
                    cluster_span
                };
            }
            active_f.round() as u64
        };

        let tier_presets = vec![
            WbTierPreset {
                name: "体验版".to_string(),
                credits: 500.0,
            },
            WbTierPreset {
                name: "标准版".to_string(),
                credits: 4000.0,
            },
            WbTierPreset {
                name: "高级版".to_string(),
                credits: 9000.0,
            },
            WbTierPreset {
                name: "旗舰版".to_string(),
                credits: 50000.0,
            },
        ];

        recent.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        recent.truncate(15);
        requests_out.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
        requests_out.truncate(1000);

        let live_sessions: Vec<&SessionRow> = self.sessions.iter().filter(|s| s.deleted_at <= 0).collect();
        let working_sessions = live_sessions.iter().filter(|s| s.status.eq_ignore_ascii_case("working")).count() as u32;
        let latest_session = live_sessions
            .iter()
            .max_by_key(|s| s.last_activity_ms.max(s.updated_ms));
        let latest_request_entry = self
            .requests
            .iter()
            .filter(|(_, r)| r.last_ts_ms > 0)
            .max_by_key(|(_, r)| r.last_ts_ms);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        let mut db_session_status: HashMap<String, String> = HashMap::new();
        for s in &live_sessions {
            let sid = s.id.trim();
            if !sid.is_empty() {
                db_session_status.insert(sid.to_string(), s.status.trim().to_ascii_lowercase());
            }
        }
        let mut active_set: HashSet<String> = HashSet::new();
        for (sid, st) in &db_session_status {
            if st == "working" {
                active_set.insert(sid.clone());
            }
        }
        for (rid, req) in &self.requests {
            if req.terminal
                || self.credits.contains_key(rid)
                || req.last_ts_ms <= 0
                || now_ms - req.last_ts_ms >= 25_000
            {
                continue;
            }
            let sid = req.session_id.trim();
            if sid.is_empty() {
                continue;
            }
            if let Some(db_st) = db_session_status.get(sid) {
                if db_st != "working" {
                    continue;
                }
            }
            active_set.insert(sid.to_string());
        }
        let mut active_session_ids: Vec<String> = active_set.iter().cloned().collect();
        active_session_ids.sort();
        let session_states: HashMap<String, String> = active_session_ids
            .iter()
            .map(|id| (id.clone(), "working".to_string()))
            .collect();

        let (latest_status, raw_latest_model, latest_sid) = if working_sessions > 0 {
            (
                "working".to_string(),
                latest_session.map(|s| s.model.clone()).unwrap_or_default(),
                latest_session.map(|s| s.id.trim().to_string()).unwrap_or_default(),
            )
        } else if let Some((rid, req)) = latest_request_entry {
            let db_allows = db_session_status
                .get(req.session_id.trim())
                .map(|st| st == "working")
                .unwrap_or(true);
            let m = if req.model.is_empty() {
                latest_session.map(|s| s.model.clone()).unwrap_or_default()
            } else {
                req.model.clone()
            };
            let sid = if req.session_id.is_empty() {
                latest_session.map(|s| s.id.trim().to_string()).unwrap_or_default()
            } else {
                req.session_id.trim().to_string()
            };
            if !req.terminal
                && !self.credits.contains_key(rid)
                && now_ms - req.last_ts_ms < 25_000
                && db_allows
            {
                ("working".to_string(), m, sid)
            } else {
                ("completed".to_string(), m, sid)
            }
        } else if let Some(s) = latest_session {
            (s.status.to_lowercase(), s.model.clone(), s.id.trim().to_string())
        } else {
            (String::new(), String::new(), String::new())
        };
        let (latest_model, latest_model_name, _, _) = if raw_latest_model.is_empty() {
            (String::new(), String::new(), None, String::new())
        } else {
            let tl = self
                .session_meta
                .get(&latest_sid)
                .map(|sm| sm.thought_level.as_str());
            self.resolve_model_dim(&raw_latest_model, None, tl)
        };

        let deleted_ids: HashSet<&str> = self
            .sessions
            .iter()
            .filter(|s| s.deleted_at > 0)
            .map(|s| s.id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let mut latest_req_by_sid: HashMap<&str, (&str, i64)> = HashMap::new();
        for (rid, req) in &self.requests {
            let sid = req.session_id.trim();
            if sid.is_empty() {
                continue;
            }
            latest_req_by_sid
                .entry(sid)
                .and_modify(|cur| {
                    if req.last_ts_ms >= cur.1 {
                        *cur = (rid.as_str(), req.last_ts_ms);
                    }
                })
                .or_insert((rid.as_str(), req.last_ts_ms));
        }
        let mut session_last_ts_map: HashMap<&str, i64> = HashMap::new();
        for s in &live_sessions {
            let sid_t = s.id.trim();
            if !sid_t.is_empty() {
                let ts = s.last_activity_ms.max(s.updated_ms);
                session_last_ts_map
                    .entry(sid_t)
                    .and_modify(|cur| *cur = (*cur).max(ts))
                    .or_insert(ts);
            }
        }
        let is_session_interrupted = |sid_t: &str, status: &str, sess_last_ts: i64| -> bool {
            let Some(&latest_intr_opt) = self.interrupted_sessions.get(sid_t) else {
                return false;
            };
            if active_set.contains(sid_t) || status.eq_ignore_ascii_case("working") {
                return false;
            }
            if !status.eq_ignore_ascii_case("completed") {
                return true;
            }
            let Some(intr_ms) = latest_intr_opt else {
                return false;
            };
            if intr_ms < sess_last_ts {
                return false;
            }
            let latest_req_billed = latest_req_by_sid
                .get(sid_t)
                .map(|(rid, _)| self.credits.contains_key(*rid))
                .unwrap_or(false);
            !latest_req_billed
        };

        let mut session_meta_map: HashMap<String, WbSessionMetaOut> = HashMap::new();
        for (sid, sm) in &self.session_meta {
            let sid_t = sid.trim();
            if sid_t.is_empty() || deleted_ids.contains(sid_t) {
                continue;
            }
            let context_limit = if sm.context_size > 0 {
                sm.context_size
            } else {
                sm.context_window
            };
            let sess_last_ts = session_last_ts_map
                .get(sid_t)
                .copied()
                .unwrap_or(sm.last_ts_ms)
                .max(sm.last_ts_ms);
            session_meta_map.insert(
                sid_t.to_string(),
                WbSessionMetaOut {
                    title: sm.title.clone(),
                    workspace_name: sm.workspace_name.clone(),
                    context_used: sm.context_used,
                    context_limit,
                    thought_level: sm.thought_level.clone(),
                    interrupted: is_session_interrupted(sid_t, &sm.status, sess_last_ts),
                    is_automation: sm.is_automation,
                    status: sm.status.clone(),
                },
            );
        }
        for s in &live_sessions {
            let sid_t = s.id.trim();
            if sid_t.is_empty() {
                continue;
            }
            let st = s.status.trim().to_ascii_lowercase();
            let sess_last_ts = s.last_activity_ms.max(s.updated_ms);
            session_meta_map
                .entry(sid_t.to_string())
                .or_insert_with(|| WbSessionMetaOut {
                    interrupted: is_session_interrupted(sid_t, &st, sess_last_ts),
                    status: st,
                    ..Default::default()
                });
        }

        let total_hit_pct = if total_prompt > 0 {
            round2(total_hit as f64 / total_prompt as f64 * 100.0)
        } else {
            0.0
        };

        // A quiet request or a timeout is not proof of task completion.
        let done_until = if active_session_ids.is_empty() && latest_status == "completed"
            && !latest_sid.is_empty() && !session_meta_map.get(&latest_sid).is_some_and(|s|s.interrupted)
        {
            let session = live_sessions.iter().find(|s|s.id.trim()==latest_sid);
            let latest_sid_req_ts = self
                .requests
                .values()
                .filter(|r| r.session_id.trim() == latest_sid && r.last_ts_ms > 0)
                .map(|r| r.last_ts_ms)
                .max();
            let completed = session.filter(|s|s.status.eq_ignore_ascii_case("completed"))
                .map(|s| {
                    let ts = s.last_activity_ms.max(s.updated_ms);
                    match latest_sid_req_ts {
                        Some(req_ts) => ts.min(req_ts.saturating_add(15_000)),
                        None => ts,
                    }
                });
            let billed = latest_request_entry.filter(|(rid,r)|r.session_id.trim()==latest_sid
                && self.credits.contains_key(*rid) && session.is_none())
                .map(|(_,r)|r.last_ts_ms);
            completed.or(billed).filter(|ts| *ts>0 && *ts<=now_ms)
                .map(|ts| ts as f64 / 1000. + crate::providers::antigravity::WORK_DONE_SECS)
        } else { None };
        WorkbuddySummary {
            done_until,
            available: self.root.is_some() && (!self.credits.is_empty() || !self.sessions.is_empty()),
            updated_at: self.updated_at,
            total_credits: round2(total_credits),
            total_requests,
            today_credits: round2(today_credits),
            today_requests,
            working_sessions,
            active_session_ids,
            session_states,
            latest_status,
            latest_model,
            latest_model_name,
            models,
            daily,
            recent,
            requests: requests_out,
            total_prompt_tokens: total_prompt,
            cache_hit_tokens: total_hit,
            completion_tokens: total_comp,
            total_tokens: total_prompt.saturating_add(total_comp),
            cache_hit_pct: total_hit_pct,
            active_secs,
            daily_model_rates,
            tier_presets,
            empirical_base_credits_per_m: empirical_base_credits_per_m.map(round4),
            k_dispersion_pct,
            session_meta_map,
        }
    }

    pub(super) fn signature_of(s: &WorkbuddySummary) -> String {
        format!(
            "{}:{}:{}:{}:{}:{:?}:{:?}:{:?}",
            s.total_requests,
            s.total_credits,
            s.today_credits,
            s.working_sessions,
            s.latest_status,
            s.done_until,
            s.active_session_ids,
            s.models
                .iter()
                .map(|m| (m.model.clone(), m.requests, m.credits))
                .collect::<Vec<_>>()
        )
    }

    pub fn known_models_for_pricing(&self) -> Vec<(String, String, bool)> {
        let mut seen: HashMap<String, (String, bool)> = HashMap::new();
        for (model_id, cfg) in &self.model_cfg {
            let is_free = cfg.nominal_multiplier.map(|m| m <= 0.0).unwrap_or(false);
            let disp = if cfg.display_name.trim().is_empty() {
                model_id.clone()
            } else {
                cfg.display_name.clone()
            };
            seen.insert(model_id.clone(), (disp, is_free));
        }
        for req in self.requests.values() {
            if req.model.trim().is_empty() || seen.contains_key(&req.model) {
                continue;
            }
            let (disp, _, nom) = self.resolve_model_display(&req.model);
            let is_free = nom.map(|m| m <= 0.0).unwrap_or(false);
            seen.insert(req.model.clone(), (disp, is_free));
        }
        seen.into_iter()
            .map(|(id, (disp, is_free))| (id, disp, is_free))
            .collect()
    }

    pub fn invalidate_cache(&self) {
        if let Ok(mut guard) = self.cached_summary.lock() {
            *guard = None;
        }
    }

    pub fn signature(&self) -> String {
        {
            let guard = self.cached_summary.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(ref cached) = *guard {
                return Self::signature_of(cached);
            }
        }
        let s = self.summary();
        Self::signature_of(&s)
    }

    #[allow(dead_code)]
    pub fn to_unified_turns(&self) -> Vec<UnifiedTurn> {
        let session_model_map = self.build_session_model_map();
        let mut out = Vec::with_capacity(self.credits.len());
        for (rid, ce) in &self.credits {
            let meta = self.requests.get(rid);
            let ts_ms = meta
                .map(|m| if m.first_ts_ms > 0 { m.first_ts_ms } else { m.last_ts_ms })
                .filter(|t| *t > 0)
                .unwrap_or(ce.updated_ms);
            let ts = ts_ms as f64 / 1000.0;
            let prompt_tokens = meta.map(|m| m.prompt_tokens).unwrap_or(0);
            let cache_hit_tokens = meta.map(|m| m.cache_hit_tokens).unwrap_or(0).min(prompt_tokens);
            let input_tokens = prompt_tokens.saturating_sub(cache_hit_tokens);
            let output_tokens = meta.map(|m| m.completion_tokens).unwrap_or(0);
            let steps = meta.map(|m| m.steps).unwrap_or(0);
            let session_id = meta
                .map(|m| m.session_id.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ce.session_id.clone());
            let raw_model = meta
                .map(|m| m.model.clone())
                .filter(|m| !m.is_empty())
                .or_else(|| session_model_map.get(session_id.as_str()).map(|s| (*s).to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let sm = self.session_meta.get(&session_id);
            let (model, display_name, nominal_multiplier, _) = self.resolve_model_dim(
                &raw_model,
                meta.map(|m| m.thought_level.as_str()),
                sm.map(|s| s.thought_level.as_str()),
            );
            let persisted_snap = self
                .persisted_wb_nominals
                .get(rid)
                .copied()
                .flatten()
                .filter(|_| {
                    self.persisted_wb_models
                        .get(rid)
                        .map(|m| m == &model)
                        .unwrap_or(false)
                });
            let turn_nominal = persisted_snap.or(nominal_multiplier);
            let routed_model = if is_wb_route_tier(&model) {
                meta.and_then(|m| m.routed_model.clone())
            } else {
                None
            };
            let session_title = sm.map(|s| s.title.clone()).unwrap_or_default();
            let workspace_name = sm
                .map(|s| s.workspace_name.clone())
                .filter(|w| !w.is_empty())
                .or_else(|| {
                    meta.map(|m| m.workspace_fallback.clone())
                        .filter(|w| !w.is_empty())
                })
                .unwrap_or_default();

            out.push(UnifiedTurn {
                ts,
                source: "workbuddy".to_string(),
                pool: "workbuddy".to_string(),
                session_id,
                session_title,
                workspace_name,
                model_id: model,
                display_name,
                input_tokens,
                cache_read_tokens: cache_hit_tokens,
                output_tokens,
                credits: Some(ce.credits),
                steps,
                nominal_multiplier: turn_nominal,
                routed_model,
            });
        }
        out.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
        out
    }
}

/// 用公开费率表为 WB 模型/请求补充 API 等值美元与“1 积分 ≈ $X”。
/// 未匹配到公开单价的模型保持 0 / None，由界面标注“待补全”。

pub fn apply_pricing(summary: &mut WorkbuddySummary, pricing: &PricingCache) {
    let mut rates_cache: HashMap<String, Option<(f64, f64, f64)>> = HashMap::new();
    for m in summary.models.iter_mut() {
        let base = base_model_id(&m.model);
        let rates = *rates_cache
            .entry(base.to_string())
            .or_insert_with(|| lookup_model_rates(pricing, base));
        if let Some((in_r, cr_r, out_r)) = rates {
            let miss = m.prompt_tokens.saturating_sub(m.cache_hit_tokens);
            let usd = (miss as f64 * in_r
                + m.cache_hit_tokens as f64 * cr_r
                + m.completion_tokens as f64 * out_r)
                / 1_000_000.0;
            m.api_equiv_usd = round4(usd);
            m.usd_per_credit = if m.credits > 0.0 {
                Some(round4(usd / m.credits))
            } else {
                None
            };
        }
    }
    for r in summary.requests.iter_mut() {
        let price_key = r
            .routed_model
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&r.model);
        let base = base_model_id(price_key);
        let rates = *rates_cache
            .entry(base.to_string())
            .or_insert_with(|| lookup_model_rates(pricing, base));
        if let Some((in_r, cr_r, out_r)) = rates {
            let miss = r.prompt_tokens.saturating_sub(r.cache_hit_tokens);
            r.api_equiv_usd = round4(
                (miss as f64 * in_r
                    + r.cache_hit_tokens as f64 * cr_r
                    + r.completion_tokens as f64 * out_r)
                    / 1_000_000.0,
            );
        }
    }
}

