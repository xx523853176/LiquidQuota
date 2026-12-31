#![cfg_attr(any(not(debug_assertions), feature = "settings-preview"), windows_subsystem = "windows")]

mod analytics;
mod bubble;
mod capture;
mod cdp;
mod commands;
mod config;
mod detail;
#[cfg(target_os = "windows")]
mod dxgi_capture;
mod focus_agent;
mod foreground;
mod fs_watch;
mod http_client;
mod models;
mod pricing;
mod providers;
mod quota_log;
mod scheduler;
mod sync_progress;
mod tasks;
mod tooltip_win;
mod turn_log;
mod updater;
mod util;
mod window_ops;

use providers::antigravity as local_telemetry;
use providers::google_web as api_client;
use providers::workbuddy as workbuddy_billing;
use providers::workbuddy as workbuddy_telemetry;

use config::{AppConfig, ChannelStates, QuotaCache, QuotaSnapshot};
use scheduler::{
    record_failure, record_success, RefreshSchedulerState, TARGET_AGY, TARGET_CODEX, TARGET_GEM, TARGET_STUDIO,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, WebviewWindow, WindowEvent,
};
use tokio::sync::Mutex as AsyncMutex;

pub(crate) const FULL_W: f64 = 316.0;
pub(crate) const FULL_H: f64 = 432.0;
// Leave room for a sixth source with two quota rows.
pub(crate) const MAX_FULL_H: f64 = 680.0;
pub(crate) const DOCK_W: f64 = 54.0;
pub(crate) const NOTCH_H: f64 = 38.0;

fn enabled_quota_ids<'a>(cfg: &'a AppConfig) -> impl Iterator<Item = &'static str> + 'a {
    providers::registry::quota_source_ids().filter(move |id| match *id {
        "gem" => cfg.show_gemini,
        "ag_gem" => cfg.show_ag_gemini,
        "ag_cg" => cfg.show_ag_cg,
        "studio" => cfg.show_studio,
        "codex" => cfg.show_codex,
        _ => false,
    })
}

pub(crate) fn enabled_source_count(cfg: &AppConfig) -> usize {
    enabled_quota_ids(cfg).count() + usize::from(cfg.show_workbuddy)
}

fn source_enabled(cfg: &AppConfig, id: &str) -> bool {
    providers::registry::is_valid_source(id)
        && ((id == "wb" && cfg.show_workbuddy) || enabled_quota_ids(cfg).any(|s| s == id))
}

pub(crate) fn compute_dock_height(count: usize, is_native: bool) -> f64 {
    let base = if is_native { 94.0 } else { 120.0 };
    base + (count.max(1) as f64) * 66.0
}

pub(crate) fn compute_notch_width(count: usize) -> f64 {
    96.0 + (count.max(1) as f64) * 82.0
}

pub(crate) struct AppState {
    pub(crate) mode: Mutex<String>,
    pub(crate) full_height: Mutex<f64>,
    pub(crate) dock_height: Mutex<Option<f64>>,
    pub(crate) notch_width: Mutex<Option<f64>>,
    pub(crate) anim_gen: AtomicU64,
    pub(crate) mode_target: Mutex<Option<(f64, f64)>>,
    pub(crate) move_seq: AtomicU64,
    pub(crate) drag_watch_labels: Mutex<HashSet<String>>,
    pub(crate) last_move_emit_ms: AtomicU64,
    pub(crate) last_backdrop_hash: Mutex<HashMap<String, u64>>,
    pub(crate) suppress_until_ms: AtomicU64,
    pub(crate) data_dir: PathBuf,
    pub(crate) config: Mutex<AppConfig>,
    pub(crate) cache: Mutex<QuotaCache>,
    pub(crate) history: Mutex<HashMap<String, Vec<[f64; 2]>>>,
    pub(crate) refreshing: AtomicBool,
    pub(crate) taking_screenshot: AtomicBool,
    pub(crate) login_watching: AtomicBool,
    pub(crate) debug_mock_active: AtomicBool,
    pub(crate) debug_mock_snapshot: Mutex<Option<QuotaSnapshot>>,
    pub(crate) debug_work_override: Mutex<Option<local_telemetry::LiveWorkSummary>>,
    pub(crate) debug_glass_tuning: Mutex<Option<serde_json::Value>>,
    pub(crate) refresh_sched: Mutex<RefreshSchedulerState>,
    pub(crate) sync_progress: Mutex<sync_progress::Progress>,
    pub(crate) http_client: Arc<AsyncMutex<reqwest::Client>>,
    pub(crate) cdp_lock: Arc<AsyncMutex<()>>,
    pub(crate) last_status: Mutex<(String, String, String)>,
    pub(crate) last_channels: Mutex<ChannelStates>,
    pub(crate) bubble_engine: Mutex<bubble::BubbleEngine>,
    pub(crate) toast_state: Mutex<ToastQueueState>,
    pub(crate) tray_topmost: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    pub(crate) tray_update: Mutex<Option<MenuItem<tauri::Wry>>>,
    pub(crate) pending_settings_focus_update: AtomicBool,
    pub(crate) update: updater::UpdateState,
    pub(crate) hidden_in_tray: AtomicBool,
    pub(crate) temp_unpinned: AtomicBool,
    pub(crate) active_detail_source: Mutex<Option<String>>,
    pub(crate) active_mica_rgb: Mutex<Option<(u8, u8, u8, bool)>>,
    pub(crate) telemetry: Mutex<local_telemetry::LocalTelemetry>,
    pub(crate) workbuddy: Mutex<workbuddy_telemetry::WorkbuddyTelemetry>,
    pub(crate) codex_local: Mutex<providers::codex::local::Index>,
    pub(crate) wb_billing: Mutex<workbuddy_billing::WbBilling>,
    pub(crate) gemini_desktop: Mutex<providers::gemini::GeminiDesktopMonitor>,
    pub(crate) gemini_sync: Mutex<providers::gemini::GeminiSyncState>,
    pub(crate) gemini_sync_notify: Arc<tokio::sync::Notify>,
    pub(crate) gemini_sync_epoch: Arc<AtomicU64>,
    pub(crate) gemini_sync_cancel: Arc<tokio::sync::Notify>,
    pub(crate) wb_login_watching: AtomicBool,
    pub(crate) wb_refresh_lock: AsyncMutex<()>,
    pub(crate) last_pricing_try_secs: AtomicU64,
    pub(crate) agy_auth_fail_streak: AtomicU32,
    pub(crate) agy_auth_alerted: AtomicBool,
}

pub(crate) struct RefreshGuard<'a>(&'a AtomicBool);
impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub(crate) fn is_native_material(mat: &str) -> bool {
    matches!(mat, "acrylic" | "mica" | "blur")
}

pub(crate) fn shaped_for_mode(mat: &str, mode: &str) -> bool {
    mode != "full" && !is_native_material(mat)
}

pub(crate) fn edge_gap_for_material(mat: &str) -> f64 {
    if is_native_material(mat) {
        4.0
    } else {
        0.0
    }
}

#[cfg(target_os = "windows")]
fn is_left_mouse_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(target_os = "windows"))]
fn is_left_mouse_down() -> bool {
    false
}

#[cfg(target_os = "windows")]
pub(crate) fn get_user_idle_secs() -> u64 {
    #[repr(C)]
    struct LASTINPUTINFO {
        cb_size: u32,
        dw_time: u32,
    }
    extern "system" {
        fn GetLastInputInfo(plii: *mut LASTINPUTINFO) -> i32;
        fn GetTickCount() -> u32;
    }
    unsafe {
        let mut lii = LASTINPUTINFO {
            cb_size: core::mem::size_of::<LASTINPUTINFO>() as u32,
            dw_time: 0,
        };
        if GetLastInputInfo(&mut lii) == 0 {
            return 0;
        }
        let now_tick = GetTickCount();
        let idle_ms = now_tick.wrapping_sub(lii.dw_time);
        (idle_ms / 1000) as u64
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn get_user_idle_secs() -> u64 {
    0
}


pub(crate) use commands::window::{
    clear_toast_backdrop, enqueue_toast, ensure_compact_menu_window, evaluate_edge_snap,
    hide_toast_internal, now_ms, persist_main_window_geometry, resize_dock_or_notch,
    ToastQueueState,
};
pub(crate) use commands::insights::{merge_local_work, try_sync_pricing};

pub(crate) fn current_snapshot(state: &Arc<AppState>, flash_ids: Vec<String>) -> QuotaSnapshot {
    if state.debug_mock_active.load(Ordering::SeqCst) {
        if let Ok(g) = state.debug_mock_snapshot.lock() {
            if let Some(ref mock) = *g {
                return mock.clone();
            }
        }
    }
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let cache = state
        .cache
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let history = state
        .history
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let (status, status_label, message) = if state.refreshing.load(Ordering::SeqCst) {
        ("syncing".to_string(), "SYNCING".to_string(), String::new())
    } else {
        state
            .last_status
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| ("cached".to_string(), "CACHED".to_string(), String::new()))
    };
    let channels = state.last_channels.lock().map(|g| g.clone()).ok();

    api_client::build_snapshot(
        &state.data_dir,
        &cfg,
        &cache,
        &history,
        &status,
        &status_label,
        flash_ids,
        message,
        channels,
    )
}

// A refresh can outlive a settings change. Rebuild derived values (including
// peak and history) only when the visible set or chart window changed.
fn reconcile_snapshot(
    dir: &std::path::Path,
    cfg: &AppConfig,
    cache: &QuotaCache,
    history: &HashMap<String, Vec<[f64; 2]>>,
    mut snapshot: QuotaSnapshot,
) -> QuotaSnapshot {
    snapshot.flash_ids.retain(|id| enabled_quota_ids(cfg).any(|s| s == id));
    if enabled_quota_ids(cfg).eq(snapshot.sources.iter().map(|s| s.id.as_str()))
        && cfg.sparkline_window == snapshot.sparkline_window
    {
        return snapshot;
    }
    api_client::build_snapshot(
        dir, cfg, cache, history, &snapshot.status, &snapshot.status_label,
        snapshot.flash_ids, snapshot.message, Some(snapshot.channels),
    )
}

pub(crate) fn commit_snapshot(
    app: &AppHandle,
    state: &Arc<AppState>,
    cache: QuotaCache,
    history: HashMap<String, Vec<[f64; 2]>>,
    snapshot: QuotaSnapshot,
    agy_auth_alert: bool,
) -> QuotaSnapshot {
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let snapshot = reconcile_snapshot(&state.data_dir, &cfg, &cache, &history, snapshot);
    record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
    let cache_for_bubble = cache.clone();

    if let Ok(mut g) = state.cache.lock() {
        *g = cache;
    }
    if let Ok(mut g) = state.history.lock() {
        *g = history;
    }
    if let Ok(mut g) = state.last_status.lock() {
        *g = (
            snapshot.status.clone(),
            snapshot.status_label.clone(),
            snapshot.message.clone(),
        );
    }
    if let Ok(mut g) = state.last_channels.lock() {
        *g = snapshot.channels.clone();
    }

    let _ = app.emit("quota-updated", &snapshot);

    if let Some(detail_win) = app.get_webview_window("detail") {
        if detail_win.is_visible().unwrap_or(false) {
            let active_src = state
                .active_detail_source
                .lock()
                .ok()
                .and_then(|g| g.clone());
            if let Some(src_id) = active_src {
                let detail = detail::build_source_detail(state, &src_id);
                let _ = app.emit_to("detail", "detail-update", &detail);
            }
        }
    }

    let bubble_payload = state
        .bubble_engine
        .lock()
        .ok()
        .and_then(|mut eng| eng.on_quota_updated(&state.data_dir, &cfg, &cache_for_bubble, &snapshot));
    if let Some(p) = bubble_payload {
        enqueue_toast(app, state, p, false);
    }
    if agy_auth_alert && (cfg.show_ag_cg || cfg.show_ag_gemini) {
        enqueue_toast(app, state, bubble::agy_auth_disconnect_toast(), false);
    }

    snapshot
}

pub(crate) fn enabled_refresh_mask(cfg: &AppConfig) -> u8 {
    let mut mask = 0u8;
    if cfg.show_gemini {
        mask |= TARGET_GEM;
    }
    if cfg.show_ag_gemini || cfg.show_ag_cg {
        mask |= TARGET_AGY;
    }
    if cfg.show_studio {
        mask |= TARGET_STUDIO;
    }
    if cfg.show_codex {
        mask |= TARGET_CODEX;
    }
    mask
}

pub(crate) fn target_fingerprint(target: u8, cfg: &AppConfig, cache: &QuotaCache) -> String {
    match target {
        TARGET_GEM => format!(
            "g:{:?}/{:?}",
            if cfg.show_gemini { cache.current_pct } else { None },
            if cfg.show_gemini { cache.weekly_pct } else { None },
        ),
        TARGET_AGY => format!(
            "ag:{:?}/{:?}|ac:{:?}/{:?}",
            if cfg.show_ag_gemini { cache.agy.gem_cur_pct } else { None },
            if cfg.show_ag_gemini { cache.agy.gem_wk_pct } else { None },
            if cfg.show_ag_cg { cache.agy.cg_cur_pct } else { None },
            if cfg.show_ag_cg { cache.agy.cg_wk_pct } else { None },
        ),
        TARGET_CODEX => format!("{:?}|{:?}", cache.codex.cur, cache.codex.wk),
        TARGET_STUDIO => format!(
            "st:{:?}",
            if cfg.show_studio && cache.studio.ok { cache.studio.peak_pct } else { None },
        ),
        _ => String::new(),
    }
}

/// 子集刷新只更新本次涉及的来源通道状态；未涉及的来源保留上一次状态，避免单池提速刷新把其它来源闪成“缓存”。
pub(crate) fn preserve_untargeted_channel_states(
    state: &Arc<AppState>,
    cache: &QuotaCache,
    snapshot: &mut QuotaSnapshot,
    targets: u8,
) {
    let Ok(prev) = state.last_channels.lock() else {
        return;
    };
    if targets & TARGET_GEM == 0 {
        snapshot.channels.gemini = prev.gemini.clone();
        snapshot.channels.gemini_err = prev.gemini_err.clone();
        for s in &mut snapshot.sources {
            if s.id == "gem" {
                api_client::sync_source_channel_meta(
                    s,
                    &snapshot.channels.gemini,
                    &snapshot.channels.gemini_err,
                    &cache.mode,
                    cache.updated_at,
                );
            }
        }
    }
    if targets & TARGET_AGY == 0 {
        snapshot.channels.agy = prev.agy.clone();
        snapshot.channels.agy_cli_hint = prev.agy_cli_hint.clone();
        snapshot.channels.agy_err = prev.agy_err.clone();
        for s in &mut snapshot.sources {
            if s.id == "ag_gem" || s.id == "ag_cg" {
                api_client::sync_source_channel_meta(
                    s,
                    &snapshot.channels.agy,
                    &snapshot.channels.agy_err,
                    &cache.agy.mode,
                    cache.agy.updated_at,
                );
            }
        }
    }
    if targets & TARGET_CODEX == 0 {
        snapshot.channels.codex = prev.codex.clone();
        snapshot.channels.codex_err = prev.codex_err.clone();
        if let Some(s) = snapshot.sources.iter_mut().find(|s| s.id == "codex") {
            s.has_session = prev.codex == "已直连";
            if !s.has_data {
                s.status_hint.clone_from(&prev.codex);
            }
            api_client::sync_source_channel_meta(
                s, &prev.codex, &prev.codex_err, "cli", cache.codex.updated_at,
            );
        }
    }
    if targets & TARGET_STUDIO == 0 {
        snapshot.channels.studio = prev.studio.clone();
        snapshot.channels.studio_err = prev.studio_err.clone();
        for s in &mut snapshot.sources {
            if s.id == "studio" {
                api_client::sync_source_channel_meta(
                    s,
                    &snapshot.channels.studio,
                    &snapshot.channels.studio_err,
                    &cache.studio.mode,
                    cache.studio.updated_at,
                );
            }
        }
    }
    if snapshot.sources.iter().any(|s| s.id == "codex")
        && snapshot.sources.iter().any(|s| s.status == "live")
    {
        snapshot.status = "live".into();
        snapshot.status_label = "API LIVE".into();
    }
}

pub(crate) fn reset_refresh_backoff(state: &Arc<AppState>) {
    if let Ok(mut sched) = state.refresh_sched.lock() {
        sched.reset_backoff();
    }
}

pub(crate) fn update_agy_auth_streak(
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
    targets: u8,
) -> bool {
    if !(cfg.show_ag_gemini || cfg.show_ag_cg) {
        state.agy_auth_fail_streak.store(0, Ordering::SeqCst);
        state.agy_auth_alerted.store(false, Ordering::SeqCst);
        return false;
    }
    if targets & TARGET_AGY == 0 {
        return false;
    }

    let agy_live = snapshot.channels.agy == "已直连"
        && (matches!(cache.agy.mode.as_str(), "api" | "cli") || cache.agy.mode.starts_with("cdp"))
        && !snapshot.channels.agy_err.contains("401");
    if agy_live {
        state.agy_auth_fail_streak.store(0, Ordering::SeqCst);
        state.agy_auth_alerted.store(false, Ordering::SeqCst);
        return false;
    }

    let err = snapshot.channels.agy_err.as_str();
    let is_auth_or_renew_fail = err.contains("401")
        || err.contains("403")
        || err.contains("未获取到 GetUserQuotaSummary")
        || err.contains("NEED_LOGIN")
        || err.contains("需登录")
        || (snapshot.channels.agy == "需登录" && !err.is_empty());

    if !is_auth_or_renew_fail {
        return false;
    }

    let streak = state
        .agy_auth_fail_streak
        .fetch_add(1, Ordering::SeqCst)
        .saturating_add(1);
    streak >= 2
        && state
            .agy_auth_alerted
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

pub(crate) fn record_refresh_outcome(
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
    targets: u8,
    track_activity: bool,
) -> bool {
    let now = api_client::now_unix_secs();
    let has_429 = snapshot.message.contains("429");
    // A missing local Codex CLI must not delay unrelated web channels.
    let is_fail = has_429 || (targets != TARGET_CODEX && snapshot.status != "live" && !snapshot.message.is_empty());
    let fps: Vec<(u8, String)> = scheduler::TARGETS
        .into_iter()
        .filter(|t| targets & t != 0)
        .map(|t| (t, target_fingerprint(t, cfg, cache)))
        .collect();

    if let Ok(mut sched) = state.refresh_sched.lock() {
        record_success(&mut sched, now, targets, track_activity, &fps);
        if is_fail {
            record_failure(&mut sched, now);
        } else if targets != TARGET_CODEX {
            sched.reset_backoff();
        }
        let cutoff = (now as i64) - 3600;
        sched.triggered_reset_ts.retain(|&ts| ts >= cutoff);
    }

    update_agy_auth_streak(state, cfg, cache, snapshot, targets)
}

pub(crate) fn collect_enabled_reset_ts(cfg: &AppConfig, cache: &QuotaCache) -> Vec<f64> {
    let mut out = Vec::with_capacity(8);
    if cfg.show_codex {
        out.extend(cache.codex.cur_reset_ts);
        out.extend(cache.codex.wk_reset_ts);
    }
    if cfg.show_gemini {
        if let Some(t) = cache.current_reset_ts {
            out.push(t);
        }
        if let Some(t) = cache.weekly_reset_ts {
            out.push(t);
        }
    }
    if cfg.show_ag_gemini {
        if let Some(t) = cache.agy.gem_cur_reset_ts {
            out.push(t);
        }
        if let Some(t) = cache.agy.gem_wk_reset_ts {
            out.push(t);
        }
    }
    if cfg.show_ag_cg {
        if let Some(t) = cache.agy.cg_cur_reset_ts {
            out.push(t);
        }
        if let Some(t) = cache.agy.cg_wk_reset_ts {
            out.push(t);
        }
    }
    out
}

pub(crate) fn clear_debug_mock_state(app: &AppHandle, state: &Arc<AppState>) {
    let was_mock = state.debug_mock_active.swap(false, Ordering::SeqCst);
    if let Ok(mut g) = state.debug_mock_snapshot.lock() {
        *g = None;
    }
    if was_mock {
        let _ = app.emit("debug-mock-cleared", ());
    }
}

pub(crate) fn record_telemetry_observations(
    app: &AppHandle,
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
) {
    // Capture fresh measurements even when Antigravity is disabled. Existing
    // calibration and UI history stay independent from this replay log.
    quota_log::record(&state.data_dir, cache, snapshot);
    if !cache.agy.ok {
        return;
    }
    let now = api_client::now_unix_secs();
    let plan_sig = if snapshot.plan_badge.trim().is_empty() {
        cache.agy.plan.clone()
    } else {
        snapshot.plan_badge.clone()
    };
    let updated_badges = state.telemetry.lock().ok().and_then(|mut tel| {
        let mut changed = false;
        if cfg.show_ag_gemini && snapshot.flash_ids.iter().any(|id| id == "ag_gem") {
            if let Some(pct) = cache.agy.gem_cur_raw_pct.or(cache.agy.gem_cur_pct) {
                if tel.record_quota_observation_with_plan(
                    &state.data_dir,
                    "ag_gem",
                    pct,
                    cache.agy.gem_cur_reset_ts,
                    now,
                    &plan_sig,
                ) {
                    changed = true;
                }
            }
            if let Some(wk_pct) = cache.agy.gem_wk_raw_pct.or(cache.agy.gem_wk_pct) {
                if tel.record_quota_observation_with_plan(
                    &state.data_dir,
                    "ag_gem_wk",
                    wk_pct,
                    cache.agy.gem_wk_reset_ts,
                    now,
                    &plan_sig,
                ) {
                    changed = true;
                }
            }
        }
        if cfg.show_ag_cg && snapshot.flash_ids.iter().any(|id| id == "ag_cg") {
            if let Some(pct) = cache.agy.cg_cur_raw_pct.or(cache.agy.cg_cur_pct) {
                if tel.record_quota_observation_with_plan(
                    &state.data_dir,
                    "ag_cg",
                    pct,
                    cache.agy.cg_cur_reset_ts,
                    now,
                    &plan_sig,
                ) {
                    changed = true;
                }
            }
            if let Some(wk_pct) = cache.agy.cg_wk_raw_pct.or(cache.agy.cg_wk_pct) {
                if tel.record_quota_observation_with_plan(
                    &state.data_dir,
                    "ag_cg_wk",
                    wk_pct,
                    cache.agy.cg_wk_reset_ts,
                    now,
                    &plan_sig,
                ) {
                    changed = true;
                }
            }
        }
        if changed {
            Some(tel.build_pool_badges())
        } else {
            None
        }
    });
    if let Some(badges) = updated_badges {
        let _ = app.emit("telemetry-updated", &badges);
    }
}

pub(crate) async fn run_refresh_inner(
    app: &AppHandle,
    state: &Arc<AppState>,
    targets: u8,
    queue_if_busy: bool,
) -> QuotaSnapshot {
    let mut mask = targets;
    if mask == 0 {
        return current_snapshot(state, Vec::new());
    }
    let mut rounds = 0u8;
    loop {
        if state
            .refreshing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            if queue_if_busy || rounds > 0 {
                if let Ok(mut sched) = state.refresh_sched.lock() {
                    sched.enqueue_pending(mask);
                }
            }
            return current_snapshot(state, Vec::new());
        }
        let guard = RefreshGuard(&state.refreshing);
        clear_debug_mock_state(app, state);
        let cfg = state
            .config
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let _ = app.emit("quota-syncing", ());
        let _ = app.emit("refresh-status", "checking");
        let _ = app.emit("calibrate-progress", "正在连接已启用的数据源...");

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

        let mut snapshot = api_client::refresh_direct_subset(
            &state.http_client,
            &state.cdp_lock,
            &state.data_dir,
            &cfg,
            &mut cache,
            &mut history,
            mask,
            sync_progress::reporter(app),
        )
        .await;
        preserve_untargeted_channel_states(state, &cache, &mut snapshot, mask);

        let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, mask, true);
        let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
        sync_progress::finish_quota(app, mask, &committed);
        let _ = app.emit("refresh-status", "done");
        drop(guard);

        // 手动刷新排队补刷：刷新期间收到的手动请求在本次结束后合并补跑一次
        let pending = state
            .refresh_sched
            .lock()
            .ok()
            .map(|mut s| s.take_pending())
            .unwrap_or(0);
        if pending != 0 && rounds < 3 {
            mask = pending;
            rounds += 1;
            continue;
        }
        return committed;
    }
}

pub(crate) fn drain_pending_refresh(app: &AppHandle, state: &Arc<AppState>) {
    let pending = state
        .refresh_sched
        .lock()
        .ok()
        .map(|mut s| s.take_pending())
        .unwrap_or(0);
    if pending != 0 {
        let app_p = app.clone();
        let state_p = Arc::clone(state);
        tauri::async_runtime::spawn(async move {
            let _ = run_refresh_inner(&app_p, &state_p, pending, false).await;
        });
    }
}

pub(crate) async fn run_agy_targeted_refresh(app: &AppHandle, state: &Arc<AppState>) -> QuotaSnapshot {
    clear_debug_mock_state(app, state);
    let cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    if cfg.refresh_seconds == 0 {
        return current_snapshot(state, Vec::new());
    }
    if state
        .refreshing
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return current_snapshot(state, Vec::new());
    }
    let guard = RefreshGuard(&state.refreshing);
    let _ = app.emit("quota-syncing", ());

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

    let mut snapshot = api_client::refresh_agy_only(
        &state.http_client,
        &state.cdp_lock,
        &state.data_dir,
        &cfg,
        &mut cache,
        &mut history,
        sync_progress::reporter(app),
    )
    .await;
    preserve_untargeted_channel_states(state, &cache, &mut snapshot, TARGET_AGY);

    let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, TARGET_AGY, false);
    let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
    sync_progress::finish_quota(app, TARGET_AGY, &committed);
    drop(guard);
    drain_pending_refresh(app, state);
    committed
}


fn restore_main_window(win: &WebviewWindow, cfg: &AppConfig) {
    let enabled_count = enabled_source_count(cfg);
    let mode = cfg.last_mode.as_str();
    let full_h = cfg
        .full_height
        .map(|h| h.clamp(220.0, crate::MAX_FULL_H))
        .unwrap_or(FULL_H);
    let (tw, th) = match mode {
        "dock-right" | "dock-left" => (DOCK_W, compute_dock_height(enabled_count, cfg.window_material != "liquid_glass")),
        "notch" => (compute_notch_width(enabled_count), NOTCH_H),
        _ => (FULL_W, full_h),
    };

    let target_mon = if let (Some(sx), Some(sy)) = (cfg.x, cfg.y) {
        win.available_monitors()
            .ok()
            .and_then(|mons| {
                mons.into_iter().find(|m| {
                    let s = m.scale_factor();
                    let mx = m.position().x as f64 / s;
                    let my = m.position().y as f64 / s;
                    let mw = m.size().width as f64 / s;
                    let mh = m.size().height as f64 / s;
                    sx >= mx - 40.0 && sx < mx + mw + 40.0 && sy >= my - 40.0 && sy < my + mh + 40.0
                })
            })
            .or_else(|| win.current_monitor().ok().flatten())
            .or_else(|| win.primary_monitor().ok().flatten())
    } else {
        win.current_monitor()
            .ok()
            .flatten()
            .or_else(|| win.primary_monitor().ok().flatten())
    };

    if let Some(mon) = target_mon {
        let scale = mon.scale_factor();
        let mx = mon.position().x as f64 / scale;
        let my = mon.position().y as f64 / scale;
        let mw = mon.size().width as f64 / scale;
        let mh = mon.size().height as f64 / scale;
        let sx = cfg.x.unwrap_or(mx + 260.0);
        let sy = cfg.y.unwrap_or(my + 150.0);

        let edge_gap = edge_gap_for_material(&cfg.window_material);
        let (tx, ty) = match mode {
            "notch" => (mx + (mw - tw) / 2.0, my + edge_gap),
            "dock-right" => (
                mx + mw - tw - edge_gap,
                sy.clamp(my + 36.0, (my + mh - th - 56.0).max(my + 36.0)),
            ),
            "dock-left" => (
                mx + edge_gap,
                sy.clamp(my + 36.0, (my + mh - th - 56.0).max(my + 36.0)),
            ),
            _ => (
                sx.clamp(mx, (mx + mw - tw).max(mx)),
                sy.clamp(my, (my + mh - th).max(my)),
            ),
        };

        window_ops::set_window_rect_logical(win, tx, ty, tw, th, scale);
    }

    window_ops::set_window_topmost(win, cfg.always_on_top);
}

fn main() {
    let startup_flags = updater::StartupUpdateFlags::from_args(std::env::args());
    updater::handle_startup_housekeeping(&startup_flags);

    let data_dir = config::resolve_data_dir();
    let mut cfg = config::load_config(&data_dir);
    cfg.auto_start = config::is_windows_autostart_enabled();
    let init_mode = cfg.last_mode.clone();
    let cache = config::load_quota_cache(&data_dir);
    let mut history = config::load_quota_history(&data_dir);
    api_client::seed_history_from_cache(&cfg, &cache, &mut history);
    let init_channels = api_client::default_channel_states(&data_dir, &cache);
    let bubble_engine = bubble::BubbleEngine::new(&data_dir);
    let mut telemetry = local_telemetry::LocalTelemetry::new(&data_dir);
    let _ = telemetry.scan_incremental();
    let wb_telemetry = workbuddy_telemetry::WorkbuddyTelemetry::new(&data_dir);
    let wb_billing_cache = workbuddy_billing::load_cached_billing(&data_dir);

    let has_cached = (cfg.show_gemini && (cache.current_pct.is_some() || cache.weekly_pct.is_some()))
        || (cfg.show_ag_gemini && (cache.agy.gem_cur_pct.is_some() || cache.agy.gem_wk_pct.is_some()))
        || (cfg.show_ag_cg && (cache.agy.cg_cur_pct.is_some() || cache.agy.cg_wk_pct.is_some()))
        || (cfg.show_codex && cache.codex.has_data())
        || (cfg.show_studio && cache.studio.ok && cache.studio.peak_pct.is_some());

    let init_status = if has_cached {
        ("cached".to_string(), "CACHED".to_string(), String::new())
    } else {
        (
            "need_login".to_string(),
            "NEED LOGIN".to_string(),
            format!("等待会话文件，数据目录: {}", data_dir.display()),
        )
    };

    let http_client = api_client::build_http_client().expect("failed to init reqwest client");

    let init_full_h = cfg
        .full_height
        .map(|h| h.clamp(220.0, crate::MAX_FULL_H))
        .unwrap_or(FULL_H);

    let state = Arc::new(AppState {
        mode: Mutex::new(init_mode.clone()),
        full_height: Mutex::new(init_full_h),
        dock_height: Mutex::new(None),
        notch_width: Mutex::new(None),
        anim_gen: AtomicU64::new(0),
        mode_target: Mutex::new(None),
        move_seq: AtomicU64::new(0),
        drag_watch_labels: Mutex::new(HashSet::new()),
        last_move_emit_ms: AtomicU64::new(0),
        last_backdrop_hash: Mutex::new(HashMap::new()),
        suppress_until_ms: AtomicU64::new(0),
        data_dir,
        config: Mutex::new(cfg),
        cache: Mutex::new(cache),
        history: Mutex::new(history),
        refreshing: AtomicBool::new(false),
        taking_screenshot: AtomicBool::new(false),
        login_watching: AtomicBool::new(false),
        debug_mock_active: AtomicBool::new(false),
        debug_mock_snapshot: Mutex::new(None),
        debug_work_override: Mutex::new(None),
        debug_glass_tuning: Mutex::new(None),
        refresh_sched: Mutex::new(RefreshSchedulerState::default()),
        sync_progress: Mutex::default(),
        http_client: Arc::new(AsyncMutex::new(http_client)),
        cdp_lock: Arc::new(AsyncMutex::new(())),
        last_status: Mutex::new(init_status),
        last_channels: Mutex::new(init_channels),
        bubble_engine: Mutex::new(bubble_engine),
        toast_state: Mutex::new(ToastQueueState::default()),
        tray_topmost: Mutex::new(None),
        tray_update: Mutex::new(None),
        pending_settings_focus_update: AtomicBool::new(false),
        update: updater::UpdateState::new(startup_flags.post_update),
        hidden_in_tray: AtomicBool::new(false),
        temp_unpinned: AtomicBool::new(false),
        active_detail_source: Mutex::new(None),
        active_mica_rgb: Mutex::new(None),
        telemetry: Mutex::new(telemetry),
        workbuddy: Mutex::new(wb_telemetry),
        codex_local: Mutex::default(),
        wb_billing: Mutex::new(wb_billing_cache),
        gemini_desktop: Mutex::new(providers::gemini::GeminiDesktopMonitor::new()),
        gemini_sync: Mutex::new(providers::gemini::GeminiSyncState::default()),
        gemini_sync_notify: Arc::new(tokio::sync::Notify::new()),
        gemini_sync_epoch: Arc::new(AtomicU64::new(0)),
        gemini_sync_cancel: Arc::new(tokio::sync::Notify::new()),
        wb_login_watching: AtomicBool::new(false),
        wb_refresh_lock: AsyncMutex::new(()),
        last_pricing_try_secs: AtomicU64::new(0),
        agy_auth_fail_streak: AtomicU32::new(0),
        agy_auth_alerted: AtomicBool::new(false),
    });

    let state_for_setup = Arc::clone(&state);
    let state_for_events = Arc::clone(&state);

    tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            // 1. 预创建独立无焦点透明液态玻璃 Toast 窗口
            if let Ok(toast_win) = tauri::WebviewWindowBuilder::new(
                app,
                "toast",
                tauri::WebviewUrl::App("toast.html".into()),
            )
            .title("LiquidQuota · 猫耳梦话")
            .inner_size(260.0, 68.0)
            .resizable(false)
            .decorations(false)
            .transparent(true)
            .shadow(false)
            .skip_taskbar(true)
            .always_on_top(true)
            .focused(false)
            .visible(false)
            .build()
            {
                #[cfg(target_os = "windows")]
                window_ops::set_toast_noactivate(&toast_win);
                window_ops::show_window_noactivate(&toast_win, false);
            }

            // 1b. 预创建独立紧凑右键菜单窗口（隐藏状态）
            let _ = ensure_compact_menu_window(app.handle());

            // 2. 系统托盘（取消左键单击/双击响应，仅保留右键菜单）
            let init_topmost = state_for_setup
                .config
                .lock()
                .map(|c| c.always_on_top)
                .unwrap_or(true);
            let item_toggle =
                MenuItem::with_id(app, "tray_toggle", "显示 / 隐藏挂件", true, None::<&str>)?;
            let item_refresh =
                MenuItem::with_id(app, "tray_refresh", "立即刷新", true, None::<&str>)?;
            let item_topmost = CheckMenuItem::with_id(
                app,
                "tray_topmost",
                "始终置顶",
                true,
                init_topmost,
                None::<&str>,
            )?;
            let item_insights =
                MenuItem::with_id(app, "tray_insights", "用量洞察...", true, None::<&str>)?;
            let item_settings =
                MenuItem::with_id(app, "tray_settings", "偏好设置...", true, None::<&str>)?;
            let item_update =
                MenuItem::with_id(app, "tray_update", "检查更新...", true, None::<&str>)?;
            let item_sep = PredefinedMenuItem::separator(app)?;
            let item_exit = MenuItem::with_id(app, "tray_exit", "退出挂件", true, None::<&str>)?;

            if let Ok(mut guard) = state_for_setup.tray_topmost.lock() {
                *guard = Some(item_topmost.clone());
            }
            if let Ok(mut guard) = state_for_setup.tray_update.lock() {
                *guard = Some(item_update.clone());
            }

            let tray_menu = Menu::with_items(
                app,
                &[
                    &item_toggle,
                    &item_refresh,
                    &item_topmost,
                    &item_insights,
                    &item_settings,
                    &item_update,
                    &item_sep,
                    &item_exit,
                ],
            )?;

            let mut tray_builder = TrayIconBuilder::new()
                .tooltip("LiquidQuota v2.2.0 · 多源 AI 用量监控")
                .menu(&tray_menu)
                .show_menu_on_left_click(false);
            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let state_for_tray = Arc::clone(&state_for_setup);
            tray_builder
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "tray_toggle" => {
                        if let Some(w) = app.get_webview_window("main") {
                            if w.is_visible().unwrap_or(true) {
                                state_for_tray.hidden_in_tray.store(true, Ordering::SeqCst);
                                let _ = w.hide();
                            } else {
                                state_for_tray.hidden_in_tray.store(false, Ordering::SeqCst);
                                #[cfg(target_os = "windows")]
                                {
                                    let (mat, scheme) = state_for_tray
                                        .config
                                        .lock()
                                        .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
                                        .unwrap_or_else(|_| {
                                            ("liquid_glass".to_string(), "system".to_string())
                                        });
                                    let cur_mode = state_for_tray
                                        .mode
                                        .lock()
                                        .map(|m| m.clone())
                                        .unwrap_or_else(|_| "full".to_string());
                                    window_ops::apply_window_material(
                                        &w,
                                        &mat,
                                        shaped_for_mode(&mat, &cur_mode),
                                        &scheme,
                                    );
                                }
                                let _ = w.show();
                                let _ = w.emit_to("main", "backdrop-dirty", ());
                            }
                        }
                    }
                    "tray_refresh" => {
                        reset_refresh_backoff(&state_for_tray);
                        let mask = state_for_tray
                            .config
                            .lock()
                            .map(|c| enabled_refresh_mask(&c))
                            .unwrap_or(0);
                        let app_r = app.clone();
                        let st_r = Arc::clone(&state_for_tray);
                        tauri::async_runtime::spawn(async move {
                            let _ = run_refresh_inner(&app_r, &st_r, mask, true).await;
                        });
                    }
                    "tray_topmost" => {
                        let new_cfg_opt = {
                            if let Ok(mut cfg) = state_for_tray.config.lock() {
                                cfg.always_on_top = !cfg.always_on_top;
                                let _ = config::save_config(&state_for_tray.data_dir, &cfg);
                                Some(cfg.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(new_cfg) = new_cfg_opt {
                            if !new_cfg.always_on_top {
                                state_for_tray.temp_unpinned.store(false, Ordering::Relaxed);
                            }
                            if let Ok(guard) = state_for_tray.tray_topmost.lock() {
                                if let Some(ref item) = *guard {
                                    let _ = item.set_checked(new_cfg.always_on_top);
                                }
                            }
                            if let Some(w) = app.get_webview_window("main") {
                                window_ops::set_window_topmost(&w, new_cfg.always_on_top);
                            }
                            let _ = app.emit("config-updated", &new_cfg);
                        }
                    }
                    "tray_insights" => {
                        let _ = window_ops::open_insights_window_inner(app);
                    }
                    "tray_settings" => {
                        let _ = window_ops::open_settings_window_inner(app);
                    }
                    "tray_update" => {
                        state_for_tray
                            .pending_settings_focus_update
                            .store(true, Ordering::SeqCst);
                        let app_clone = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = window_ops::open_settings_window_inner(&app_clone);
                            let _ = app_clone.emit_to("settings", "settings-focus-update", ());
                        });
                    }
                    "tray_exit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;

            tasks::spawn_core_tasks(app.handle(), &state_for_setup);

            // 5. 主窗口恢复位置/形态 + 壳层效果 + 后台守护线程
            if let Some(win) = app.get_webview_window("main") {
                let init_mode =
                    if let Ok(cfg_snap) = state_for_setup.config.lock().map(|g| g.clone()) {
                        restore_main_window(&win, &cfg_snap);
                        cfg_snap.last_mode
                    } else {
                        "full".to_string()
                    };

                #[cfg(target_os = "windows")]
                {
                    let (init_mat, init_scheme, is_shaped_init) = state_for_setup
                        .config
                        .lock()
                        .map(|c| {
                            let m = c.window_material.clone();
                            let s = c.color_scheme.clone();
                            let shaped = shaped_for_mode(&m, &c.last_mode);
                            (m, s, shaped)
                        })
                        .unwrap_or_else(|_| {
                            ("liquid_glass".to_string(), "system".to_string(), false)
                        });
                    window_ops::apply_window_material(&win, &init_mat, is_shaped_init, &init_scheme);
                    tasks::spawn_windows_watchers(app.handle(), &state_for_setup, &win);
                }
                let _ = win.emit_to("main", "view-mode", &init_mode);
                if startup_flags.start_hidden {
                    state_for_setup.hidden_in_tray.store(true, Ordering::SeqCst);
                    let _ = win.hide();
                }
            }

            if startup_flags.reopen_insights || startup_flags.reopen_settings {
                let app_reopen = app.handle().clone();
                let reopen_ins = startup_flags.reopen_insights;
                let reopen_set = startup_flags.reopen_settings;
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    if reopen_ins {
                        let _ = window_ops::open_insights_window_inner(&app_reopen);
                    }
                    if reopen_set {
                        let _ = window_ops::open_settings_window_inner(&app_reopen);
                    }
                });
            }

            let should_auto_check = state_for_setup
                .config
                .lock()
                .map(|c| c.auto_check_update)
                .unwrap_or(true);
            if should_auto_check {
                let app_upd = app.handle().clone();
                let st_upd = Arc::clone(&state_for_setup);
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    let _ = updater::run_check_update(&app_upd, &st_upd, false).await;
                });
            }

            #[cfg(all(debug_assertions, feature = "settings-preview"))]
            window_ops::build_settings_window(app.handle(), true)?;
            Ok(())
        })
        .on_window_event(move |window, event| {
            let label = window.label().to_string();
            if label == "menu" {
                if matches!(event, WindowEvent::Focused(false)) {
                    let _ = window.hide();
                }
                return;
            }
            if label == "main" {
                if matches!(event, WindowEvent::Focused(true)) {
                    let w_mica = window.clone();
                    let st_mica = Arc::clone(&state_for_events);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(100));
                        let (mat, scheme) = st_mica
                            .config
                            .lock()
                            .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
                            .unwrap_or_else(|_| ("liquid_glass".into(), "system".into()));
                        if mat == "mica" {
                            let is_light = window_ops::resolve_is_light_theme(&scheme);
                            if let Some(w_now) = w_mica.app_handle().get_webview_window("main") {
                                capture::sample_active_mica_rgb(&w_now, &st_mica, is_light);
                            }
                        }
                    });
                }
            }
            if label != "main" && label != "settings" && label != "detail" && label != "insights" {
                return;
            }
            if matches!(label.as_str(), "settings" | "detail" | "insights") {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    if label == "detail" {
                        if let Ok(mut g) = state_for_events.active_detail_source.lock() {
                            *g = None;
                        }
                        let _ = window_ops::hide_detail_popup(window.app_handle());
                    } else {
                        let _ = window.hide();
                        let _ = window.emit_to(&label, "window-hidden", ());
                        if label == "settings" {
                            window_ops::close_debug_preview_windows(window.app_handle());
                        }
                    }
                    return;
                }
            }
            if label == "settings" && matches!(event, WindowEvent::Destroyed) {
                window_ops::close_debug_preview_windows(window.app_handle());
                return;
            }
            if label == "detail" && matches!(event, WindowEvent::Destroyed) {
                if let Ok(mut g) = state_for_events.active_detail_source.lock() {
                    *g = None;
                }
                return;
            }
            if let WindowEvent::Moved(pos) = event {
                if label == "main" {
                    hide_toast_internal(window.app_handle(), &state_for_events);
                }
                // 拖动中以 8ms (120fps) 节流推送窗口物理坐标给前端做零突变局部绘制
                let now = now_ms();
                let last = state_for_events.last_move_emit_ms.load(Ordering::Relaxed);
                if now.saturating_sub(last) >= 8 {
                    state_for_events
                        .last_move_emit_ms
                        .store(now, Ordering::Relaxed);
                    let _ = window.emit_to(&label, "win-moved", (pos.x, pos.y));
                }

                if now < state_for_events.suppress_until_ms.load(Ordering::SeqCst) {
                    return;
                }

                state_for_events.move_seq.fetch_add(1, Ordering::SeqCst);
                let inserted = state_for_events
                    .drag_watch_labels
                    .lock()
                    .map(|mut set| set.insert(label.clone()))
                    .unwrap_or(false);
                if inserted {
                    let st = Arc::clone(&state_for_events);
                    let app_handle = window.app_handle().clone();
                    std::thread::spawn(move || loop {
                        std::thread::sleep(Duration::from_millis(16));
                        if !is_left_mouse_down() {
                            let cur_seq = st.move_seq.load(Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(16));
                            if st.move_seq.load(Ordering::SeqCst) == cur_seq && !is_left_mouse_down()
                            {
                                if let Ok(mut set) = st.drag_watch_labels.lock() {
                                    set.remove(&label);
                                }
                                let handle_inner = app_handle.clone();
                                let st_inner = Arc::clone(&st);
                                let lbl = label.clone();
                                let _ = app_handle.run_on_main_thread(move || {
                                    if let Some(w) = handle_inner.get_webview_window(&lbl) {
                                        if let Ok(p) = w.outer_position() {
                                            let _ = w.emit_to(&lbl, "win-moved", (p.x, p.y));
                                        }
                                        let _ = w.emit_to(&lbl, "drag-ended", ());
                                        if lbl == "main" {
                                            let switched = evaluate_edge_snap(&w, &st_inner);
                                            if !switched {
                                                persist_main_window_geometry(&w, &st_inner);
                                            }
                                        }
                                    }
                                });
                                break;
                            }
                        }
                    });
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            capture::capture_backdrop,
            capture::capture_monitor_snapshot,
            capture::take_screenshot,
            commands::window::set_view_mode,
            commands::window::start_main_drag,
            commands::window::set_dock_height,
            commands::window::set_notch_width,
            commands::window::set_full_height,
            window_ops::open_settings_window,
            window_ops::reveal_settings_window,
            window_ops::open_insights_window,
            window_ops::reveal_insights_window,
            window_ops::open_external_url,
            detail::get_source_detail,
            detail::toggle_source_detail,
            detail::switch_source_detail,
            detail::reveal_detail_window,
            window_ops::hide_popup_window,
            detail::close_detail_window,
            commands::window::open_bubbles_file,
            commands::window::trigger_poke_bubble,
            commands::window::test_bubble_cycle,
            commands::window::position_and_show_toast,
            commands::window::reveal_toast,
            commands::window::toast_finished,
            commands::window::open_compact_menu,
            commands::window::get_compact_menu_state,
            commands::window::hide_compact_menu,
            commands::window::compact_menu_action,
            commands::window::close_app,
            commands::window::focus_agent_window,
            commands::config::get_provider_registry,
            commands::insights::get_quota_snapshot,
            commands::insights::get_codex_local_summary,
            commands::insights::get_codex_history,
            quota_log::forecast::get_forecast_samples,
            commands::insights::select_ag_baseline,
            commands::sync::get_refresh_sched_status,
            commands::sync::get_workbuddy_summary,
            commands::sync::get_wb_billing,
            commands::insights::get_gemini_sync_summary,
            commands::insights::trigger_gemini_sync_now,
            commands::insights::set_gemini_model_alias,
            commands::sync::refresh_wb_billing,
            commands::sync::open_wb_login,
            commands::insights::get_local_telemetry,
            commands::insights::get_telemetry_badges,
            commands::insights::get_live_work_summary,
            commands::insights::get_insights_data,
            commands::insights::get_pricing_info,
            commands::insights::sync_pricing_now,
            commands::insights::set_qwen_pricing_region,
            tooltip_win::show_native_tooltip,
            tooltip_win::hide_native_tooltip,
            tooltip_win::get_native_tooltip_payload,
            commands::insights::export_telemetry_data,
            commands::insights::filtered::export_filtered_models,
            commands::sync::refresh_quota,
            commands::sync::apply_debug_mock_snapshot,
            commands::sync::apply_debug_work_state,
            commands::sync::apply_debug_glass_tuning,
            commands::sync::get_debug_glass_tuning,
            commands::sync::toggle_debug_preview_all,
            commands::sync::clear_debug_mock,
            commands::login::forget_web_logins,
            commands::sync::calibrate_all,
            commands::sync::open_login_browser,
            commands::config::get_config,
            commands::config::save_config,
            commands::config::sync_system_theme,
            commands::config::cycle_sparkline_window,
            commands::config::set_sparkline_window,
            updater::get_update_status,
            updater::check_update,
            updater::ignore_update_version,
            updater::snooze_update_version,
            updater::download_and_apply_update,
            updater::cancel_update_download,
            updater::open_settings_update,
            updater::take_settings_focus_update
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
