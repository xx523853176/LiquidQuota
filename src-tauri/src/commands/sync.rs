use crate::cdp;
use crate::config::QuotaSnapshot;
use crate::providers::antigravity as local_telemetry;
use crate::providers::google_web as api_client;
use crate::providers::workbuddy as workbuddy_billing;
use crate::providers::workbuddy as workbuddy_telemetry;
use crate::scheduler;
use crate::scheduler::{TARGET_AGY, TARGET_CODEX, TARGET_GEM, TARGET_STUDIO};
use crate::window_ops;
use crate::{
    clear_debug_mock_state, commit_snapshot, compute_dock_height, compute_notch_width,
    current_snapshot, drain_pending_refresh, edge_gap_for_material, enabled_refresh_mask,
    enabled_source_count, get_user_idle_secs, preserve_untargeted_channel_states,
    record_refresh_outcome, reset_refresh_backoff,
    run_refresh_inner, shaped_for_mode, AppState, RefreshGuard, DOCK_W, FULL_W, NOTCH_H,
};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
#[derive(Clone, Serialize)]
pub(crate) struct PoolRefreshStatus {
    id: String,
    family: String,
    state: String,
    last_refresh_ts: f64,
}

#[derive(Clone, Serialize)]
pub(crate) struct RefreshSchedStatus {
    mode: String,
    refresh_seconds: i64,
    pools: Vec<PoolRefreshStatus>,
    progress: crate::sync_progress::Progress,
    backoff_until_ts: f64,
    codex_account: String,
    google_login: bool,
    wb_login: bool,
}

#[tauri::command]
pub(crate) fn get_refresh_sched_status(state: tauri::State<'_, Arc<AppState>>) -> RefreshSchedStatus {
    let (refresh_seconds, enabled_mask) = {
        let cfg = state.config.lock().map(|c| c.clone()).unwrap_or_default();
        (cfg.refresh_seconds, enabled_refresh_mask(&cfg))
    };
    let now = api_client::now_unix_secs();
    let idle = get_user_idle_secs();

    let mut pools = Vec::new();
    let mut backoff_until_ts = 0.0;
    if let Ok(sched) = state.refresh_sched.lock() {
        backoff_until_ts = sched.backoff_until_ts;
        let fg_mask = sched.last_fg_mask;
        for (target, id, family) in [
            (TARGET_GEM, "gem", "W"),
            (TARGET_AGY, "agy", "L"),
            (TARGET_STUDIO, "studio", "W"),
            (TARGET_CODEX, "codex", "W"),
        ] {
            if enabled_mask & target == 0 {
                continue;
            }
            let (last_refresh_ts, fg_seen_ts) = sched
                .pool(target)
                .map(|p| (p.last_refresh_ts, p.last_fg_seen_ts))
                .unwrap_or((0.0, 0.0));
            let matched = fg_mask & target != 0;
            let sticky = !matched
                && fg_seen_ts > 0.0
                && (now - fg_seen_ts) <= scheduler::FOREGROUND_STICKY_SECS;

            let pool_state = if refresh_seconds == 0 {
                "manual"
            } else if refresh_seconds > 0 {
                "fixed"
            } else if family == "W" {
                if matched && idle < scheduler::FOREGROUND_ACTIVE_IDLE_SECS {
                    "fast"
                } else if matched {
                    "hold"
                } else if sticky {
                    "sticky"
                } else if idle >= scheduler::AWAY_IDLE_SECS {
                    "away"
                } else {
                    "steady"
                }
            } else if matched && idle < scheduler::FOREGROUND_ACTIVE_IDLE_SECS {
                "fg_fast"
            } else if matched {
                "hold"
            } else if idle >= scheduler::AWAY_IDLE_SECS {
                "local_away"
            } else {
                "local"
            };

            pools.push(PoolRefreshStatus {
                id: id.to_string(),
                family: family.to_string(),
                state: pool_state.to_string(),
                last_refresh_ts,
            });
        }
    }

    let mode = if refresh_seconds == 0 {
        "manual"
    } else if refresh_seconds > 0 {
        "fixed"
    } else {
        "adaptive"
    };
    RefreshSchedStatus {
        mode: mode.to_string(),
        refresh_seconds,
        pools,
        backoff_until_ts,
        progress: state.sync_progress.lock().map(|p| p.clone()).unwrap_or_default(),
        codex_account: if enabled_mask & TARGET_CODEX != 0
            && state.last_channels.lock().is_ok_and(|ch| ch.codex == "已直连" && ch.codex_err.is_empty())
        {
            state.cache.lock().map(|c| c.codex.account_hint.clone()).unwrap_or_default()
        } else { String::new() },
        google_login: state.login_watching.load(Ordering::SeqCst),
        wb_login: state.wb_login_watching.load(Ordering::SeqCst),
    }
}

#[tauri::command]
pub(crate) async fn get_workbuddy_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<workbuddy_telemetry::WorkbuddySummary, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let enabled = state_arc
            .config
            .lock()
            .map(|c| c.show_workbuddy)
            .unwrap_or(false);
        if !enabled {
            return workbuddy_telemetry::WorkbuddySummary::default();
        }
        let pricing = state_arc
            .telemetry
            .lock()
            .map(|t| t.get_pricing_info())
            .unwrap_or_default();
        if let Ok(mut wb) = state_arc.workbuddy.lock() {
            let mut s = wb.summary();
            if s.updated_at <= 0.0 {
                wb.scan();
                s = wb.summary();
            }
            workbuddy_telemetry::apply_pricing(&mut s, &pricing);
            return s;
        }
        workbuddy_telemetry::WorkbuddySummary::default()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_wb_billing(
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<workbuddy_billing::WbBilling, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        state_arc
            .wb_billing
            .lock()
            .map(|b| b.clone())
            .unwrap_or_default()
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn refresh_wb_billing(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<workbuddy_billing::WbBilling, String> {
    sync_wb_billing(&app, &state, false).await
}

// Manual and periodic refresh share one writer and the same cache/event path.
pub(crate) async fn sync_wb_billing(
    app: &AppHandle,
    state: &Arc<AppState>,
    periodic: bool,
) -> Result<workbuddy_billing::WbBilling, String> {
    let _guard = state.wb_refresh_lock.try_lock().map_err(|_| "正在同步 WorkBuddy 积分")?;
    if state.wb_login_watching.load(Ordering::SeqCst) {
        return Err("正在登录 WorkBuddy，请等待登录完成".into());
    }
    if periodic && !workbuddy_billing::has_saved_session(&state.data_dir) {
        return Err("尚未登录 WorkBuddy 账号".into());
    }
    let data_dir = state.data_dir.clone();
    let progress = crate::sync_progress::reporter(app);
    match workbuddy_billing::fetch_billing(&state.http_client, &data_dir, progress).await {
        Ok(b) => {
            if let Ok(mut g) = state.wb_billing.lock() {
                *g = b.clone();
            }
            let _ = app.emit("wb-billing-updated", &b);
            crate::sync_progress::finish(app, "wb", "积分已更新");
            Ok(b)
        }
        Err(e) => {
            let prev = state
                .wb_billing
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let next = workbuddy_billing::save_error_billing(&data_dir, &prev, &e);
            if let Ok(mut g) = state.wb_billing.lock() {
                *g = next.clone();
            }
            let _ = app.emit("wb-billing-updated", &next);
            crate::sync_progress::finish(app, "wb", if next.logged_in { "查询失败" } else { "需登录" });
            Err(e)
        }
    }
}

#[tauri::command]
pub(crate) fn open_wb_login(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let wait_msg = "请在新打开的 WorkBuddy 登录窗口完成登录，成功后会自动同步积分余额与到期批次".to_string();
    if state
        .wb_login_watching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(wait_msg);
    }
    // Block a new billing fetch before opening the browser. An already-running
    // fetch must finish before we can replace its session.
    if state.wb_refresh_lock.try_lock().is_err() {
        state.wb_login_watching.store(false, Ordering::SeqCst);
        return Err("WorkBuddy 积分正在同步，请稍后再登录".into());
    }
    let _ = app.emit("wb-login-status", "opening");
    let (child, port) = match workbuddy_billing::open_login_window(&state.data_dir) {
        Ok(v) => v,
        Err(e) => {
            state.wb_login_watching.store(false, Ordering::SeqCst);
            let _ = app.emit("wb-login-status", "error");
            return Err(e);
        }
    };
    let _ = app.emit("wb-login-status", "waiting");
    let app_bg = app.clone();
    let state_bg = Arc::clone(&*state);
    tauri::async_runtime::spawn(async move {
        let _guard = RefreshGuard(&state_bg.wb_login_watching);
        let data_dir = state_bg.data_dir.clone();
        let app_status = app_bg.clone();
        match workbuddy_billing::watch_and_capture_billing(
            child,
            port,
            &data_dir,
            move |st| {
                let _ = app_status.emit("wb-login-status", st);
            },
        )
        .await
        {
            Ok(workbuddy_billing::WbLoginOutcome::Cancelled) => {
                let _ = app_bg.emit("wb-login-status", "cancelled");
            }
            Ok(workbuddy_billing::WbLoginOutcome::Captured(b)) => {
                if let Ok(mut g) = state_bg.wb_billing.lock() {
                    *g = b.clone();
                }
                let _ = app_bg.emit("wb-billing-updated", &b);
                let _ = app_bg.emit("wb-login-status", "done");
            }
            Err(e) => {
                let prev = state_bg
                    .wb_billing
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                let next = workbuddy_billing::save_error_billing(&data_dir, &prev, &e);
                if let Ok(mut g) = state_bg.wb_billing.lock() {
                    *g = next.clone();
                }
                let _ = app_bg.emit("wb-billing-updated", &next);
                let _ = app_bg.emit("wb-login-status", "error");
            }
        }
    });
    Ok(wait_msg)
}

#[tauri::command]
pub(crate) async fn refresh_quota(
    app: AppHandle,
    codex_only: Option<bool>,
    source: Option<String>,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    if codex_only != Some(true) && source.is_none() {
        reset_refresh_backoff(&state);
    }
    let mask = state
        .config
        .lock()
        .map(|c| enabled_refresh_mask(&c))
        .unwrap_or(0);
    let mask = match source.as_deref() {
        Some("gem") => mask & TARGET_GEM,
        Some("agy") => mask & TARGET_AGY,
        Some("studio") => mask & TARGET_STUDIO,
        Some("codex") => mask & TARGET_CODEX,
        Some(_) => return Err("未知数据源".into()),
        None if codex_only == Some(true) => mask & TARGET_CODEX,
        None => mask,
    };
    Ok(run_refresh_inner(&app, &state, mask, true).await)
}

#[tauri::command]
pub(crate) fn apply_debug_mock_snapshot(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    snapshot: QuotaSnapshot,
) -> Result<(), String> {
    state.debug_mock_active.store(true, Ordering::SeqCst);
    if let Ok(mut g) = state.debug_mock_snapshot.lock() {
        *g = Some(snapshot.clone());
    }
    let _ = app.emit("quota-updated", &snapshot);
    Ok(())
}

fn build_debug_work_summary(mode: &str) -> Result<local_telemetry::LiveWorkSummary, String> {
    let mut by_source = HashMap::new();
    by_source.insert(
        "ag_cg".to_string(),
        local_telemetry::PoolLiveState {
            pool: "ag_cg".to_string(),
            top_state: "idle".to_string(),
            ..Default::default()
        },
    );

    let (gem_pool, summary) = match mode {
        "running" => {
            let tip = "模拟运行任务 · 思考输出 · 42K/m".to_string();
            let pool_st = local_telemetry::PoolLiveState {
                pool: "ag_gem".to_string(),
                top_state: "running".to_string(),
                running_count: 1,
                waiting_count: 0,
                stalled_count: 0,
                just_done_count: 0,
                top_action: "思考输出".to_string(),
                top_state_secs: 6,
                active_model: "Neon".to_string(),
                burn_rate_tpm: 42_000.0,
                tooltip_lines: vec![tip.clone()],
            };
            let sum = local_telemetry::LiveWorkSummary {
                running_count: 1,
                attention_count: 0,
                just_done_count: 0,
                error_streak_count: 0,
                total_burn_rate_tpm: 42_000.0,
                top_state: "running".to_string(),
                top_action: "思考输出".to_string(),
                top_state_secs: 6,
                top_title: "模拟运行任务".to_string(),
                tooltip_lines: vec![tip],
                by_source: HashMap::new(),
            };
            (pool_st, sum)
        }
        "waiting_approval" => {
            let tip = "模拟审批任务 · 等待审批 25s".to_string();
            let pool_st = local_telemetry::PoolLiveState {
                pool: "ag_gem".to_string(),
                top_state: "waiting_approval".to_string(),
                running_count: 0,
                waiting_count: 1,
                stalled_count: 0,
                just_done_count: 0,
                top_action: "等待审批".to_string(),
                top_state_secs: 25,
                active_model: "Neon".to_string(),
                burn_rate_tpm: 0.0,
                tooltip_lines: vec![tip.clone()],
            };
            let sum = local_telemetry::LiveWorkSummary {
                running_count: 0,
                attention_count: 1,
                just_done_count: 0,
                error_streak_count: 0,
                total_burn_rate_tpm: 0.0,
                top_state: "waiting_approval".to_string(),
                top_action: "等待审批".to_string(),
                top_state_secs: 25,
                top_title: "模拟审批任务".to_string(),
                tooltip_lines: vec![tip],
                by_source: HashMap::new(),
            };
            (pool_st, sum)
        }
        "stalled" => {
            let tip = "模拟卡顿任务 · 响应卡顿 128s".to_string();
            let pool_st = local_telemetry::PoolLiveState {
                pool: "ag_gem".to_string(),
                top_state: "stalled".to_string(),
                running_count: 0,
                waiting_count: 0,
                stalled_count: 1,
                just_done_count: 0,
                top_action: "响应卡顿".to_string(),
                top_state_secs: 128,
                active_model: "Neon".to_string(),
                burn_rate_tpm: 0.0,
                tooltip_lines: vec![tip.clone()],
            };
            let sum = local_telemetry::LiveWorkSummary {
                running_count: 0,
                attention_count: 1,
                just_done_count: 0,
                error_streak_count: 0,
                total_burn_rate_tpm: 0.0,
                top_state: "stalled".to_string(),
                top_action: "响应卡顿".to_string(),
                top_state_secs: 128,
                top_title: "模拟卡顿任务".to_string(),
                tooltip_lines: vec![tip],
                by_source: HashMap::new(),
            };
            (pool_st, sum)
        }
        "just_done" => {
            let tip = "模拟完成任务 · 已完成 (12s前)".to_string();
            let pool_st = local_telemetry::PoolLiveState {
                pool: "ag_gem".to_string(),
                top_state: "just_done".to_string(),
                running_count: 0,
                waiting_count: 0,
                stalled_count: 0,
                just_done_count: 1,
                top_action: "已完成".to_string(),
                top_state_secs: 12,
                active_model: String::new(),
                burn_rate_tpm: 0.0,
                tooltip_lines: vec![tip.clone()],
            };
            let sum = local_telemetry::LiveWorkSummary {
                running_count: 0,
                attention_count: 0,
                just_done_count: 1,
                error_streak_count: 0,
                total_burn_rate_tpm: 0.0,
                top_state: "just_done".to_string(),
                top_action: "已完成".to_string(),
                top_state_secs: 12,
                top_title: "模拟完成任务".to_string(),
                tooltip_lines: vec![tip],
                by_source: HashMap::new(),
            };
            (pool_st, sum)
        }
        _ => return Err(format!("不支持的模拟工作态: {mode}")),
    };

    by_source.insert("ag_gem".to_string(), gem_pool);
    let mut out = summary;
    out.by_source = by_source;
    Ok(out)
}

#[tauri::command]
pub(crate) async fn toggle_debug_preview_all(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    enable: bool,
) -> Result<bool, String> {
    window_ops::close_debug_preview_windows(&app);
    if !enable {
        return Ok(false);
    }

    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    let (enabled_count, mat, scheme) = state
        .config
        .lock()
        .map(|cfg| {
            (
                enabled_source_count(&cfg),
                cfg.window_material.clone(),
                cfg.color_scheme.clone(),
            )
        })
        .unwrap_or_else(|_| (3, "liquid_glass".to_string(), "system".to_string()));
    let full_h = state
        .full_height
        .lock()
        .map(|h| (*h).clamp(240.0, 520.0))
        .unwrap_or(340.0);
    let dock_h = state
        .dock_height
        .lock()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_else(|| compute_dock_height(enabled_count, mat != "liquid_glass"));
    let notch_w = state
        .notch_width
        .lock()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_else(|| compute_notch_width(enabled_count));

    let mon_opt = app
        .get_webview_window("main")
        .and_then(|w| {
            w.current_monitor()
                .ok()
                .flatten()
                .or_else(|| w.primary_monitor().ok().flatten())
        })
        .or_else(|| app.primary_monitor().ok().flatten());
    let (scale, mx, my, mw, mh) = if let Some(ref mon) = mon_opt {
        let s = mon.scale_factor();
        let wa = mon.work_area();
        (
            s,
            wa.position.x as f64 / s,
            wa.position.y as f64 / s,
            wa.size.width as f64 / s,
            wa.size.height as f64 / s,
        )
    } else {
        (1.0, 0.0, 0.0, 1280.0, 800.0)
    };

    let main_center_x = app
        .get_webview_window("main")
        .and_then(|w| {
            let s = mon_opt.as_ref().map(|m| m.scale_factor()).unwrap_or(1.0);
            let pos = w.outer_position().ok()?;
            let sz = w.outer_size().ok()?;
            Some((pos.x as f64 + sz.width as f64 * 0.5) / s)
        })
        .unwrap_or(mx + mw * 0.5);

    let targets: Vec<(&str, &str, f64, f64)> = match cur_mode.as_str() {
        "full" => vec![
            ("debug_preview_dock", "dock-right", DOCK_W, dock_h),
            ("debug_preview_notch", "notch", notch_w, NOTCH_H),
        ],
        "dock-right" | "dock-left" => vec![
            ("debug_preview_full", "full", FULL_W, full_h),
            ("debug_preview_notch", "notch", notch_w, NOTCH_H),
        ],
        _ => vec![
            ("debug_preview_full", "full", FULL_W, full_h),
            ("debug_preview_dock", "dock-right", DOCK_W, dock_h),
        ],
    };

    let gap = edge_gap_for_material(&mat);
    for (lbl, pmode, w, h) in targets {
        let (tx, ty) = match pmode {
            "notch" => (mx + (mw - w) * 0.5, my + gap),
            "dock-right" => (mx + mw - w - gap, my + (mh - h) * 0.5),
            _ => {
                let raw_x = if main_center_x < mx + mw * 0.5 {
                    mx + mw * 0.65 - w * 0.5
                } else {
                    mx + mw * 0.35 - w * 0.5
                };
                let max_x = (mx + mw - w - DOCK_W - gap - 20.0).max(mx + 16.0);
                let px = raw_x.clamp(mx + 16.0, max_x);
                let min_y = my + NOTCH_H + gap + 16.0;
                let max_y = (my + mh - h - 16.0).max(min_y);
                let py = (my + (mh - h) * 0.5).clamp(min_y, max_y);
                (px, py)
            }
        };

        let win = tauri::WebviewWindowBuilder::new(
            &app,
            lbl,
            tauri::WebviewUrl::App(format!("index.html?preview_mode={pmode}").into()),
        )
        .title(format!("同屏预览 - {pmode}"))
        .inner_size(w, h)
        .position(tx, ty)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .shadow(false)
        .visible(true)
        .build()
        .map_err(|e| format!("创建同屏预览窗口({pmode})失败: {e}"))?;

        #[cfg(target_os = "windows")]
        {
            window_ops::apply_window_material(&win, &mat, shaped_for_mode(&mat, pmode), &scheme);
            window_ops::set_window_rect_logical(&win, tx, ty, w, h, scale);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = (&win, scale);
    }

    Ok(true)
}

#[tauri::command]
pub(crate) fn apply_debug_work_state(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    mode: String,
) -> Result<local_telemetry::LiveWorkSummary, String> {
    let trimmed = mode.trim();
    if trimmed.is_empty() || trimmed == "clear" {
        if let Ok(mut g) = state.debug_work_override.lock() {
            *g = None;
        }
        let mut real = state
            .telemetry
            .lock()
            .map(|tel| tel.live_work_summary())
            .unwrap_or_default();
        crate::merge_local_work(&state, &mut real);
        let _ = app.emit("work-status-updated", &real);
        return Ok(real);
    }

    let summary = build_debug_work_summary(trimmed)?;
    if let Ok(mut g) = state.debug_work_override.lock() {
        *g = Some(summary.clone());
    }
    let _ = app.emit("work-status-updated", &summary);
    Ok(summary)
}

#[tauri::command]
pub(crate) fn apply_debug_glass_tuning(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    tuning: Option<serde_json::Value>,
) -> Result<(), String> {
    if let Ok(mut g) = state.debug_glass_tuning.lock() {
        *g = tuning.clone();
    }
    let _ = app.emit("glass-tuning-updated", &tuning);
    Ok(())
}

#[tauri::command]
pub(crate) fn get_debug_glass_tuning(
    state: tauri::State<'_, Arc<AppState>>,
) -> Option<serde_json::Value> {
    state
        .debug_glass_tuning
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

#[tauri::command]
pub(crate) fn clear_debug_mock(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    clear_debug_mock_state(&app, &state);
    if let Ok(mut g) = state.debug_work_override.lock() {
        *g = None;
    }
    if let Ok(mut g) = state.debug_glass_tuning.lock() {
        *g = None;
    }
    let _ = app.emit("glass-tuning-updated", Option::<serde_json::Value>::None);
    window_ops::close_debug_preview_windows(&app);
    let mut real_work = state
        .telemetry
        .lock()
        .map(|tel| tel.live_work_summary())
        .unwrap_or_default();
    crate::merge_local_work(&state, &mut real_work);
    let _ = app.emit("work-status-updated", &real_work);
    let real_snap = current_snapshot(&state, Vec::new());
    let _ = app.emit("quota-updated", &real_snap);
    Ok(real_snap)
}

async fn calibrate_all_inner(app: &AppHandle, state: &Arc<AppState>) -> QuotaSnapshot {
    if state
        .refreshing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return current_snapshot(state, Vec::new());
    }
    let guard = RefreshGuard(&state.refreshing);
    let _ = app.emit("quota-syncing", ());

    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let mut cache = state
        .cache
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let mut history = state
        .history
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    let progress = crate::sync_progress::reporter(app);
    let mut snapshot = api_client::calibrate_all_cdp(
        &state.cdp_lock,
        &state.data_dir,
        &cfg,
        &mut cache,
        &mut history,
        |id, msg| progress(id, msg),
    )
    .await;

    let targets = enabled_refresh_mask(&cfg) & !TARGET_CODEX;
    preserve_untargeted_channel_states(state, &cache, &mut snapshot, targets);
    let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, targets, true);
    let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
    crate::sync_progress::finish_quota(app, targets, &committed);
    drop(guard);
    drain_pending_refresh(app, state);
    committed
}

#[tauri::command]
pub(crate) async fn calibrate_all(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    clear_debug_mock_state(&app, &state);
    Ok(calibrate_all_inner(&app, &state).await)
}

#[tauri::command]
pub(crate) fn open_login_browser(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<String, String> {
    let wait_msg = "请在打开的浏览器完成登录，登完后将自动原地同步并收窗".to_string();
    if state
        .login_watching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        let _ = app.emit("login-status", "waiting");
        return Ok(wait_msg);
    }

    let _ = app.emit("login-status", "opening");
    let (mut child, port) = match cdp::open_login_browser(&state.data_dir) {
        Ok(v) => v,
        Err(e) => {
            state.login_watching.store(false, Ordering::SeqCst);
            let _ = app.emit("login-status", "error");
            return Err(e);
        }
    };

    let _ = app.emit("login-status", "waiting");

    let app_bg = app.clone();
    let state_bg = Arc::clone(&*state);
    tauri::async_runtime::spawn(async move {
        let _watch_guard = RefreshGuard(&state_bg.login_watching);
        let data_dir = state_bg.data_dir.clone();
        let mut consecutive_ready: u8 = 0;

        for _ in 0..500 {
            let child_exited = matches!(child.try_wait(), Ok(Some(_)));
            if child_exited {
                let dir_check = data_dir.clone();
                let running = tauri::async_runtime::spawn_blocking(move || {
                    cdp::has_profile_browser_running(&dir_check)
                })
                .await
                .unwrap_or(false);
                if !running {
                    if consecutive_ready == 0 {
                        let dir_prune = data_dir.clone();
                        let _ = tauri::async_runtime::spawn_blocking(move || {
                            cdp::prune_browser_profile(&dir_prune);
                        });
                        let _ = app_bg.emit("login-status", "cancelled");
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let _ = app_bg.emit("login-status", "calibrating");
                    for _ in 0..150 {
                        if !state_bg.refreshing.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let _ = calibrate_all_inner(&app_bg, &state_bg).await;
                    let dir_prune = data_dir.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        cdp::prune_browser_profile(&dir_prune);
                    });
                    let _ = app_bg.emit("login-status", "done");
                    return;
                }
            }
            if cdp::check_login_ready_on_port(port).await {
                consecutive_ready += 1;
                if consecutive_ready >= 2 {
                    let _ = app_bg.emit("login-status", "calibrating");
                    let _ = app_bg.emit("quota-syncing", ());
                    let _ = app_bg.emit("calibrate-progress", "检测到登录完成，正在收起登录窗口...");

                    // 登完立刻优雅关闭可视登录窗口，释放 browser_profile 文件锁后转后台无头静默校准
                    cdp::close_browser_on_port(port).await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        let _ = child.kill();
                        let _ = child.wait();
                    })
                    .await;
                    tokio::time::sleep(Duration::from_millis(350)).await;

                    for _ in 0..150 {
                        if !state_bg.refreshing.load(Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    let _ = calibrate_all_inner(&app_bg, &state_bg).await;
                    let dir_prune = data_dir.clone();
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        cdp::prune_browser_profile(&dir_prune);
                    });
                    let _ = app_bg.emit("login-status", "done");
                    return;
                }
            } else {
                consecutive_ready = 0;
            }

            tokio::time::sleep(Duration::from_millis(1200)).await;
        }

        let _ = app_bg.emit("login-status", "done");
    });

    Ok(wait_msg)
}

