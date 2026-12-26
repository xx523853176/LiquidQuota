use super::session_flow::work_state_priority;
use super::*;
use crate::analytics::{
    compute_composite_per_m, fit_three_rates_with_prior, solve_three_weights,
    STANDARD_WEIGHTED_PER_REAL,
};
use crate::config::atomic_write_json;
use crate::pricing::{
    estimate_event_usd_with_pricing, lookup_model_rates, model_rates_with_pricing,
};
use crate::turn_log;
use std::collections::BTreeMap;
use std::fs;
impl super::LocalTelemetry {
    pub fn build_payload(&self, pool_filter: &str, window_key: &str) -> TelemetryPayload {
        let norm_win = match window_key.trim() {
            "today" => "today",
            "7d" | "week" | "weekly" => "7d",
            _ => "5h",
        };
        let now = now_unix_secs();
        let cutoff = match norm_win {
            "today" => today_start_unix_secs(),
            "7d" => now - 7.0 * 86_400.0,
            _ => now - FIVE_HOURS_SECS,
        };
        let norm_pool = normalize_pool_key(pool_filter);

        let filtered: Vec<&TokenEvent> = self
            .events
            .iter()
            .filter(|ev| ev.ts >= cutoff && (norm_pool == "all" || ev.pool == norm_pool))
            .collect();

        if filtered.is_empty() {
            let est_cap = if norm_pool == "all" {
                None
            } else {
                self.build_pool_caps_map(false)
                    .get(norm_pool)
                    .and_then(|c| c.est_capacity_tokens)
            };
            return TelemetryPayload {
                pool: norm_pool.to_string(),
                window: norm_win.to_string(),
                has_data: false,
                est_pool_capacity_tokens: est_cap,
                ..Default::default()
            };
        }

        let mut total_input: u64 = 0;
        let mut total_cache: u64 = 0;
        let mut total_output: u64 = 0;
        let mut total_drops: u32 = 0;
        let mut total_usd: f64 = 0.0;
        let mut latest_ev: Option<&TokenEvent> = None;

        struct ModelAgg {
            pool: String,
            turns: u32,
            input: u64,
            cache: u64,
            output: u64,
            usd: f64,
        }
        let mut by_model: HashMap<String, ModelAgg> = HashMap::new();
        let mut ts_by_pool: HashMap<&str, Vec<f64>> = HashMap::new();

        for ev in &filtered {
            total_input = total_input.saturating_add(ev.input_tokens);
            total_cache = total_cache.saturating_add(ev.cache_read_tokens);
            total_output = total_output.saturating_add(ev.output_tokens);
            if ev.is_cache_drop {
                total_drops = total_drops.saturating_add(1);
            }
            let ev_usd = estimate_event_usd_with_pricing(
                self.pricing.at(ev.ts),
                &ev.model,
                ev.input_tokens,
                ev.cache_read_tokens,
                ev.output_tokens,
            );
            total_usd += ev_usd;

            if latest_ev.map(|cur| ev.ts >= cur.ts).unwrap_or(true) {
                latest_ev = Some(ev);
            }

            let agg = by_model
                .entry(ev.model.clone())
                .or_insert_with(|| ModelAgg {
                    pool: ev.pool.clone(),
                    turns: 0,
                    input: 0,
                    cache: 0,
                    output: 0,
                    usd: 0.0,
                });
            agg.turns = agg.turns.saturating_add(1);
            agg.input = agg.input.saturating_add(ev.input_tokens);
            agg.cache = agg.cache.saturating_add(ev.cache_read_tokens);
            agg.output = agg.output.saturating_add(ev.output_tokens);
            agg.usd += ev_usd;

            ts_by_pool.entry(ev.pool.as_str()).or_default().push(ev.ts);
        }

        let mut active_secs_f = 0.0_f64;
        for ts_list in ts_by_pool.values_mut() {
            ts_list.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            for win in ts_list.windows(2) {
                let dt = win[1] - win[0];
                if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                    active_secs_f += dt;
                }
            }
        }

        let gem = self.window_rates("ag_gem", false, now);
        let cg = self.window_rates("ag_cg", false, now);

        let mut models: Vec<ModelTelemetryRow> = by_model
            .into_iter()
            .map(|(model_id, agg)| {
                let denom = agg.input.saturating_add(agg.cache);
                let hit_pct = if denom > 0 {
                    (agg.cache as f64 / denom as f64) * 100.0
                } else {
                    0.0
                };
                let calib_entry = self.get_model_calib(&agg.pool, &model_id, false);
                let (tokens_per_pct, sample_count) = match calib_entry {
                    Some(c) if is_calib_ready(c.samples, c.sum_pct) && c.sum_weighted > 0.0 => {
                        (Some(c.sum_weighted / c.sum_pct), c.samples)
                    }
                    Some(c) => (None, c.samples),
                    None => (None, 0),
                };
                let rates = if agg.pool == "ag_cg" { &cg } else { &gem };
                let joint = rates.inferred.get(&model_id);
                let tokens_per_pct = tokens_per_pct.or_else(|| joint.map(|j| j.tpp));
                let pool_base = rates.base.as_ref().map(|(tpp, _)| *tpp);
                let est_multiplier = match (pool_base, tokens_per_pct) {
                    (Some(base), Some(tpp)) if base > 0.0 && tpp > 0.0 => Some(base / tpp),
                    _ => None,
                };
                ModelTelemetryRow {
                    display_name: format_model_display_name(&model_id),
                    model_id,
                    pool: agg.pool,
                    turns: agg.turns,
                    input_tokens: agg.input,
                    cache_read_tokens: agg.cache,
                    output_tokens: agg.output,
                    cache_hit_pct: hit_pct,
                    equiv_usd: agg.usd,
                    tokens_per_pct,
                    est_multiplier,
                    sample_count,
                }
            })
            .collect();

        models.sort_by(|a, b| {
            let ta = a
                .input_tokens
                .saturating_add(a.cache_read_tokens)
                .saturating_add(a.output_tokens);
            let tb = b
                .input_tokens
                .saturating_add(b.cache_read_tokens)
                .saturating_add(b.output_tokens);
            tb.cmp(&ta).then_with(|| a.model_id.cmp(&b.model_id))
        });

        let total_tokens = total_input
            .saturating_add(total_cache)
            .saturating_add(total_output);
        let hit_denom = total_input.saturating_add(total_cache);
        let cache_hit_pct = if hit_denom > 0 {
            (total_cache as f64 / hit_denom as f64) * 100.0
        } else {
            0.0
        };
        let latest_context_tokens = latest_ev
            .map(|ev| ev.input_tokens.saturating_add(ev.cache_read_tokens))
            .unwrap_or(0);
        let est_pool_capacity_tokens = if norm_pool == "all" {
            None
        } else {
            self.build_pool_caps_map(false)
                .get(norm_pool)
                .and_then(|c| c.est_capacity_tokens)
        };

        TelemetryPayload {
            pool: norm_pool.to_string(),
            window: norm_win.to_string(),
            has_data: true,
            input_tokens: total_input,
            cache_read_tokens: total_cache,
            output_tokens: total_output,
            total_tokens,
            cache_hit_pct,
            cache_drop_count: total_drops,
            turns: filtered.len() as u32,
            active_secs: active_secs_f.round() as u64,
            latest_context_tokens,
            equiv_usd: total_usd,
            est_pool_capacity_tokens,
            models,
        }
    }

    pub fn build_pool_badges(&self) -> HashMap<String, PoolBadge> {
        self.build_pool_badges_for_window("5h")
    }

    pub fn build_pool_badges_for_window(&self, window_key: &str) -> HashMap<String, PoolBadge> {
        self.build_pool_badges_for_window_with_override(window_key, None)
    }

    pub(super) fn build_pool_badges_for_window_with_override(
        &self,
        window_key: &str,
        pool_override: Option<(&str, Option<f64>)>,
    ) -> HashMap<String, PoolBadge> {
        let now = now_unix_secs();
        let norm_win = normalize_window_key(window_key);
        let cutoff_5m = now - 300.0;
        let flows = self.build_session_flows("all", Some(now - FIVE_HOURS_SECS));

        let event_cutoff = match norm_win {
            "cycle_5h" | "5h" => Some(now - FIVE_HOURS_SECS),
            "today" => Some(today_start_unix_secs()),
            "cycle_7d" | "week" => Some(now - 7.0 * 86_400.0),
            "month" => calendar_start(month_start_ymd()),
            _ => None,
        };
        let ymd_cutoff = match norm_win {
            "cycle_5h" | "5h" | "today" => Some(Local::now().format("%Y-%m-%d").to_string()),
            "cycle_7d" | "week" => Some(week_start_ymd()),
            "month" => Some(month_start_ymd()),
            "year" => Some(year_start_ymd()),
            _ => None,
        };

        struct PoolWinAgg {
            input: u64,
            cache: u64,
            output: u64,
            turns: u32,
            drops: u32,
            usd: f64,
        }
        let mut agg_by_pool: HashMap<&str, PoolWinAgg> = HashMap::from([
            (
                "ag_gem",
                PoolWinAgg {
                    input: 0,
                    cache: 0,
                    output: 0,
                    turns: 0,
                    drops: 0,
                    usd: 0.0,
                },
            ),
            (
                "ag_cg",
                PoolWinAgg {
                    input: 0,
                    cache: 0,
                    output: 0,
                    turns: 0,
                    drops: 0,
                    usd: 0.0,
                },
            ),
        ]);

        if matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week") {
            let default_cut = event_cutoff.unwrap_or(0.0);
            for ev in &self.events {
                let cut = match pool_override {
                    Some((target_pool, Some(ov_cut))) if ev.pool == target_pool => ov_cut,
                    _ => default_cut,
                };
                if ev.ts < cut {
                    continue;
                }
                if let Some(a) = agg_by_pool.get_mut(ev.pool.as_str()) {
                    a.input = a.input.saturating_add(ev.input_tokens);
                    a.cache = a.cache.saturating_add(ev.cache_read_tokens);
                    a.output = a.output.saturating_add(ev.output_tokens);
                    a.turns = a.turns.saturating_add(1);
                    if ev.is_cache_drop {
                        a.drops = a.drops.saturating_add(1);
                    }
                    a.usd += estimate_event_usd_with_pricing(
                        self.pricing.at(ev.ts),
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                }
            }
        } else {
            for rec in &self.history.daily_records {
                if let Some(ref c_ymd) = ymd_cutoff {
                    if rec.date_ymd < *c_ymd {
                        continue;
                    }
                }
                if let Some(a) = agg_by_pool.get_mut(rec.pool.as_str()) {
                    a.input = a.input.saturating_add(rec.input_tokens);
                    a.cache = a.cache.saturating_add(rec.cache_read_tokens);
                    a.output = a.output.saturating_add(rec.output_tokens);
                    a.turns = a.turns.saturating_add(rec.turns);
                    a.drops = a.drops.saturating_add(rec.cache_drop_count);
                    a.usd += rec.equiv_usd;
                }
            }
        }

        let mut burn_5m_by_pool: HashMap<&str, u64> = HashMap::new();
        for ev in &self.events {
            if ev.ts >= cutoff_5m {
                let tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                *burn_5m_by_pool.entry(ev.pool.as_str()).or_insert(0) += tot;
            }
        }

        let mut map = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let mut running_count = 0u32;
            let mut attention_count = 0u32;

            for flow in &flows {
                let mut best_state: Option<&str> = None;
                let mut matched_instance = false;
                for inst in &flow.instances {
                    if inst.pool == pool {
                        matched_instance = true;
                        let replace = best_state
                            .map(|cur| {
                                work_state_priority(&inst.work_state) > work_state_priority(cur)
                            })
                            .unwrap_or(true);
                        if replace {
                            best_state = Some(inst.work_state.as_str());
                        }
                    }
                }
                if !matched_instance && flow.pool == pool {
                    best_state = Some(flow.work_state.as_str());
                }
                if let Some(st) = best_state {
                    match st {
                        "running" => running_count = running_count.saturating_add(1),
                        "waiting_input" | "waiting_approval" | "possibly_stalled" | "stalled" => {
                            attention_count = attention_count.saturating_add(1);
                        }
                        _ => {}
                    }
                }
            }

            let burn_rate_tpm = if running_count > 0 {
                burn_5m_by_pool.get(pool).copied().unwrap_or(0) as f64 / 5.0
            } else {
                0.0
            };

            let a = &agg_by_pool[pool];
            let total_tokens = a.input.saturating_add(a.cache).saturating_add(a.output);
            let hit_den = a.input.saturating_add(a.cache);
            let cache_hit_pct = if hit_den > 0 {
                (a.cache as f64 / hit_den as f64) * 100.0
            } else {
                0.0
            };

            map.insert(
                pool.to_string(),
                PoolBadge {
                    pool: pool.to_string(),
                    has_data: a.turns > 0,
                    total_tokens,
                    cache_hit_pct,
                    equiv_usd: a.usd,
                    cache_drop_count: a.drops,
                    turns: a.turns,
                    running_count,
                    attention_count,
                    burn_rate_tpm,
                },
            );
        }
        map
    }

    #[cfg(test)]
    pub fn build_insights(
        &self,
        pool_filter: &str,
        window_key: &str,
        granularity_key: &str,
    ) -> InsightsPayload {
        self.build_insights_payload(pool_filter, window_key, granularity_key, &HashMap::new())
    }

    pub fn build_insights_payload(
        &self,
        pool_filter: &str,
        window_key: &str,
        granularity_key: &str,
        pool_resets: &HashMap<&str, (Option<f64>, Option<f64>)>,
    ) -> InsightsPayload {
        let norm_pool = normalize_pool_key(pool_filter);
        let norm_win = normalize_window_key(window_key);
        let now = now_unix_secs();

        let use_fine_events = matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week")
            || matches!(granularity_key.trim(), "minute" | "hour");
        let resolved_granularity = match granularity_key.trim() {
            "minute" => "minute",
            "hour" => "hour",
            "day" => "day",
            "month" => "month",
            _ => match norm_win {
                "cycle_5h" | "5h" => "minute",
                "today" => "hour",
                "cycle_7d" | "week" | "month" => "day",
                _ => "month",
            },
        };

        let (event_cutoff, cycle_aligned) = match norm_win {
            "cycle_5h" => {
                if norm_pool != "all" {
                    if let Some(rst) = pool_resets.get(norm_pool).and_then(|r| r.0) {
                        if rst > now {
                            (
                                Some(
                                    crate::quota_log::forecast::agy_start(
                                        &self.data_dir,
                                        norm_pool,
                                        0,
                                        rst,
                                    )
                                    .unwrap_or(rst - FIVE_HOURS_SECS)
                                    .min(now),
                                ),
                                true,
                            )
                        } else {
                            (Some(now - FIVE_HOURS_SECS), false)
                        }
                    } else {
                        (Some(now - FIVE_HOURS_SECS), false)
                    }
                } else {
                    (Some(now - FIVE_HOURS_SECS), false)
                }
            }
            "5h" => (Some(now - FIVE_HOURS_SECS), false),
            "today" => (Some(today_start_unix_secs()), false),
            "cycle_7d" => {
                if norm_pool != "all" {
                    if let Some(rst) = pool_resets.get(norm_pool).and_then(|r| r.1) {
                        if rst > now {
                            (
                                Some(
                                    crate::quota_log::forecast::agy_start(
                                        &self.data_dir,
                                        norm_pool,
                                        1,
                                        rst,
                                    )
                                    .unwrap_or(rst - 7. * 86_400.)
                                    .min(now),
                                ),
                                true,
                            )
                        } else {
                            (Some(now - 7.0 * 86_400.0), false)
                        }
                    } else {
                        (Some(now - 7.0 * 86_400.0), false)
                    }
                } else {
                    (Some(now - 7.0 * 86_400.0), false)
                }
            }
            "week" => (Some(now - 7.0 * 86_400.0), false),
            "month" => (calendar_start(month_start_ymd()), false),
            "year" => (calendar_start(year_start_ymd()), false),
            _ => (None, false),
        };

        let ymd_cutoff = match norm_win {
            "cycle_5h" | "5h" | "today" => Some(Local::now().format("%Y-%m-%d").to_string()),
            "cycle_7d" | "week" => Some(week_start_ymd()),
            "month" => Some(month_start_ymd()),
            "year" => Some(year_start_ymd()),
            _ => None,
        };

        struct ModelAgg {
            pool: String,
            turns: u32,
            input: u64,
            cache: u64,
            output: u64,
            usd: f64,
        }
        let mut by_model: HashMap<String, ModelAgg> = HashMap::new();
        let mut total_in = 0u64;
        let mut total_cr = 0u64;
        let mut total_out = 0u64;
        let mut total_turns = 0u32;
        let mut total_drops = 0u32;
        let mut total_usd = 0.0_f64;
        let mut active_secs = 0u64;

        let sessions = self.build_session_flows(norm_pool, event_cutoff);
        let task_count = sessions.len() as u32;

        if matches!(norm_win, "cycle_5h" | "5h" | "today" | "cycle_7d" | "week") {
            let cut = event_cutoff.unwrap_or(0.0);
            let mut ts_by_pool: HashMap<&str, Vec<f64>> = HashMap::new();
            for ev in &self.events {
                if ev.ts < cut || (norm_pool != "all" && ev.pool != norm_pool) {
                    continue;
                }
                total_in = total_in.saturating_add(ev.input_tokens);
                total_cr = total_cr.saturating_add(ev.cache_read_tokens);
                total_out = total_out.saturating_add(ev.output_tokens);
                total_turns = total_turns.saturating_add(1);
                if ev.is_cache_drop {
                    total_drops = total_drops.saturating_add(1);
                }
                let usd = estimate_event_usd_with_pricing(
                    self.pricing.at(ev.ts),
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                total_usd += usd;
                let agg = by_model
                    .entry(ev.model.clone())
                    .or_insert_with(|| ModelAgg {
                        pool: ev.pool.clone(),
                        turns: 0,
                        input: 0,
                        cache: 0,
                        output: 0,
                        usd: 0.0,
                    });
                agg.turns = agg.turns.saturating_add(1);
                agg.input = agg.input.saturating_add(ev.input_tokens);
                agg.cache = agg.cache.saturating_add(ev.cache_read_tokens);
                agg.output = agg.output.saturating_add(ev.output_tokens);
                agg.usd += usd;
                ts_by_pool.entry(ev.pool.as_str()).or_default().push(ev.ts);
            }
            let mut active_f = 0.0_f64;
            for list in ts_by_pool.values_mut() {
                list.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                for w in list.windows(2) {
                    let dt = w[1] - w[0];
                    if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                        active_f += dt;
                    }
                }
            }
            active_secs = active_f.round() as u64;
        } else {
            for rec in &self.history.daily_records {
                if norm_pool != "all" && rec.pool != norm_pool {
                    continue;
                }
                if let Some(ref c_ymd) = ymd_cutoff {
                    if rec.date_ymd < *c_ymd {
                        continue;
                    }
                }
                total_in = total_in.saturating_add(rec.input_tokens);
                total_cr = total_cr.saturating_add(rec.cache_read_tokens);
                total_out = total_out.saturating_add(rec.output_tokens);
                total_turns = total_turns.saturating_add(rec.turns);
                active_secs = active_secs.saturating_add(rec.active_secs);
                total_drops = total_drops.saturating_add(rec.cache_drop_count);
                total_usd += rec.equiv_usd;
                let agg = by_model
                    .entry(rec.model.clone())
                    .or_insert_with(|| ModelAgg {
                        pool: rec.pool.clone(),
                        turns: 0,
                        input: 0,
                        cache: 0,
                        output: 0,
                        usd: 0.0,
                    });
                agg.turns = agg.turns.saturating_add(rec.turns);
                agg.input = agg.input.saturating_add(rec.input_tokens);
                agg.cache = agg.cache.saturating_add(rec.cache_read_tokens);
                agg.output = agg.output.saturating_add(rec.output_tokens);
                agg.usd += rec.equiv_usd;
            }
        }

        let series = self.build_trend_series(
            norm_pool,
            norm_win,
            resolved_granularity,
            use_fine_events,
            event_cutoff,
            ymd_cutoff.as_deref(),
        );

        let gem = self.window_rates("ag_gem", false, now);
        let cg = self.window_rates("ag_cg", false, now);
        let gem_week = self.window_rates("ag_gem", true, now);
        let cg_week = self.window_rates("ag_cg", true, now);
        let (pool_caps, pool_caps_weekly) = self.build_pool_caps_pair();

        let mut models: Vec<InsightModelRow> = by_model
            .into_iter()
            .map(|(model_id, agg)| {
                let den = agg.input.saturating_add(agg.cache);
                let hit_pct = if den > 0 {
                    (agg.cache as f64 / den as f64) * 100.0
                } else {
                    0.0
                };
                let calib_entry = self.get_model_calib(&agg.pool, &model_id, false);
                let (tokens_per_pct, sample_count, weight_sample_count, solved_w, three_fit) =
                    match calib_entry {
                        Some(c) => {
                            let tpp =
                                if is_calib_ready(c.samples, c.sum_pct) && c.sum_weighted > 0.0 {
                                    Some(c.sum_weighted / c.sum_pct)
                                } else {
                                    None
                                };
                            let sw = solve_three_weights(&c.raw_obs);
                            let prior = lookup_model_rates(&self.pricing, &model_id);
                            let tf = fit_three_rates_with_prior(&c.raw_obs, prior);
                            let valid_raw_cnt = c
                                .raw_obs
                                .iter()
                                .filter(|o| {
                                    o.d_pct.is_finite()
                                        && o.d_pct > 0.0
                                        && (o.d_in > 0.0 || o.d_cr > 0.0 || o.d_out > 0.0)
                                })
                                .count() as u32;
                            (tpp, c.samples, valid_raw_cnt, sw, tf)
                        }
                        None => (None, 0, 0, None, None),
                    };

                let rates = if agg.pool == "ag_cg" { &cg } else { &gem };
                let joint = rates.inferred.get(&model_id);
                let tokens_per_pct = tokens_per_pct.or_else(|| joint.map(|j| j.tpp));
                let base_info = &rates.base;
                let (est_multiplier, is_baseline) = match (base_info, tokens_per_pct) {
                    (Some((base_tpp, base_mid)), Some(tpp)) if *base_tpp > 0.0 && tpp > 0.0 => {
                        let is_base = *base_mid == model_id;
                        let mult = if is_base { 1.0 } else { *base_tpp / tpp };
                        (Some(mult), is_base)
                    }
                    _ => (None, false),
                };

                let (in_weight, cache_weight, out_weight) = match solved_w {
                    Some((iw, cw, ow)) => (Some(iw), Some(cw), Some(ow)),
                    None => (None, None, None),
                };
                let (
                    in_per_m,
                    cache_per_m,
                    out_per_m,
                    composite_per_m,
                    r_squared,
                    display_r_squared,
                    fit_confidence,
                    fit_samples,
                    fit_mode,
                    validation_error,
                    validation_tested,
                    validation_min_samples,
                ) = match joint {
                    Some(j) => (
                        None,
                        None,
                        None,
                        Some(STANDARD_WEIGHTED_PER_REAL * 1_000_000.0 / j.tpp),
                        None,
                        None,
                        String::new(),
                        j.count,
                        "joint".to_string(),
                        None,
                        0,
                        crate::analytics::MIN_THREE_RATE_FIT_SAMPLES + 2,
                    ),
                    None => match three_fit {
                        Some(tf) => {
                            let (ipm, cpm, opm) = if tf.three_rate_reliable {
                                (Some(tf.in_per_m), Some(tf.cache_per_m), Some(tf.out_per_m))
                            } else {
                                (None, None, None)
                            };
                            (
                                ipm,
                                cpm,
                                opm,
                                Some(tf.composite_per_m),
                                Some(tf.r_squared),
                                Some(tf.display_r_squared),
                                tf.confidence,
                                tf.sample_count,
                                tf.fit_mode,
                                tf.holdout_error,
                                tf.holdout_tested,
                                tf.holdout_min_samples,
                            )
                        }
                        None => (
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            String::new(),
                            0,
                            String::new(),
                            None,
                            0,
                            crate::analytics::MIN_THREE_RATE_FIT_SAMPLES + 2,
                        ),
                    },
                };

                let (in_rate, cache_read_rate, out_rate) =
                    model_rates_with_pricing(&self.pricing, &model_id);
                let blended_usd_per_m = compute_composite_per_m(in_rate, cache_read_rate, out_rate);

                let cap_5h_tokens = composite_per_m
                    .filter(|&c| c > 0.0)
                    .map(|c| (100.0 / c) * 1_000_000.0)
                    .or_else(|| {
                        calib_entry
                            .filter(|c| is_calib_ready(c.samples, c.sum_pct))
                            .and_then(|c| {
                                standard_tokens_from_calib(
                                    c,
                                    Some((in_rate, cache_read_rate, out_rate)),
                                )
                            })
                    });
                let price_since = self.pricing.model_since(&model_id, now);
                let recalc_calib_usd_from_obs = |c: &ModelCalibEntry| -> Option<f64> {
                    if !c.raw_obs.is_empty() {
                        let rows: Vec<_> = c
                            .raw_obs
                            .iter()
                            .filter(|o| o.d_pct > 0. && o.ts >= price_since.max(now - 14. * 86400.))
                            .map(|o| PoolCapSample {
                                ts: o.ts,
                                delta_pct: o.d_pct,
                                delta_usd: estimate_event_usd_with_pricing(
                                    self.pricing.at(o.ts),
                                    &model_id,
                                    o.d_in.max(0.).round() as u64,
                                    o.d_cr.max(0.).round() as u64,
                                    o.d_out.max(0.).round() as u64,
                                ),
                                ..Default::default()
                            })
                            .filter(|s| s.delta_usd > 0.)
                            .collect();
                        if let Some(v) =
                            estimate_trimmed_pool_cap(&rows.iter().collect::<Vec<_>>(), false).1
                        {
                            return Some(v);
                        }
                        let total: f64 = rows.iter().map(|r| r.delta_pct).sum();
                        if total >= 2. {
                            return Some(
                                100. * rows.iter().map(|r| r.delta_usd).sum::<f64>() / total,
                            );
                        }
                    }
                    None
                };
                let recalc_calib_usd = |c: &ModelCalibEntry| -> Option<f64> {
                    if let Some(u) = recalc_calib_usd_from_obs(c) {
                        return Some(u);
                    }
                    if price_since == 0. && c.sum_usd > 0.0 && c.sum_pct_usd >= 2.0 {
                        Some((c.sum_usd / c.sum_pct_usd) * 100.0)
                    } else {
                        None
                    }
                };
                let cap_5h_usd = cap_5h_tokens.and_then(|cap_tok| {
                    if let Some(u) = calib_entry
                        .filter(|_| joint.is_none())
                        .and_then(recalc_calib_usd)
                    {
                        Some(u)
                    } else if price_since == 0. && blended_usd_per_m > 0.0 {
                        Some((cap_tok / 1_000_000.0) * blended_usd_per_m)
                    } else {
                        None
                    }
                });
                let usd_per_m_from_5h = match (cap_5h_tokens, cap_5h_usd) {
                    (Some(t5), Some(u5)) if t5 > 0.0 && u5 > 0.0 => Some(u5 / (t5 / 1_000_000.0)),
                    _ => None,
                };
                let resolve_7d_usd = |wc_opt: Option<&ModelCalibEntry>, tok7: f64| -> Option<f64> {
                    if let Some(u) = wc_opt.and_then(recalc_calib_usd_from_obs) {
                        return Some(u);
                    }
                    if price_since > 0. {
                        return None;
                    }
                    let legacy_u = wc_opt.and_then(recalc_calib_usd);
                    if let (Some(u_leg), Some(rate_5h)) = (legacy_u, usd_per_m_from_5h) {
                        let expected_u = (tok7 / 1_000_000.0) * rate_5h;
                        // 若无 7d 原始小票，且旧总账与当前 5h 现价折算偏差超过 35%（典型如官方改价后旧账滞后），改用现价折算
                        if expected_u > 0.0 {
                            let ratio = u_leg / expected_u;
                            if !(0.65..=1.35).contains(&ratio) {
                                return Some(expected_u);
                            }
                        }
                        return Some(u_leg);
                    }
                    if let Some(u_leg) = legacy_u {
                        return Some(u_leg);
                    }
                    if let Some(rate_5h) = usd_per_m_from_5h {
                        Some((tok7 / 1_000_000.0) * rate_5h)
                    } else if price_since == 0. && blended_usd_per_m > 0.0 {
                        Some((tok7 / 1_000_000.0) * blended_usd_per_m)
                    } else {
                        None
                    }
                };

                let effective_ratio_k = pool_caps
                    .get(&agg.pool)
                    .and_then(|p5| {
                        let p7 = pool_caps_weekly.get(&agg.pool)?;
                        let u5 = p5.est_capacity_usd?;
                        let u7 = p7.est_capacity_usd?;
                        if u5 > 0.0 && u7 > 0.0 {
                            Some(u7 / u5)
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        let c5 = pool_caps.get(&agg.pool)?.est_capacity_tokens?;
                        let c7 = pool_caps_weekly.get(&agg.pool)?.est_capacity_tokens?;
                        if c5 > 0.0 && c7 > 0.0 {
                            Some(c7 / c5)
                        } else {
                            None
                        }
                    })
                    .or_else(|| {
                        pool_caps_weekly
                            .get(&agg.pool)
                            .and_then(|pw| pw.ratio_5h_7d_k)
                            .filter(|&k| k > 0.0)
                    });
                let weekly_calib = self.get_model_calib(&agg.pool, &model_id, true);
                let weekly_rates = if agg.pool == "ag_cg" {
                    &cg_week
                } else {
                    &gem_week
                };
                let weekly_joint = weekly_rates.inferred.get(&model_id);
                let cap_7d_samples = weekly_joint
                    .map_or_else(|| weekly_calib.map_or(0, |wc| wc.samples), |j| j.count);
                let prior_wk = lookup_model_rates(&self.pricing, &model_id);
                let weekly_fit = weekly_calib
                    .filter(|wc| is_weekly_calib_ready(wc.samples, wc.sum_pct) && wc.samples >= 6)
                    .and_then(|wc| fit_three_rates_with_prior(&wc.raw_obs, prior_wk))
                    .filter(|wf| wf.composite_per_m > 0.0 && wf.r_squared >= 0.60);
                let (cap_7d_tokens, cap_7d_usd, cap_7d_source) = if let Some(wf) = weekly_fit {
                    let tok7 = (100.0 / wf.composite_per_m) * 1_000_000.0;
                    let usd7 = resolve_7d_usd(weekly_calib, tok7);
                    let samples = weekly_calib.map_or(0, |wc| wc.samples);
                    stabilize_single_model_7d(
                        tok7,
                        usd7,
                        samples,
                        cap_5h_tokens,
                        cap_5h_usd,
                        effective_ratio_k,
                    )
                } else if let Some(wc) = weekly_calib.filter(|wc| {
                    is_weekly_calib_ready(wc.samples, wc.sum_pct) && wc.sum_weighted > 0.0
                }) {
                    let norm_ratios = match (in_per_m, cache_per_m, out_per_m) {
                        (Some(ri), Some(rc), Some(ro))
                            if ri >= 0.0 && rc >= 0.0 && ro >= 0.0 =>
                        {
                            Some((ri, rc, ro))
                        }
                        _ => Some((in_rate, cache_read_rate, out_rate)),
                    };
                    let tok7 = standard_tokens_from_calib(wc, norm_ratios).unwrap_or_else(|| {
                        ((wc.sum_weighted / wc.sum_pct) * 100.0) / STANDARD_WEIGHTED_PER_REAL
                    });
                    let usd7 = resolve_7d_usd(Some(wc), tok7);
                    stabilize_single_model_7d(
                        tok7,
                        usd7,
                        wc.samples,
                        cap_5h_tokens,
                        cap_5h_usd,
                        effective_ratio_k,
                    )
                } else if let Some(j) = weekly_joint {
                    let tok7 = 100.0 * j.tpp / STANDARD_WEIGHTED_PER_REAL;
                    (
                        Some(tok7),
                        resolve_7d_usd(None, tok7),
                        Some("joint".to_string()),
                    )
                } else if let Some(k) = effective_ratio_k {
                    let tok7 = cap_5h_tokens.map(|c5| c5 * k);
                    let usd7 = cap_5h_usd.map(|u5| u5 * k);
                    let src7 = if tok7.is_some() || usd7.is_some() {
                        Some("pool_ratio".to_string())
                    } else {
                        None
                    };
                    (tok7, usd7, src7)
                } else {
                    (None, None, None)
                };

                let series = |entry: Option<&ModelCalibEntry>, week: bool| {
                    let mut days = Vec::new();
                    let Some(c) = entry else { return days };
                    let caps = if week { &pool_caps_weekly } else { &pool_caps };
                    let plan = caps.get(&agg.pool).map(|p| p.plan.as_str()).unwrap_or("");
                    let mut by_day = BTreeMap::<String, usize>::new();
                    let mut samples: Vec<_> = c
                        .raw_obs
                        .iter()
                        .filter(|o| o.ts > 0. && o.ts <= now && o.d_pct > 0.)
                        .map(|o| PoolCapSample {
                            ts: o.ts,
                            delta_pct: o.d_pct,
                            delta_weighted: o.d_in + 0.1 * o.d_cr + 4. * o.d_out,
                            delta_usd: estimate_event_usd_with_pricing(
                                self.pricing.at(o.ts),
                                &model_id,
                                o.d_in.max(0.).round() as u64,
                                o.d_cr.max(0.).round() as u64,
                                o.d_out.max(0.).round() as u64,
                            ),
                            ..Default::default()
                        })
                        .collect();
                    samples.sort_by(|a, b| a.ts.total_cmp(&b.ts));
                    for (i, s) in samples.iter().enumerate() {
                        by_day.insert(unix_secs_to_ymd(s.ts), i + 1);
                    }
                    let mut prev = 0;
                    for (date, end) in by_day {
                        let ts = samples[end - 1].ts;
                        let cutoff = self
                            .pricing
                            .model_since(&model_id, ts)
                            .max(ts - 14. * 86400.);
                        let obs: Vec<_> =
                            samples[..end].iter().filter(|s| s.ts >= cutoff).collect();
                        let count = end - prev;
                        prev = end;
                        if obs.len() < 5 {
                            continue;
                        }
                        let (tok, usd) = estimate_trimmed_pool_cap(&obs, week);
                        if tok.is_none() && usd.is_none() {
                            continue;
                        }
                        days.push(DailyCapPoint {
                            date_ymd: date,
                            plan: plan.into(),
                            samples: count as u32,
                            window_samples: obs.len() as u32,
                            est_capacity_tokens: tok.map(|v| v / STANDARD_WEIGHTED_PER_REAL),
                            est_capacity_usd: usd,
                        });
                    }
                    let key = format!("model:{}:{}:{}", agg.pool, week, model_id);
                    crate::quota_log::ledger::restore_series(
                        &self.data_dir,
                        &key,
                        plan,
                        &unix_secs_to_ymd(now),
                        &mut days,
                    );
                    days
                };
                InsightModelRow {
                    daily_series: series(calib_entry, false),
                    weekly_series: series(weekly_calib, true),
                    display_name: format_model_display_name(&model_id),
                    model_id,
                    pool: agg.pool,
                    turns: agg.turns,
                    input_tokens: agg.input,
                    cache_read_tokens: agg.cache,
                    output_tokens: agg.output,
                    cache_hit_pct: hit_pct,
                    equiv_usd: agg.usd,
                    tokens_per_pct,
                    est_multiplier,
                    is_baseline,
                    sample_count,
                    in_weight,
                    cache_weight,
                    out_weight,
                    weight_sample_count,
                    in_per_m,
                    cache_per_m,
                    out_per_m,
                    composite_per_m,
                    r_squared,
                    display_r_squared,
                    fit_confidence,
                    fit_samples,
                    fit_mode,
                    validation_error,
                    validation_tested,
                    validation_min_samples,
                    cap_5h_tokens,
                    cap_5h_usd,
                    cap_7d_tokens,
                    cap_7d_usd,
                    cap_7d_source,
                    cap_7d_samples,
                    latest_obs_ts: joint.map(|j| j.latest).or_else(|| {
                        calib_entry.and_then(|c| {
                            c.raw_obs
                                .iter()
                                .filter(|o| o.d_pct > 0.0 && o.ts > 0.0)
                                .map(|o| o.ts)
                                .fold(None, |acc: Option<f64>, t| {
                                    Some(acc.map_or(t, |m| m.max(t)))
                                })
                        })
                    }),
                }
            })
            .collect();

        models.sort_by(|a, b| {
            let ta = a
                .input_tokens
                .saturating_add(a.cache_read_tokens)
                .saturating_add(a.output_tokens);
            let tb = b
                .input_tokens
                .saturating_add(b.cache_read_tokens)
                .saturating_add(b.output_tokens);
            tb.cmp(&ta).then_with(|| a.model_id.cmp(&b.model_id))
        });

        let total_tokens = total_in.saturating_add(total_cr).saturating_add(total_out);
        let hit_denom = total_in.saturating_add(total_cr);
        let cache_hit_pct = if hit_denom > 0 {
            (total_cr as f64 / hit_denom as f64) * 100.0
        } else {
            0.0
        };

        let badge_override = if cycle_aligned && norm_pool != "all" {
            Some((norm_pool, event_cutoff))
        } else {
            None
        };

        let turn_details = {
            let details_cutoff = event_cutoff;
            let pool_opt = if norm_pool == "all" {
                None
            } else {
                Some(norm_pool)
            };
            let db_turns = turn_log::query_unified_turns(&self.data_dir, details_cutoff, pool_opt);

            type TurnDedupKey = (i64, String, String, u64, u64, u64);
            let mut dedup: HashMap<TurnDedupKey, (usize, InsightTurnRow)> = HashMap::new();

            let make_short = |sid: &str| -> String {
                let root_id = self
                    .child_to_parent
                    .get(sid)
                    .map(|s| s.as_str())
                    .unwrap_or(sid);
                let s: String = root_id.chars().take(4).collect();
                if s.is_empty() {
                    String::new()
                } else {
                    format!("#{s}")
                }
            };

            for t in db_turns {
                if t.source != "antigravity" && t.pool != "ag_gem" && t.pool != "ag_cg" {
                    continue;
                }
                let ts_ms = (t.ts * 1000.0).round() as i64;
                let key: TurnDedupKey = (
                    ts_ms,
                    t.model_id.clone(),
                    t.pool.clone(),
                    t.input_tokens,
                    t.cache_read_tokens,
                    t.output_tokens,
                );
                let hit_den = t.input_tokens.saturating_add(t.cache_read_tokens);
                let hit_pct = if hit_den > 0 {
                    (t.cache_read_tokens as f64 / hit_den as f64) * 100.0
                } else {
                    0.0
                };
                let usd = estimate_event_usd_with_pricing(
                    self.pricing.at(t.ts),
                    &t.model_id,
                    t.input_tokens,
                    t.cache_read_tokens,
                    t.output_tokens,
                );
                let sid_len = t.session_id.len();
                let row = InsightTurnRow {
                    ts: t.ts,
                    model_id: t.model_id,
                    pool: t.pool,
                    session_short: make_short(&t.session_id),
                    input_tokens: t.input_tokens,
                    cache_read_tokens: t.cache_read_tokens,
                    output_tokens: t.output_tokens,
                    cache_hit_pct: (hit_pct * 100.0).round() / 100.0,
                    equiv_usd: (usd * 10000.0).round() / 10000.0,
                    is_cache_drop: t.cache_read_tokens == 0
                        && t.input_tokens >= CACHE_DROP_INPUT_THRESHOLD,
                };
                match dedup.get_mut(&key) {
                    Some((old_len, old_row)) if sid_len > *old_len => {
                        *old_len = sid_len;
                        *old_row = row;
                    }
                    None => {
                        dedup.insert(key, (sid_len, row));
                    }
                    _ => {}
                }
            }

            for ev in &self.events {
                if !details_cutoff.map(|c| ev.ts >= c).unwrap_or(true) {
                    continue;
                }
                if norm_pool != "all" && ev.pool != norm_pool {
                    continue;
                }
                let ts_ms = (ev.ts * 1000.0).round() as i64;
                let key: TurnDedupKey = (
                    ts_ms,
                    ev.model.clone(),
                    ev.pool.clone(),
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
                let sid_len = ev.session_id.len();
                let should_insert = match dedup.get(&key) {
                    None => true,
                    Some((old_len, _)) => sid_len > *old_len,
                };
                if should_insert {
                    let hit_den = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    let hit_pct = if hit_den > 0 {
                        (ev.cache_read_tokens as f64 / hit_den as f64) * 100.0
                    } else {
                        0.0
                    };
                    let usd = estimate_event_usd_with_pricing(
                        self.pricing.at(ev.ts),
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                    dedup.insert(
                        key,
                        (
                            sid_len,
                            InsightTurnRow {
                                ts: ev.ts,
                                model_id: ev.model.clone(),
                                pool: ev.pool.clone(),
                                session_short: make_short(&ev.session_id),
                                input_tokens: ev.input_tokens,
                                cache_read_tokens: ev.cache_read_tokens,
                                output_tokens: ev.output_tokens,
                                cache_hit_pct: (hit_pct * 100.0).round() / 100.0,
                                equiv_usd: (usd * 10000.0).round() / 10000.0,
                                is_cache_drop: ev.is_cache_drop,
                            },
                        ),
                    );
                }
            }

            let mut rows: Vec<InsightTurnRow> = dedup.into_values().map(|(_, row)| row).collect();
            rows.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
            if rows.len() > 1000 {
                rows.truncate(1000);
            }
            rows
        };

        InsightsPayload {
            pool: norm_pool.to_string(),
            window: norm_win.to_string(),
            granularity: resolved_granularity.to_string(),
            cycle_aligned,
            has_data: total_turns > 0,
            input_tokens: total_in,
            cache_read_tokens: total_cr,
            output_tokens: total_out,
            total_tokens,
            cache_hit_pct,
            cache_drop_count: total_drops,
            turns: total_turns,
            active_secs,
            equiv_usd: total_usd,
            task_count,
            series,
            sessions,
            models,
            pool_caps,
            pool_caps_weekly,
            pool_badges: self.build_pool_badges_for_window_with_override(norm_win, badge_override),
            turn_details,
        }
    }

    pub(super) fn build_trend_series(
        &self,
        norm_pool: &str,
        norm_win: &str,
        granularity: &str,
        use_fine_events: bool,
        event_cutoff: Option<f64>,
        ymd_cutoff: Option<&str>,
    ) -> Vec<TrendBucket> {
        let mut buckets: BTreeMap<i64, TrendBucket> = BTreeMap::new();

        if matches!(granularity, "minute" | "hour") || (use_fine_events && granularity == "day") {
            let cut = event_cutoff.unwrap_or_else(|| now_unix_secs() - FOURTEEN_DAYS_SECS);
            let step_secs: i64 = match granularity {
                "minute" => {
                    if norm_win == "5h" || norm_win == "cycle_5h" {
                        900
                    } else {
                        1800
                    }
                }
                "hour" => 3600,
                _ => 86_400,
            };

            for ev in &self.events {
                if ev.ts < cut || (norm_pool != "all" && ev.pool != norm_pool) {
                    continue;
                }
                let key = if granularity == "day" {
                    let ymd = unix_secs_to_ymd(ev.ts);
                    NaiveDate::parse_from_str(&ymd, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .and_then(|ndt| Local.from_local_datetime(&ndt).earliest())
                        .map(|dt| dt.timestamp())
                        .unwrap_or((ev.ts as i64 / 86_400) * 86_400)
                } else {
                    (ev.ts as i64 / step_secs) * step_secs
                };

                let (label, full_label) = DateTime::<Utc>::from_timestamp(key, 0)
                    .map(|dt| {
                        let ldt = dt.with_timezone(&Local);
                        match granularity {
                            "minute" | "hour" => (
                                ldt.format("%H:%M").to_string(),
                                ldt.format("%m-%d %H:%M").to_string(),
                            ),
                            _ => (
                                ldt.format("%m-%d").to_string(),
                                ldt.format("%Y-%m-%d").to_string(),
                            ),
                        }
                    })
                    .unwrap_or_default();

                let b = buckets.entry(key).or_insert_with(|| TrendBucket {
                    label,
                    full_label,
                    ts: key as f64,
                    ..Default::default()
                });
                b.input_tokens = b.input_tokens.saturating_add(ev.input_tokens);
                b.cache_read_tokens = b.cache_read_tokens.saturating_add(ev.cache_read_tokens);
                b.output_tokens = b.output_tokens.saturating_add(ev.output_tokens);
                b.total_tokens = b
                    .input_tokens
                    .saturating_add(b.cache_read_tokens)
                    .saturating_add(b.output_tokens);
                b.equiv_usd += estimate_event_usd_with_pricing(
                    self.pricing.at(ev.ts),
                    &ev.model,
                    ev.input_tokens,
                    ev.cache_read_tokens,
                    ev.output_tokens,
                );
            }
        } else {
            let mut str_buckets: BTreeMap<String, TrendBucket> = BTreeMap::new();
            for rec in &self.history.daily_records {
                if norm_pool != "all" && rec.pool != norm_pool {
                    continue;
                }
                if let Some(c_ymd) = ymd_cutoff {
                    if rec.date_ymd.as_str() < c_ymd {
                        continue;
                    }
                }
                let (key, label, full_label) = if granularity == "month" {
                    let ym: String = rec.date_ymd.chars().take(7).collect();
                    (ym.clone(), ym.clone(), ym)
                } else {
                    let lbl = rec.date_ymd.get(5..).unwrap_or(&rec.date_ymd).to_string();
                    (rec.date_ymd.clone(), lbl, rec.date_ymd.clone())
                };
                let b = str_buckets.entry(key).or_insert_with(|| TrendBucket {
                    label,
                    full_label,
                    ts: 0.0,
                    ..Default::default()
                });
                b.input_tokens = b.input_tokens.saturating_add(rec.input_tokens);
                b.cache_read_tokens = b.cache_read_tokens.saturating_add(rec.cache_read_tokens);
                b.output_tokens = b.output_tokens.saturating_add(rec.output_tokens);
                b.total_tokens = b
                    .input_tokens
                    .saturating_add(b.cache_read_tokens)
                    .saturating_add(b.output_tokens);
                b.equiv_usd += rec.equiv_usd;
            }
            return str_buckets
                .into_values()
                .map(|mut b| {
                    let den = b.input_tokens.saturating_add(b.cache_read_tokens);
                    b.cache_hit_pct = if den > 0 {
                        (b.cache_read_tokens as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    b
                })
                .collect();
        }

        buckets
            .into_values()
            .map(|mut b| {
                let den = b.input_tokens.saturating_add(b.cache_read_tokens);
                b.cache_hit_pct = if den > 0 {
                    (b.cache_read_tokens as f64 / den as f64) * 100.0
                } else {
                    0.0
                };
                b
            })
            .collect()
    }

    pub fn export_data(&self, format: &str) -> Result<String, String> {
        let exports_dir = self.data_dir.join("exports");
        fs::create_dir_all(&exports_dir).map_err(|e| format!("创建导出目录失败: {e}"))?;
        let ts_id = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let fmt = format.trim().to_ascii_lowercase();

        if fmt == "json" {
            let out_path = exports_dir.join(format!("telemetry_{ts_id}.json"));
            let payload = serde_json::json!({
                "exported_at": now_unix_secs(),
                "daily_records": self.history.daily_records,
                "daily_pool_caps": self.history.daily_pool_caps,
            });
            atomic_write_json(&out_path, &payload)?;
            return Ok(out_path.to_string_lossy().to_string());
        }

        let out_path = exports_dir.join(format!("telemetry_{ts_id}.csv"));
        let mut csv = String::from(
            "date_ymd,tool,pool,model,turns,input_tokens,cache_read_tokens,output_tokens,active_secs,cache_drop_count,equiv_usd\n",
        );
        let mut sorted = self.history.daily_records.clone();
        sorted.sort_by(|a, b| {
            a.date_ymd
                .cmp(&b.date_ymd)
                .then_with(|| a.pool.cmp(&b.pool))
                .then_with(|| a.model.cmp(&b.model))
        });
        for r in sorted {
            let safe_model = r.model.replace(',', "_");
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{:.4}\n",
                r.date_ymd,
                r.tool,
                r.pool,
                safe_model,
                r.turns,
                r.input_tokens,
                r.cache_read_tokens,
                r.output_tokens,
                r.active_secs,
                r.cache_drop_count,
                r.equiv_usd
            ));
        }
        fs::write(&out_path, csv.as_bytes()).map_err(|e| format!("写入 CSV 失败: {e}"))?;
        Ok(out_path.to_string_lossy().to_string())
    }
}

/// 按给定三项比例（优先 5h 已拟合系数，否则官方单价比例）将模型观测归一化到
/// 统一标准配比（95% 缓存命中、1% 输出）下的满池 Token 容量；缺失原始样本或比例无效时
/// 回退 `sum_weighted / sum_pct * 100 / STANDARD_WEIGHTED_PER_REAL`。
pub(super) fn standard_tokens_from_calib(
    c: &ModelCalibEntry,
    ratios: Option<(f64, f64, f64)>,
) -> Option<f64> {
    if let Some((r_in, r_cr, r_out)) = ratios {
        if r_in.is_finite()
            && r_cr.is_finite()
            && r_out.is_finite()
            && r_in >= 0.0
            && r_cr >= 0.0
            && r_out >= 0.0
        {
            let denom = 0.0495 * r_in + 0.9405 * r_cr + 0.01 * r_out;
            if denom > 1e-12 {
                let mut obs_pct = 0.0_f64;
                let mut obs_std_tokens = 0.0_f64;
                for o in &c.raw_obs {
                    if o.d_pct.is_finite() && o.d_pct > 0.0 {
                        obs_pct += o.d_pct;
                        obs_std_tokens += (r_in * o.d_in.max(0.0)
                            + r_cr * o.d_cr.max(0.0)
                            + r_out * o.d_out.max(0.0))
                            / denom;
                    }
                }
                if obs_pct > 0.0 && obs_std_tokens > 0.0 {
                    return Some((obs_std_tokens / obs_pct) * 100.0);
                }
            }
        }
    }
    if c.sum_pct > 0.0 && c.sum_weighted > 0.0 {
        Some(((c.sum_weighted / c.sum_pct) * 100.0) / STANDARD_WEIGHTED_PER_REAL)
    } else {
        None
    }
}

/// 单模型 7d 小样本平滑收缩与偏离保护：
/// 当直接观测样本 < 15 且具备有效 5h 基准与池级 7d/5h 倍率 K 时，
/// 若偏离先验超出 [0.45, 2.2]，视为噪声失真直接回退 pool_ratio；
/// 否则按池级同权重 8.0 进行收缩融合。
pub(super) fn stabilize_single_model_7d(
    direct_tok7: f64,
    direct_usd7: Option<f64>,
    wc_samples: u32,
    cap_5h_tokens: Option<f64>,
    cap_5h_usd: Option<f64>,
    effective_ratio_k: Option<f64>,
) -> (Option<f64>, Option<f64>, Option<String>) {
    if wc_samples >= 15 {
        return (Some(direct_tok7), direct_usd7, Some("direct".to_string()));
    }
    let (Some(c5), Some(k)) = (
        cap_5h_tokens.filter(|&v| v.is_finite() && v > 0.0),
        effective_ratio_k.filter(|&v| v.is_finite() && v > 0.0),
    ) else {
        return (Some(direct_tok7), direct_usd7, Some("direct".to_string()));
    };
    let prior_tok7 = c5 * k;
    let prior_usd7 = cap_5h_usd.filter(|&v| v.is_finite() && v > 0.0).map(|u| u * k);
    let ratio = direct_tok7 / prior_tok7;
    if !(0.45..=2.2).contains(&ratio) {
        return (Some(prior_tok7), prior_usd7, Some("pool_ratio".to_string()));
    }
    let n = wc_samples as f64;
    let w = 8.0_f64;
    let tok7 = (n * direct_tok7 + w * prior_tok7) / (n + w);
    let usd7 = match (direct_usd7, prior_usd7) {
        (Some(du), Some(pu)) => Some((n * du + w * pu) / (n + w)),
        (Some(du), None) if direct_tok7 > 0.0 => Some(du * (tok7 / direct_tok7)),
        (None, Some(pu)) if prior_tok7 > 0.0 => Some(pu * (tok7 / prior_tok7)),
        _ => None,
    };
    (Some(tok7), usd7, Some("direct".to_string()))
}

#[cfg(test)]
mod tests {
    use super::{stabilize_single_model_7d, standard_tokens_from_calib};
    use crate::analytics::{RawCalibObs, STANDARD_WEIGHTED_PER_REAL};
    use crate::providers::antigravity::ModelCalibEntry;

    #[test]
    fn standard_tokens_normalizes_high_cache_obs_accurately() {
        // 真实比例 1 : 0.04 : 5.1，观测样本为 99% 缓存命中、1% 输出
        let total = 1_000_000.0_f64;
        let d_in = total * 0.0099;
        let d_cr = total * 0.9801;
        let d_out = total * 0.01;
        // 假设标准配比下每百万 Token 耗点 = 1.0 => denom = 0.0495*1 + 0.9405*0.04 + 0.01*5.1 = 0.13812
        let denom = 0.0495 * 1.0 + 0.9405 * 0.04 + 0.01 * 5.1;
        let d_pct = (1.0 * d_in + 0.04 * d_cr + 5.1 * d_out) / denom * 1e-6 * 100.0;
        let entry = ModelCalibEntry {
            sum_weighted: d_in + 0.1 * d_cr + 4.0 * d_out,
            sum_pct: d_pct,
            samples: 5,
            raw_obs: vec![RawCalibObs {
                d_in,
                d_cr,
                d_out,
                d_pct,
                ts: 1_750_000_000.0,
            }],
            ..Default::default()
        };
        let got = standard_tokens_from_calib(&entry, Some((1.0, 0.04, 5.1))).unwrap();
        let expected = 1_000_000.0;
        let rel_err = (got / expected - 1.0).abs();
        assert!(rel_err < 0.01, "got={got} expected={expected} rel_err={rel_err}");
    }

    #[test]
    fn standard_tokens_falls_back_to_weighted_when_no_raw_obs() {
        let entry = ModelCalibEntry {
            sum_weighted: 1_835_500.0,
            sum_pct: 10.0,
            samples: 5,
            raw_obs: vec![],
            ..Default::default()
        };
        let got = standard_tokens_from_calib(&entry, Some((1.0, 0.1, 4.0))).unwrap();
        let expected = ((1_835_500.0 / 10.0) * 100.0) / STANDARD_WEIGHTED_PER_REAL;
        assert!((got - expected).abs() < 1e-6);
    }

    #[test]
    fn small_sample_7d_rejects_extreme_low_outlier() {
        // Helium 类：5h = 109.3M / $20.18，K = 5.5 => prior_tok7 = 601.15M, prior_usd7 = $110.99
        // direct = 190.2M (ratio = 1.74 / 5.5 ≈ 0.316 < 0.45)，samples = 4 => 回退 pool_ratio
        let (tok, usd, src) = stabilize_single_model_7d(
            190.2,
            Some(35.14),
            4,
            Some(109.3),
            Some(20.18),
            Some(5.5),
        );
        assert_eq!(src.as_deref(), Some("pool_ratio"));
        assert!((tok.unwrap() - 109.3 * 5.5).abs() < 1e-6);
        assert!((usd.unwrap() - 20.18 * 5.5).abs() < 1e-6);
    }

    #[test]
    fn small_sample_7d_blends_moderate_deviation() {
        // samples = 6, prior = 500, direct = 400 (ratio = 0.8 在 [0.45, 2.2] 内)
        let (tok, usd, src) = stabilize_single_model_7d(
            400.0,
            Some(80.0),
            6,
            Some(100.0),
            Some(20.0),
            Some(5.0),
        );
        assert_eq!(src.as_deref(), Some("direct"));
        let expected_tok = (6.0 * 400.0 + 8.0 * 500.0) / 14.0;
        let expected_usd = (6.0 * 80.0 + 8.0 * 100.0) / 14.0;
        assert!((tok.unwrap() - expected_tok).abs() < 1e-6);
        assert!((usd.unwrap() - expected_usd).abs() < 1e-6);
    }

    #[test]
    fn sufficient_samples_7d_trusts_direct() {
        let (tok, usd, src) = stabilize_single_model_7d(
            190.2,
            Some(35.14),
            15,
            Some(109.3),
            Some(20.18),
            Some(5.5),
        );
        assert_eq!(src.as_deref(), Some("direct"));
        assert_eq!(tok, Some(190.2));
        assert_eq!(usd, Some(35.14));
    }
}
