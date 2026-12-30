use crate::config;
use crate::config::{AppConfig, QuotaSnapshot};
use crate::providers;
use crate::window_ops;
use crate::{
    current_snapshot, enabled_refresh_mask, enabled_source_count, hide_toast_internal,
    resize_dock_or_notch, run_refresh_inner, AppState,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};
#[tauri::command]
pub(crate) fn get_config(state: tauri::State<'_, Arc<AppState>>) -> AppConfig {
    let mut cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    cfg.auto_start = config::is_windows_autostart_enabled();
    cfg
}

#[tauri::command]
pub(crate) fn save_config(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    mut new_config: AppConfig,
) -> Result<AppConfig, String> {
    new_config.alpha_pct = new_config.alpha_pct.clamp(30, 100);
    if new_config.refresh_seconds < 0 {
        new_config.refresh_seconds = -1;
    } else if new_config.refresh_seconds > 0 {
        new_config.refresh_seconds = new_config.refresh_seconds.clamp(60, 3600);
    }
    if new_config.theme.is_empty() {
        new_config.theme = "charcoal".to_string();
    }
    if !matches!(
        new_config.window_material.as_str(),
        "liquid_glass" | "acrylic" | "mica" | "blur"
    ) {
        new_config.window_material = "liquid_glass".to_string();
    }
    if !matches!(new_config.color_scheme.as_str(), "system" | "dark" | "light") {
        new_config.color_scheme = "system".to_string();
    }
    if !matches!(new_config.currency.as_str(), "USD" | "CNY" | "JPY") {
        new_config.currency = "USD".to_string();
    }
    if !matches!(new_config.currency_mode.as_str(), "auto" | "unified") {
        new_config.currency_mode = "auto".to_string();
    }
    let def_src = config::default_source_currencies();
    for (k, v) in def_src {
        let entry = new_config.source_currencies.entry(k).or_insert(v.clone());
        if !matches!(entry.as_str(), "USD" | "CNY" | "JPY") {
            *entry = v;
        }
    }
    if new_config.screenshot_hotkey.trim().is_empty() {
        new_config.screenshot_hotkey = "Ctrl+Shift+S".to_string();
    }
    let old_cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    // 保留实时窗口位置、高度、当前形态与主卡片趋势时间窗，防止设置窗口覆盖
    new_config.x = old_cfg.x;
    new_config.y = old_cfg.y;
    new_config.last_mode = old_cfg.last_mode.clone();
    new_config.sparkline_window = old_cfg.sparkline_window.clone();
    new_config.ignored_update_version = old_cfg.ignored_update_version.clone();
    let live_full_h = state
        .full_height
        .lock()
        .ok()
        .map(|h| h.clamp(220.0, crate::MAX_FULL_H))
        .filter(|h| h.is_finite());
    new_config.full_height = old_cfg
        .full_height
        .filter(|h| h.is_finite())
        .map(|h| h.clamp(220.0, crate::MAX_FULL_H))
        .or(live_full_h);

    if new_config.auto_start != old_cfg.auto_start
        || new_config.auto_start != config::is_windows_autostart_enabled()
    {
        config::set_windows_autostart(new_config.auto_start)?;
    }

    let old_count = enabled_source_count(&old_cfg);
    let new_count = enabled_source_count(&new_config);

    config::save_config(&state.data_dir, &new_config)?;
    if let Ok(mut g) = state.config.lock() {
        *g = new_config.clone();
    }
    let close_detail = state.active_detail_source.lock().is_ok_and(|mut active| {
        if active.as_deref().is_some_and(|id| !crate::source_enabled(&new_config, id)) {
            *active = None;
            return true;
        }
        false
    });
    if close_detail {
        let _ = window_ops::hide_detail_popup(&app);
    }

    if old_cfg.show_codex && !new_config.show_codex {
        if let Ok(mut index) = state.codex_local.lock() {
            *index = Default::default();
        }
    }

    if !old_cfg.gemini_sync_enabled && new_config.gemini_sync_enabled {
        state.gemini_sync_notify.notify_one();
    } else if old_cfg.gemini_sync_enabled && !new_config.gemini_sync_enabled {
        state.gemini_sync_epoch.fetch_add(1, Ordering::SeqCst);
        state.gemini_sync_cancel.notify_waiters();
        let summary_opt = state.gemini_sync.lock().ok().map(|mut st| {
            st.syncing = false;
            providers::gemini::build_sync_summary(&state.data_dir, false, &st)
        });
        if let Some(summary) = summary_opt {
            let _ = app.emit("gemini-sync-updated", &summary);
        }
    }

    if new_config.always_on_top != old_cfg.always_on_top {
        if !new_config.always_on_top {
            state.temp_unpinned.store(false, Ordering::Relaxed);
        }
        if let Ok(guard) = state.tray_topmost.lock() {
            if let Some(ref item) = *guard {
                let _ = item.set_checked(new_config.always_on_top);
            }
        }
        if let Some(win) = app.get_webview_window("main") {
            let w_clone = win.clone();
            let top = new_config.always_on_top;
            let _ = app.run_on_main_thread(move || {
                window_ops::set_window_topmost(&w_clone, top);
            });
        }
    }

    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    if new_count != old_count {
        if let Ok(mut dh) = state.dock_height.lock() {
            *dh = None;
        }
        if let Ok(mut nw) = state.notch_width.lock() {
            *nw = None;
        }
        if matches!(cur_mode.as_str(), "dock-right" | "dock-left") {
            if let Some(win) = app.get_webview_window("main") {
                resize_dock_or_notch(&win, &state, &cur_mode, new_count);
            }
        }
    }

    let mat_changed = new_config.window_material != old_cfg.window_material;
    let scheme_changed = new_config.color_scheme != old_cfg.color_scheme;
    if mat_changed {
        hide_toast_internal(&app, &state);
    }
    let snap = current_snapshot(&state, Vec::new());
    if mat_changed || scheme_changed {
        let mat = new_config.window_material.clone();
        let scheme = new_config.color_scheme.clone();
        let switched_glass_native = mat_changed
            && ((old_cfg.window_material == "liquid_glass")
                != (new_config.window_material == "liquid_glass"));
        if switched_glass_native {
            if let Ok(mut dh) = state.dock_height.lock() {
                *dh = None;
            }
            if let Ok(mut nw) = state.notch_width.lock() {
                *nw = None;
            }
        }
        let app_m = app.clone();
        let state_m = Arc::clone(&*state);
        let mat_m = mat.clone();
        let scheme_m = scheme.clone();
        let cur_mode_m = cur_mode.clone();
        let cfg_emit = new_config.clone();
        let _ = app.run_on_main_thread(move || {
            #[cfg(target_os = "windows")]
            window_ops::refresh_all_windows_material(
                &app_m,
                &state_m,
                &mat_m,
                &scheme_m,
                &cur_mode_m,
                mat_changed,
            );
            #[cfg(not(target_os = "windows"))]
            let _ = &state_m;
            if mat_changed && matches!(cur_mode_m.as_str(), "dock-left" | "dock-right") {
                if let Some(wm) = app_m.get_webview_window("main") {
                    resize_dock_or_notch(&wm, &state_m, &cur_mode_m, new_count);
                }
            }
            if !mat_changed && mat_m == "mica" {
                let is_light = window_ops::resolve_is_light_theme(&scheme_m);
                let mica_bg = window_ops::resolve_mica_bg_css(&state_m, is_light);
                let _ = app_m.emit_to("toast", "mica-tint", &mica_bg);
            }
            if mat_changed {
                let _ = app_m.emit("material-changed", &mat_m);
            }
            let _ = app_m.emit("config-updated", &cfg_emit);
        });
    } else {
        let _ = app.emit("config-updated", &new_config);
    }

    let _ = app.emit("quota-updated", &snap);

    let need_gem_backfill = !old_cfg.show_gemini
        && new_config.show_gemini
        && !state.data_dir.join("api_session.json").is_file();
    let need_ag_gem_backfill = !old_cfg.show_ag_gemini
        && new_config.show_ag_gemini
        && !state.data_dir.join("agy_session.json").is_file();
    let need_ag_cg_backfill = !old_cfg.show_ag_cg
        && new_config.show_ag_cg
        && !state.data_dir.join("agy_session.json").is_file();
    let need_studio_backfill = !old_cfg.show_studio
        && new_config.show_studio
        && !state.data_dir.join("aistudio_session.json").is_file();

    let mut backfill_mask = 0;
    if (need_gem_backfill || need_ag_gem_backfill || need_ag_cg_backfill || need_studio_backfill)
        && crate::cdp::has_login_cookies(&state.data_dir)
    {
        backfill_mask = enabled_refresh_mask(&new_config);
    }
    if new_config.show_codex && !old_cfg.show_codex {
        backfill_mask |= crate::scheduler::TARGET_CODEX;
    }
    if (new_config.show_ag_gemini || new_config.show_ag_cg)
        && (new_config.prefer_agy_cli != old_cfg.prefer_agy_cli
            || (new_config.prefer_agy_cli && (need_ag_gem_backfill || need_ag_cg_backfill)))
    {
        backfill_mask |= crate::scheduler::TARGET_AGY;
    }
    if backfill_mask != 0 {
        let app_bg = app.clone();
        let state_bg = Arc::clone(&*state);
        tauri::async_runtime::spawn(async move {
            let _ = run_refresh_inner(&app_bg, &state_bg, backfill_mask, true).await;
        });
    }

    Ok(new_config)
}

#[tauri::command]
pub(crate) fn sync_system_theme(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
    #[cfg(target_os = "windows")]
    {
        let (mat, scheme) = state
            .config
            .lock()
            .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
            .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
        if scheme != "system" {
            return;
        }
        let cur_mode = state
            .mode
            .lock()
            .map(|m| m.clone())
            .unwrap_or_else(|_| "full".to_string());
        let app_m = app.clone();
        let state_m = Arc::clone(&*state);
        let _ = app.run_on_main_thread(move || {
            window_ops::refresh_all_windows_material(
                &app_m,
                &state_m,
                &mat,
                &scheme,
                &cur_mode,
                false,
            );
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (app, state);
}

#[tauri::command]
pub(crate) fn cycle_sparkline_window(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    let next_cfg = {
        let mut cfg = state
            .config
            .lock()
            .map_err(|_| "config lock poisoned".to_string())?;
        let next = if config::normalize_sparkline_window(&cfg.sparkline_window) == "5h" {
            "weekly"
        } else {
            "5h"
        };
        cfg.sparkline_window = next.to_string();
        config::save_config(&state.data_dir, &cfg)?;
        cfg.clone()
    };
    let _ = app.emit("config-updated", &next_cfg);
    let snap = current_snapshot(&state, Vec::new());
    let _ = app.emit("quota-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub(crate) fn set_sparkline_window(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    window_key: String,
) -> Result<QuotaSnapshot, String> {
    if !matches!(
        window_key.as_str(),
        "1h" | "5h" | "24h" | "7d" | "weekly"
    ) {
        return Err(format!("invalid sparkline window: {window_key}"));
    }
    let valid_key = config::normalize_sparkline_window(&window_key).to_string();
    if state.debug_mock_active.load(Ordering::SeqCst) {
        let mock_opt = state.debug_mock_snapshot.lock().ok().and_then(|mut g| {
            if let Some(ref mut mock) = *g {
                mock.sparkline_window = valid_key.clone();
                Some(mock.clone())
            } else {
                None
            }
        });
        if let Some(mock_snap) = mock_opt {
            let _ = app.emit("quota-updated", &mock_snap);
            return Ok(mock_snap);
        }
    }
    let next_cfg = {
        let mut cfg = state
            .config
            .lock()
            .map_err(|_| "config lock poisoned".to_string())?;
        cfg.sparkline_window = valid_key;
        config::save_config(&state.data_dir, &cfg)?;
        cfg.clone()
    };
    let _ = app.emit("config-updated", &next_cfg);
    let snap = current_snapshot(&state, Vec::new());
    let _ = app.emit("quota-updated", &snap);
    Ok(snap)
}

#[tauri::command]
pub(crate) fn get_provider_registry() -> &'static [providers::registry::ProviderDescriptor] {
    providers::registry::all()
}

