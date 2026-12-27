pub(crate) mod filtered;
use crate::config;
use crate::config::{AppConfig, QuotaSnapshot};
use crate::current_snapshot;
use crate::pricing;
use crate::providers;
use crate::providers::antigravity as local_telemetry;
use crate::providers::google_web as api_client;
use crate::providers::workbuddy as workbuddy_telemetry;
use crate::AppState;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
#[tauri::command]
pub(crate) fn get_local_telemetry(
    state: tauri::State<'_, Arc<AppState>>,
    pool: Option<String>,
    window: Option<String>,
) -> local_telemetry::TelemetryPayload {
    let resolved_pool = pool
        .filter(|s| !s.trim().is_empty())
        .or_else(|| state.active_detail_source.lock().ok().and_then(|g| g.clone()))
        .unwrap_or_else(|| "ag_gem".to_string());
    let resolved_window = window
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "5h".to_string());
    state
        .telemetry
        .lock()
        .map(|tel| tel.build_payload(&resolved_pool, &resolved_window))
        .unwrap_or_default()
}

#[tauri::command]
pub(crate) fn get_telemetry_badges(
    state: tauri::State<'_, Arc<AppState>>,
) -> HashMap<String, local_telemetry::PoolBadge> {
    state
        .telemetry
        .lock()
        .map(|tel| tel.build_pool_badges())
        .unwrap_or_default()
}

pub(crate) fn merge_local_work(
    state: &AppState,
    summary: &mut local_telemetry::LiveWorkSummary,
) {
    if let Ok(gem) = state.gemini_desktop.lock() {
        if let Some(gem_pool) = gem.to_pool_live_state() {
            summary.by_source.insert("gem".to_string(), gem_pool);
        }
    }
    if state.config.lock().is_ok_and(|cfg| cfg.show_codex) {
        if let Some(live) = state.codex_local.lock().ok().and_then(|index| index.live.clone()) {
            summary.by_source.insert("codex".to_string(), live);
        }
    }
}

#[tauri::command]
pub(crate) async fn set_gemini_model_alias(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    model_id: String,
    alias: String,
) -> Result<AppConfig, String> {
    let raw_key = model_id
        .trim()
        .strip_prefix("gemini-web-")
        .unwrap_or(model_id.trim())
        .to_ascii_lowercase();
    if raw_key.is_empty() {
        return Err("无效的模型 ID".to_string());
    }
    let clean_alias = alias.trim().to_string();
    let updated = {
        let mut cfg = state.config.lock().map_err(|_| "配置锁已损坏".to_string())?;
        if clean_alias.is_empty() {
            cfg.gemini_model_aliases.remove(&raw_key);
        } else {
            cfg.gemini_model_aliases.insert(raw_key, clean_alias);
        }
        config::save_config(&state.data_dir, &cfg)?;
        cfg.clone()
    };
    let _ = app.emit("config_updated", &updated);
    Ok(updated)
}

#[tauri::command]
pub(crate) async fn trigger_gemini_sync_now(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let enabled = state
        .config
        .lock()
        .map(|c| c.gemini_sync_enabled)
        .unwrap_or(false);
    if !enabled {
        return Ok(false);
    }
    if let Ok(mut st) = state.gemini_sync.lock() {
        st.backoff_until_ts = 0.0;
        st.force_resync = true;
    }
    state.gemini_sync_notify.notify_one();
    Ok(true)
}

#[tauri::command]
pub(crate) async fn get_gemini_sync_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<providers::gemini::GeminiSyncSummary, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let enabled = state_arc
            .config
            .lock()
            .map(|c| c.gemini_sync_enabled)
            .unwrap_or(false);
        let st = state_arc
            .gemini_sync
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        providers::gemini::build_sync_summary(&state_arc.data_dir, enabled, &st)
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_live_work_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<local_telemetry::LiveWorkSummary, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(g) = state_arc.debug_work_override.lock() {
            if let Some(ref ov) = *g {
                return ov.clone();
            }
        }
        let mut summary = state_arc
            .telemetry
            .lock()
            .map(|tel| tel.live_work_summary())
            .unwrap_or_default();
        merge_local_work(&state_arc, &mut summary);
        summary
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_insights_data(
    state: tauri::State<'_, Arc<AppState>>,
    pool: Option<String>,
    window: Option<String>,
    granularity: Option<String>,
) -> Result<local_telemetry::InsightsPayload, String> {
    let state_arc = Arc::clone(&*state);
    let p = pool.unwrap_or_else(|| "all".to_string());
    let w = window.unwrap_or_else(|| "5h".to_string());
    let g = granularity.unwrap_or_else(|| "auto".to_string());
    tauri::async_runtime::spawn_blocking(move || {
        let pool_resets = state_arc
            .cache
            .lock()
            .map(|c| {
                HashMap::from([
                    ("ag_gem", (c.agy.gem_cur_reset_ts, c.agy.gem_wk_reset_ts)),
                    ("ag_cg", (c.agy.cg_cur_reset_ts, c.agy.cg_wk_reset_ts)),
                ])
            })
            .unwrap_or_default();
        let mut payload = state_arc
            .telemetry
            .lock()
            .map(|tel| tel.build_insights_payload(&p, &w, &g, &pool_resets))
            .unwrap_or_default();

        let ov_opt = state_arc
            .debug_work_override
            .lock()
            .ok()
            .and_then(|ov| ov.clone());
        if let Some(ov) = ov_opt {
            for (pid, p_live) in &ov.by_source {
                if let Some(badge) = payload.pool_badges.get_mut(pid) {
                    badge.running_count = p_live.running_count;
                    badge.attention_count = p_live.waiting_count.saturating_add(p_live.stalled_count);
                    badge.burn_rate_tpm = p_live.burn_rate_tpm;
                }
            }
            if let Some(gem_live) = ov.by_source.get("ag_gem") {
                let target_idx = payload
                    .sessions
                    .iter()
                    .position(|s| s.pool == "ag_gem")
                    .or_else(|| (!payload.sessions.is_empty()).then_some(0));
                if let Some(idx) = target_idx {
                    let s = &mut payload.sessions[idx];
                    let is_run = gem_live.top_state == "running";
                    s.work_state = gem_live.top_state.clone();
                    s.action_label = gem_live.top_action.clone();
                    s.state_secs = gem_live.top_state_secs;
                    s.burn_rate_tpm = gem_live.burn_rate_tpm;
                    s.is_active = is_run;
                    if is_run {
                        s.last_output_tps = Some(86.0);
                        if s.context_pct <= 0.0 || s.context_limit == 0 {
                            s.context_tokens = 184_000;
                            s.context_limit = 512_000;
                            s.context_pct = 36.0;
                        }
                    }
                    if let Some(inst) = s.instances.first_mut() {
                        inst.work_state = gem_live.top_state.clone();
                        inst.action_label = gem_live.top_action.clone();
                        inst.state_secs = gem_live.top_state_secs;
                        inst.burn_rate_tpm = gem_live.burn_rate_tpm;
                        inst.is_active = is_run;
                        if is_run {
                            inst.last_output_tps = Some(86.0);
                            if inst.context_pct <= 0.0 || inst.context_limit == 0 {
                                inst.context_tokens = 184_000;
                                inst.context_limit = 512_000;
                                inst.context_pct = 36.0;
                            }
                        }
                    }
                }
            }
        }

        payload
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_pricing_info(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<pricing::PricingCache, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let mut cache = state_arc
            .telemetry
            .lock()
            .map(|tel| tel.get_pricing_info())
            .unwrap_or_default();
        cache.ensure_fx_and_packs();
        if let Ok(wb) = state_arc.workbuddy.lock() {
            let extra = wb.known_models_for_pricing();
            cache.merge_external_models(&extra);
        }
        cache
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn sync_pricing_now(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<pricing::PricingCache, String> {
    let client = {
        let guard = state.http_client.lock().await;
        guard.clone()
    };
    let prev = state.telemetry.lock().ok().map(|t| t.get_pricing_info());
    let mut pricing = pricing::sync_pricing_with_prev(&client, prev.as_ref()).await?;
    pricing.ensure_fx_and_packs();
    let badges = state.telemetry.lock().ok().map(|mut tel| {
        tel.set_pricing(pricing.clone());
        tel.build_pool_badges()
    });
    let wb_updated = state.workbuddy.lock().ok().map(|wb| {
        wb.invalidate_cache();
        let mut s = wb.summary();
        workbuddy_telemetry::apply_pricing(&mut s, &pricing);
        s
    });
    if let Some(s) = wb_updated {
        let _ = app.emit("workbuddy-updated", &s);
    }
    if let Ok(wb) = state.workbuddy.lock() {
        let extra = wb.known_models_for_pricing();
        pricing.merge_external_models(&extra);
    }
    if let Some(b) = badges {
        let _ = app.emit("telemetry-updated", &b);
    }
    let _ = app.emit("pricing-updated", &pricing);
    Ok(pricing)
}

#[tauri::command]
pub(crate) async fn set_qwen_pricing_region(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    region: String,
) -> Result<pricing::PricingCache, String> {
    let clean_region = region.trim().to_ascii_lowercase();
    if clean_region.is_empty() {
        return Err("无效的地域标识".to_string());
    }
    if let Ok(mut cfg) = state.config.lock() {
        cfg.qwen_pricing_region = clean_region.clone();
        let _ = config::save_config(&state.data_dir, &cfg);
    }
    let mut updated = state
        .telemetry
        .lock()
        .map(|mut tel| {
            let mut p = tel.get_pricing_info();
            p.apply_qwen_region(&clean_region);
            tel.set_pricing(p.clone());
            p
        })
        .map_err(|_| "定价锁已损坏".to_string())?;
    updated.ensure_fx_and_packs();
    if let Ok(wb) = state.workbuddy.lock() {
        let extra = wb.known_models_for_pricing();
        updated.merge_external_models(&extra);
    }
    let _ = app.emit("pricing-updated", &updated);
    Ok(updated)
}

pub(crate) async fn try_sync_pricing(app: &AppHandle, state: &Arc<AppState>) -> bool {
    let need = state
        .telemetry
        .lock()
        .map(|t| t.pricing_needs_sync())
        .unwrap_or(false);
    if !need {
        return false;
    }
    let now = api_client::now_unix_secs() as u64;
    let last = state.last_pricing_try_secs.load(Ordering::SeqCst);
    if last > 0 && now.saturating_sub(last) < 1800 {
        return false;
    }
    state.last_pricing_try_secs.store(now, Ordering::SeqCst);
    let client = { state.http_client.lock().await.clone() };
    let prev = state.telemetry.lock().ok().map(|t| t.get_pricing_info());
    match pricing::sync_pricing_with_prev(&client, prev.as_ref()).await {
        Ok(pricing) => {
            let badges = state.telemetry.lock().ok().map(|mut tel| {
                tel.set_pricing(pricing.clone());
                tel.build_pool_badges()
            });
            let wb_updated = state.workbuddy.lock().ok().map(|wb| {
                wb.invalidate_cache();
                let mut s = wb.summary();
                workbuddy_telemetry::apply_pricing(&mut s, &pricing);
                s
            });
            if let Some(s) = wb_updated {
                let _ = app.emit("workbuddy-updated", &s);
            }
            if let Some(b) = badges {
                let _ = app.emit("telemetry-updated", &b);
            }
            let _ = app.emit("pricing-updated", &pricing);
            true
        }
        Err(_) => false,
    }
}

#[tauri::command]
pub(crate) fn export_telemetry_data(
    state: tauri::State<'_, Arc<AppState>>,
    format: String,
) -> Result<String, String> {
    let tel = state
        .telemetry
        .lock()
        .map_err(|_| "遥测状态锁定失败".to_string())?;
    tel.export_data(&format)
}

#[tauri::command]
pub(crate) async fn select_ag_baseline(
    state: tauri::State<'_, Arc<AppState>>, pool: String, model: String, epoch: u32,
) -> Result<(), String> {
    let state = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        state.telemetry.lock().map_err(|_| "校准库不可用")?
            .select_baseline(&state.data_dir, &pool, &model, epoch)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn get_codex_local_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<providers::codex::local::Summary, String> {
    let state = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        if !state.config.lock().map_err(|_| "配置不可用")?.show_codex {
            return Ok(Default::default());
        }
        let mut summary = state.codex_local.lock().map_err(|_| "本地会话索引不可用")?.load()?;
        summary.price_requests(&crate::pricing::load_pricing(&state.data_dir));
        Ok(summary)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(serde::Serialize)]
pub(crate) struct CodexHistory {
    labels: [Option<String>; 2],
    updated_at: f64,
    tracks: [Vec<[f64; 2]>; 2],
    changes: Option<[usize; 2]>,
}

// Curves and full-resolution diagnostics have different retention and precision.
#[tauri::command]
pub(crate) async fn get_codex_history(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<CodexHistory, String> {
    let state = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let c = state.cache.lock().map_err(|_| "额度暂不可用")?.codex.clone();
        let tracks = {
            let history = state.history.lock().map_err(|_| "额度历史暂不可用")?;
            ["codex_5h", "codex_weekly"].map(|key| history.get(key).cloned().unwrap_or_default())
        };
        Ok(CodexHistory {
            labels: [c.cur.map(|_| c.label(false)), c.wk.map(|_| c.label(true))],
            updated_at: c.updated_at,
            tracks,
            changes: crate::quota_log::codex_changes(&state.data_dir, &c),
        })
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn get_quota_snapshot(state: tauri::State<'_, Arc<AppState>>) -> Result<QuotaSnapshot, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || current_snapshot(&state_arc, Vec::new()))
        .await
        .map_err(|e| e.to_string())
}

