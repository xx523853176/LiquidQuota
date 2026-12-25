#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analytics;
mod bubble;
mod capture;
mod cdp;
mod config;
mod detail;
#[cfg(target_os = "windows")]
mod dxgi_capture;
mod foreground;
mod models;
mod pricing;
mod providers;
mod scheduler;
mod tasks;
mod turn_log;
mod window_ops;

use providers::antigravity as local_telemetry;
use providers::google_web as api_client;
use providers::workbuddy as workbuddy_billing;
use providers::workbuddy as workbuddy_telemetry;

use config::{AppConfig, ChannelStates, QuotaCache, QuotaSnapshot};
use scheduler::{
    record_failure, record_success, RefreshSchedulerState, TARGET_AGY, TARGET_GEM, TARGET_STUDIO,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tauri::{
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, LogicalSize, Manager, Size, WebviewWindow, WindowEvent,
};
use tokio::sync::Mutex as AsyncMutex;

pub(crate) const FULL_W: f64 = 316.0;
pub(crate) const FULL_H: f64 = 432.0;
pub(crate) const DOCK_W: f64 = 54.0;
pub(crate) const NOTCH_H: f64 = 38.0;

pub(crate) fn enabled_source_count(cfg: &AppConfig) -> usize {
    [
        cfg.show_gemini,
        cfg.show_ag_gemini,
        cfg.show_ag_cg,
        cfg.show_studio,
        cfg.show_workbuddy,
    ]
    .into_iter()
    .filter(|&enabled| enabled)
    .count()
}

pub(crate) fn compute_dock_height(count: usize, is_native: bool) -> f64 {
    let base = if is_native { 94.0 } else { 120.0 };
    base + (count.max(1) as f64) * 66.0
}

pub(crate) fn compute_notch_width(count: usize) -> f64 {
    96.0 + (count.max(1) as f64) * 82.0
}

#[derive(Default)]
pub(crate) struct ToastQueueState {
    next_id: u64,
    active_id: Option<u64>,
    queue: VecDeque<bubble::ToastPayload>,
}

#[derive(Debug, Clone, Serialize)]
struct ToastPrepareEvent {
    id: u64,
    source_label: String,
    badge_text: String,
    text: String,
    accent: String,
    duration_ms: u64,
    items: Vec<bubble::ToastItem>,
    mica_bg: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ToastLayoutResponse {
    u_mode: i32,
    anchor: String,
    pointer_offset: f64,
    win_w: f64,
    win_h: f64,
}

pub(crate) struct AppState {
    pub(crate) mode: Mutex<String>,
    pub(crate) full_height: Mutex<f64>,
    pub(crate) dock_height: Mutex<Option<f64>>,
    pub(crate) notch_width: Mutex<Option<f64>>,
    pub(crate) anim_gen: AtomicU64,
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
    pub(crate) http_client: Arc<AsyncMutex<reqwest::Client>>,
    pub(crate) cdp_lock: Arc<AsyncMutex<()>>,
    pub(crate) last_status: Mutex<(String, String, String)>,
    pub(crate) last_channels: Mutex<ChannelStates>,
    pub(crate) bubble_engine: Mutex<bubble::BubbleEngine>,
    pub(crate) toast_state: Mutex<ToastQueueState>,
    pub(crate) tray_topmost: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    pub(crate) hidden_in_tray: AtomicBool,
    pub(crate) temp_unpinned: AtomicBool,
    pub(crate) active_detail_source: Mutex<Option<String>>,
    pub(crate) active_mica_rgb: Mutex<Option<(u8, u8, u8, bool)>>,
    pub(crate) telemetry: Mutex<local_telemetry::LocalTelemetry>,
    pub(crate) workbuddy: Mutex<workbuddy_telemetry::WorkbuddyTelemetry>,
    pub(crate) wb_billing: Mutex<workbuddy_billing::WbBilling>,
    pub(crate) gemini_desktop: Mutex<providers::gemini::GeminiDesktopMonitor>,
    pub(crate) gemini_sync: Mutex<providers::gemini::GeminiSyncState>,
    pub(crate) gemini_sync_notify: Arc<tokio::sync::Notify>,
    pub(crate) gemini_sync_epoch: Arc<AtomicU64>,
    pub(crate) gemini_sync_cancel: Arc<tokio::sync::Notify>,
    pub(crate) wb_login_watching: AtomicBool,
    pub(crate) last_pricing_try_secs: AtomicU64,
    pub(crate) agy_auth_fail_streak: AtomicU32,
    pub(crate) agy_auth_alerted: AtomicBool,
}

struct RefreshGuard<'a>(&'a AtomicBool);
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

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn persist_main_window_geometry(window: &WebviewWindow, state: &Arc<AppState>) {
    if window.label() != "main" {
        return;
    }
    let scale = window
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let Ok(pos) = window.outer_position() else {
        return;
    };
    let lx = (pos.x as f64 / scale).round();
    let ly = (pos.y as f64 / scale).round();
    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());

    let cur_full_h = state
        .full_height
        .lock()
        .map(|h| h.clamp(220.0, 580.0))
        .unwrap_or(FULL_H);

    if let Ok(mut cfg) = state.config.lock() {
        let fh_changed = cfg
            .full_height
            .map(|h| (h - cur_full_h).abs() > 0.5)
            .unwrap_or(true);
        let changed = cfg.x != Some(lx)
            || cfg.y != Some(ly)
            || cfg.last_mode != cur_mode
            || fh_changed;
        if changed {
            cfg.x = Some(lx);
            cfg.y = Some(ly);
            cfg.last_mode = cur_mode;
            cfg.full_height = Some(cur_full_h);
            let _ = config::save_config(&state.data_dir, &cfg);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn animate_window_rect(
    window: &WebviewWindow,
    state: &Arc<AppState>,
    sx: f64,
    sy: f64,
    sw: f64,
    sh: f64,
    tx: f64,
    ty: f64,
    tw: f64,
    th: f64,
    scale: f64,
    dur_ms: u64,
    mode_to_emit: Option<&str>,
) {
    let my_gen = state.anim_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let state_anim = Arc::clone(state);
    let app_handle = window.app_handle().clone();
    let label = window.label().to_string();
    let mode_owned = mode_to_emit.map(|s| s.to_string());
    std::thread::spawn(move || {
        let dur = Duration::from_millis(dur_ms.max(1));
        let frame_target = Duration::from_millis(8);
        let start = std::time::Instant::now();
        let mut mode_emitted = mode_owned.is_none();

        loop {
            if state_anim.anim_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }
            let frame_start = std::time::Instant::now();
            let t = (start.elapsed().as_secs_f64() / dur.as_secs_f64()).min(1.0);
            let ease = 1.0 - (1.0 - t).powi(5);

            let cw = sw + (tw - sw) * ease;
            let ch = sh + (th - sh) * ease;
            let cx = sx + (tx - sx) * ease;
            let cy = sy + (ty - sy) * ease;

            let px = (cx * scale).round() as i32;
            let py = (cy * scale).round() as i32;
            let pw = (cw * scale).round().max(1.0) as i32;
            let ph = (ch * scale).round().max(1.0) as i32;

            let emit_mode_now = !mode_emitted && t >= 0.48;
            if emit_mode_now {
                mode_emitted = true;
            }

            let h_in = app_handle.clone();
            let lbl = label.clone();
            let mode_str = mode_owned.clone();
            let st_chk = Arc::clone(&state_anim);
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

            let dispatched = app_handle.run_on_main_thread(move || {
                if st_chk.anim_gen.load(Ordering::SeqCst) != my_gen {
                    let _ = done_tx.send(());
                    return;
                }
                if let Some(w) = h_in.get_webview_window(&lbl) {
                    #[cfg(target_os = "windows")]
                    window_ops::set_window_rect_px(&w, px, py, pw, ph);
                    #[cfg(not(target_os = "windows"))]
                    {
                        use tauri::{LogicalPosition, Position};
                        let _ = (pw, ph);
                        let _ = w.set_size(Size::Logical(LogicalSize::new(cw, ch)));
                        let _ = w.set_position(Position::Logical(LogicalPosition::new(cx, cy)));
                    }

                    let _ = w.emit_to(&lbl, "win-moved", (px, py));
                    if emit_mode_now {
                        if let Some(ref m) = mode_str {
                            let _ = w.emit_to(&lbl, "view-mode", m);
                        }
                    }
                }
                let _ = done_tx.send(());
            });

            if dispatched.is_ok() {
                let _ = done_rx.recv();
            } else {
                break;
            }

            if t >= 1.0 {
                break;
            }

            let frame_cost = frame_start.elapsed();
            if frame_cost < frame_target {
                std::thread::sleep(frame_target - frame_cost);
            }
        }

        if state_anim.anim_gen.load(Ordering::SeqCst) != my_gen {
            return;
        }
        let h_done = app_handle.clone();
        let lbl_done = label.clone();
        let mode_final = mode_owned;
        let st_done = Arc::clone(&state_anim);
        let _ = app_handle.run_on_main_thread(move || {
            if st_done.anim_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }
            if let Some(w) = h_done.get_webview_window(&lbl_done) {
                if !mode_emitted {
                    if let Some(ref m) = mode_final {
                        let _ = w.emit_to(&lbl_done, "view-mode", m);
                    }
                }
                if lbl_done == "main" {
                    let st = h_done.state::<Arc<AppState>>();
                    persist_main_window_geometry(&w, &st);
                    #[cfg(target_os = "windows")]
                    if mode_final.as_deref() == Some("full") {
                        let (mat, scheme) = st
                            .config
                            .lock()
                            .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
                            .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
                        window_ops::apply_window_material(&w, &mat, false, &scheme);
                    }
                }
                let _ = w.emit_to(&lbl_done, "backdrop-dirty", ());
            }
        });
    });
}

fn switch_mode(window: &WebviewWindow, state: &Arc<AppState>, new_mode: &str, snap_position: bool) {
    hide_toast_internal(window.app_handle(), state);
    state
        .suppress_until_ms
        .store(now_ms().saturating_add(550), Ordering::SeqCst);

    if let Ok(mut m) = state.mode.lock() {
        *m = new_mode.to_string();
    }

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
    #[cfg(target_os = "windows")]
    if new_mode != "full" {
        window_ops::apply_window_material(
            window,
            &mat,
            shaped_for_mode(&mat, new_mode),
            &scheme,
        );
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &scheme;

    let full_h = state.full_height.lock().map(|h| *h).unwrap_or(FULL_H);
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
    let (tw, th) = match new_mode {
        "dock-right" | "dock-left" => (DOCK_W, dock_h),
        "notch" => (notch_w, NOTCH_H),
        _ => (FULL_W, full_h),
    };

    let Ok(Some(mon)) = window.current_monitor() else {
        let _ = window.set_size(Size::Logical(LogicalSize::new(tw, th)));
        let _ = window.emit_to(window.label(), "view-mode", new_mode);
        #[cfg(target_os = "windows")]
        if new_mode == "full" {
            window_ops::apply_window_material(window, &mat, false, &scheme);
        }
        return;
    };

    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;

    let (sx, sy) = window
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale))
        .unwrap_or((mx + 260.0, my + 140.0));
    let (sw, sh) = window
        .outer_size()
        .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
        .unwrap_or((FULL_W, FULL_H));

    let edge_gap = edge_gap_for_material(&mat);
    let (tx, ty) = if snap_position {
        match new_mode {
            "notch" => (mx + (mw - tw) / 2.0, my + edge_gap),
            "dock-right" => {
                let cy = sy.clamp(my + 36.0, my + mh - th - 56.0);
                (mx + mw - tw - edge_gap, cy)
            }
            "dock-left" => {
                let cy = sy.clamp(my + 36.0, my + mh - th - 56.0);
                (mx + edge_gap, cy)
            }
            _ => {
                let nx = sx.clamp(mx + 44.0, mx + mw - tw - 44.0);
                let ny = sy.clamp(my + 44.0, my + mh - th - 56.0);
                (nx, ny)
            }
        }
    } else {
        let nx = sx.clamp(mx + 20.0, mx + mw - tw - 20.0);
        let ny = sy.clamp(my + 20.0, my + mh - th - 48.0);
        (nx, ny)
    };

    let _ = window.emit_to(window.label(), "view-mode-start", new_mode);
    animate_window_rect(window, state, sx, sy, sw, sh, tx, ty, tw, th, scale, 220, Some(new_mode));
}

fn resize_dock_or_notch(
    window: &WebviewWindow,
    state: &Arc<AppState>,
    mode: &str,
    enabled_count: usize,
) {
    let mat = state
        .config
        .lock()
        .map(|c| c.window_material.clone())
        .unwrap_or_else(|_| "liquid_glass".to_string());
    let (tw, th) = match mode {
        "dock-right" | "dock-left" => (DOCK_W, compute_dock_height(enabled_count, mat != "liquid_glass")),
        _ => return,
    };

    state
        .suppress_until_ms
        .store(now_ms().saturating_add(450), Ordering::SeqCst);

    let Ok(Some(mon)) = window.current_monitor() else {
        let _ = window.set_size(Size::Logical(LogicalSize::new(tw, th)));
        let _ = window.emit_to(window.label(), "backdrop-dirty", ());
        return;
    };

    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;

    let (sx, sy) = window
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale))
        .unwrap_or((mx, my));
    let (sw, sh) = window
        .outer_size()
        .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
        .unwrap_or((tw, th));

    let edge_gap = edge_gap_for_material(&mat);
    let (tx, ty) = match mode {
        "dock-right" => (mx + mw - tw - edge_gap, sy.clamp(my + 36.0, my + mh - th - 56.0)),
        "dock-left" => (mx + edge_gap, sy.clamp(my + 36.0, my + mh - th - 56.0)),
        _ => return,
    };

    if (tw - sw).abs() < 0.5
        && (th - sh).abs() < 0.5
        && (tx - sx).abs() < 0.5
        && (ty - sy).abs() < 0.5
    {
        return;
    }

    let _ = window.emit_to(window.label(), "window-resizing", ());
    animate_window_rect(window, state, sx, sy, sw, sh, tx, ty, tw, th, scale, 180, None);
}

fn evaluate_edge_snap(window: &WebviewWindow, state: &Arc<AppState>) -> bool {
    if now_ms() < state.suppress_until_ms.load(Ordering::SeqCst) {
        return false;
    }
    let Ok(Some(mon)) = window.current_monitor() else {
        return false;
    };
    let Ok(pos) = window.outer_position() else {
        return false;
    };
    let Ok(sz) = window.outer_size() else {
        return false;
    };

    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;

    let wx = pos.x as f64 / scale;
    let wy = pos.y as f64 / scale;
    let ww = sz.width as f64 / scale;

    let dist_top = wy - my;
    let dist_left = wx - mx;
    let dist_right = (mx + mw) - (wx + ww);

    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".into());
    let mat = state
        .config
        .lock()
        .map(|c| c.window_material.clone())
        .unwrap_or_else(|_| "liquid_glass".to_string());
    let is_native = is_native_material(&mat);
    let edge_gap = edge_gap_for_material(&mat);
    let snap_thr = if cur_mode == "full" {
        1.0
    } else if is_native {
        10.0
    } else {
        4.0
    };

    if dist_top <= snap_thr {
        if cur_mode != "notch" || (dist_top - edge_gap).abs() > 1.5 {
            switch_mode(window, state, "notch", true);
            return true;
        }
    } else if dist_right <= snap_thr {
        if cur_mode != "dock-right" || (dist_right - edge_gap).abs() > 1.5 {
            switch_mode(window, state, "dock-right", true);
            return true;
        }
    } else if dist_left <= snap_thr {
        if cur_mode != "dock-left" || (dist_left - edge_gap).abs() > 1.5 {
            switch_mode(window, state, "dock-left", true);
            return true;
        }
    } else if cur_mode != "full" {
        switch_mode(window, state, "full", false);
        return true;
    }
    false
}

#[tauri::command]
fn set_view_mode(window: WebviewWindow, state: tauri::State<'_, Arc<AppState>>, mode: String) {
    switch_mode(&window, &state, &mode, true);
}

#[tauri::command]
fn set_notch_width(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<AppState>>,
    width: f64,
) {
    if !width.is_finite() {
        return;
    }
    let Ok(Some(mon)) = window.current_monitor() else {
        return;
    };
    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let max_w = (mw - 80.0).max(480.0);
    let new_w = width.clamp(240.0, max_w);
    if let Ok(mut nw) = state.notch_width.lock() {
        *nw = Some(new_w);
    }
    let is_notch = state
        .mode
        .lock()
        .map(|m| m.as_str() == "notch")
        .unwrap_or(false);
    if !is_notch {
        return;
    }
    let cur_w = window
        .outer_size()
        .map(|s| s.width as f64 / scale)
        .unwrap_or(0.0);
    if (new_w - cur_w).abs() <= 1.5 {
        return;
    }
    let mat = state
        .config
        .lock()
        .map(|c| c.window_material.clone())
        .unwrap_or_else(|_| "liquid_glass".to_string());
    let tx = mx + (mw - new_w) / 2.0;
    let ty = my + edge_gap_for_material(&mat);

    state.anim_gen.fetch_add(1, Ordering::SeqCst);
    state
        .suppress_until_ms
        .store(now_ms().saturating_add(450), Ordering::SeqCst);

    window_ops::set_window_rect_logical(&window, tx, ty, new_w, NOTCH_H, scale);
    let _ = window.emit_to(window.label(), "backdrop-dirty", ());
}

#[tauri::command]
fn set_dock_height(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<AppState>>,
    height: f64,
) {
    if !height.is_finite() {
        return;
    }
    let Ok(Some(mon)) = window.current_monitor() else {
        return;
    };
    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;
    let max_h = (mh - 96.0).max(240.0);
    let new_h = height.clamp(160.0, max_h);
    if let Ok(mut dh) = state.dock_height.lock() {
        *dh = Some(new_h);
    }
    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    if !matches!(cur_mode.as_str(), "dock-right" | "dock-left") {
        return;
    }
    let (cur_w, cur_h) = window
        .outer_size()
        .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
        .unwrap_or((0.0, 0.0));
    if (new_h - cur_h).abs() <= 1.5 && (DOCK_W - cur_w).abs() <= 1.5 {
        return;
    }
    let sy = window
        .outer_position()
        .map(|p| p.y as f64 / scale)
        .unwrap_or(my + 80.0);
    let mat = state
        .config
        .lock()
        .map(|c| c.window_material.clone())
        .unwrap_or_else(|_| "liquid_glass".to_string());
    let edge_gap = edge_gap_for_material(&mat);
    let tx = if cur_mode == "dock-right" {
        mx + mw - DOCK_W - edge_gap
    } else {
        mx + edge_gap
    };
    let ty = sy.clamp(my + 36.0, (my + mh - new_h - 56.0).max(my + 36.0));

    state.anim_gen.fetch_add(1, Ordering::SeqCst);
    state
        .suppress_until_ms
        .store(now_ms().saturating_add(450), Ordering::SeqCst);

    window_ops::set_window_rect_logical(&window, tx, ty, DOCK_W, new_h, scale);
    let _ = window.emit_to(window.label(), "backdrop-dirty", ());
}

#[tauri::command]
fn set_full_height(window: WebviewWindow, state: tauri::State<'_, Arc<AppState>>, height: f64) {
    let clamped = height.clamp(220.0, 580.0);
    if let Ok(mut fh) = state.full_height.lock() {
        *fh = clamped;
    }
    if let Ok(mut cfg) = state.config.lock() {
        let changed = cfg
            .full_height
            .map(|h| (h - clamped).abs() > 0.5)
            .unwrap_or(true);
        if changed {
            cfg.full_height = Some(clamped);
            let _ = config::save_config(&state.data_dir, &cfg);
        }
    }
    let is_full = state
        .mode
        .lock()
        .map(|m| m.as_str() == "full")
        .unwrap_or(true);
    if !is_full {
        return;
    }
    let scale = window
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| m.scale_factor())
        .unwrap_or(1.0);
    let pw = (FULL_W * scale).round().max(1.0) as i32;
    let ph = (clamped * scale).round().max(1.0) as i32;

    if let Ok(sz) = window.outer_size() {
        let cur_h = sz.height as f64 / scale;
        if (sz.height as i32 - ph).abs() <= 2 && (sz.width as i32 - pw).abs() <= 2 {
            return;
        }
        if (clamped - cur_h).abs() > 2.0 {
            if let Ok(pos) = window.outer_position() {
                let sx = pos.x as f64 / scale;
                let sy = pos.y as f64 / scale;
                let sw = sz.width as f64 / scale;
                state
                    .suppress_until_ms
                    .store(now_ms().saturating_add(450), Ordering::SeqCst);
                let _ = window.emit_to(window.label(), "window-resizing", ());
                animate_window_rect(
                    &window,
                    state.inner(),
                    sx,
                    sy,
                    sw,
                    cur_h,
                    sx,
                    sy,
                    FULL_W,
                    clamped,
                    scale,
                    220,
                    None,
                );
                return;
            }
        }
    }

    state.anim_gen.fetch_add(1, Ordering::SeqCst);
    state
        .suppress_until_ms
        .store(now_ms().saturating_add(450), Ordering::SeqCst);

    #[cfg(target_os = "windows")]
    window_ops::set_window_size_px(&window, pw, ph);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pw, ph);
        let _ = window.set_size(Size::Logical(LogicalSize::new(FULL_W, clamped)));
    }
    let _ = window.emit_to(window.label(), "backdrop-dirty", ());
}

#[tauri::command]
fn open_bubbles_file(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let path = state.data_dir.join("bubbles.json");
    if !path.is_file() {
        let fallback = include_str!("../../bubbles.json");
        std::fs::write(&path, fallback.as_bytes())
            .map_err(|e| format!("初始化 bubbles.json 失败: {e}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("notepad.exe")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("打开记事本失败: {e}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
    }
    Ok(())
}

fn start_toast_item(app: &AppHandle, state: &Arc<AppState>, payload: bubble::ToastPayload) {
    let id = {
        let Ok(mut ts) = state.toast_state.lock() else {
            return;
        };
        ts.next_id += 1;
        let id = ts.next_id;
        ts.active_id = Some(id);
        id
    };

    if let Some(toast_win) = app.get_webview_window("toast") {
        let (mat, scheme) = state
            .config
            .lock()
            .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
            .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
        let mica_bg = if mat == "mica" {
            let is_light = window_ops::resolve_is_light_theme(&scheme);
            #[cfg(target_os = "windows")]
            if let Some(main_win) = app.get_webview_window("main") {
                capture::sample_active_mica_rgb(&main_win, state, is_light);
            }
            Some(window_ops::resolve_mica_bg_css(state, is_light))
        } else {
            None
        };
        let tw_prep = toast_win.clone();
        let was_vis = toast_win.is_visible().unwrap_or(false);
        let mat_for_main = mat.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let _ = app.run_on_main_thread(move || {
            if was_vis {
                window_ops::show_window_noactivate(&tw_prep, false);
            }
            #[cfg(target_os = "windows")]
            window_ops::apply_window_material(
                &tw_prep,
                &mat_for_main,
                mat_for_main == "liquid_glass",
                &scheme,
            );
            #[cfg(not(target_os = "windows"))]
            let _ = (&mat_for_main, &scheme);
            let _ = done_tx.send(());
        });
        let _ = done_rx.recv();
        let _ = toast_win.emit_to(
            "toast",
            "toast-prepare",
            ToastPrepareEvent {
                id,
                source_label: payload.source_label,
                badge_text: payload.badge_text,
                text: payload.text,
                accent: payload.accent,
                duration_ms: payload.duration_ms,
                items: payload.items,
                mica_bg,
            },
        );
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn clear_toast_backdrop(wt: &WebviewWindow) {
    let _ = wt.set_effects(None);
    if let Ok(hwnd) = wt.hwnd() {
        unsafe {
            window_ops::set_swca_accent(hwnd.0 as *mut core::ffi::c_void, 0, 0, 0);
        }
    }
}

fn hide_toast_internal(app: &AppHandle, state: &Arc<AppState>) {
    let had_toast = {
        let Ok(mut ts) = state.toast_state.lock() else {
            return;
        };
        let active = ts.active_id.is_some() || !ts.queue.is_empty();
        ts.queue.clear();
        ts.active_id = None;
        active
    };
    if !had_toast {
        return;
    }
    let _ = app.emit_to("toast", "toast-force-hide", ());
    if let Some(toast_win) = app.get_webview_window("toast") {
        let tw = toast_win.clone();
        let _ = app.run_on_main_thread(move || {
            #[cfg(target_os = "windows")]
            clear_toast_backdrop(&tw);
            window_ops::show_window_noactivate(&tw, false);
        });
    }
}

pub(crate) fn enqueue_toast(
    app: &AppHandle,
    state: &Arc<AppState>,
    payload: bubble::ToastPayload,
    priority: bool,
) {
    let should_start_now = {
        let Ok(mut ts) = state.toast_state.lock() else {
            return;
        };
        if priority {
            ts.queue.clear();
            ts.active_id = None;
            true
        } else if ts.active_id.is_some() {
            if ts.queue.len() < 3 {
                ts.queue.push_back(payload.clone());
            }
            false
        } else {
            true
        }
    };

    if priority {
        if let Some(toast_win) = app.get_webview_window("toast") {
            let _ = toast_win.emit_to("toast", "toast-force-hide", ());
        }
    }
    if should_start_now {
        start_toast_item(app, state, payload);
    }
}

#[tauri::command]
fn trigger_poke_bubble(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
    let cache = state
        .cache
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let snap = current_snapshot(&state, Vec::new());
    let payload = state
        .bubble_engine
        .lock()
        .ok()
        .and_then(|mut eng| eng.poke_hakimi(&state.data_dir, &cache, &snap));
    if let Some(p) = payload {
        enqueue_toast(&app, &state, p, true);
    }
}

#[tauri::command]
fn test_bubble_cycle(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
    let payload = state
        .bubble_engine
        .lock()
        .ok()
        .map(|mut eng| eng.next_test_toast(&state.data_dir));
    if let Some(p) = payload {
        enqueue_toast(&app, &state, p, true);
    }
}

#[tauri::command]
fn position_and_show_toast(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    id: u64,
    body_w: f64,
    body_h: f64,
) -> Result<ToastLayoutResponse, String> {
    let is_active = state
        .toast_state
        .lock()
        .map(|ts| ts.active_id == Some(id))
        .unwrap_or(false);
    if !is_active {
        return Err("stale toast id".to_string());
    }

    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    let main_win = app
        .get_webview_window("main")
        .ok_or_else(|| "main window missing".to_string())?;
    let toast_win = app
        .get_webview_window("toast")
        .ok_or_else(|| "toast window missing".to_string())?;

    let mon = main_win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| main_win.primary_monitor().ok().flatten())
        .ok_or_else(|| "no monitor".to_string())?;
    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;

    let (main_x, main_y) = main_win
        .outer_position()
        .map(|p| (p.x as f64 / scale, p.y as f64 / scale))
        .unwrap_or((mx + 260.0, my + 150.0));
    let (main_w, main_h) = main_win
        .outer_size()
        .map(|s| (s.width as f64 / scale, s.height as f64 / scale))
        .unwrap_or((FULL_W, FULL_H));

    let bw = body_w.clamp(140.0, 290.0);
    let bh = body_h.clamp(38.0, 220.0);
    let mat = state
        .config
        .lock()
        .map(|c| c.window_material.clone())
        .unwrap_or_else(|_| "liquid_glass".to_string());
    let beak_pad = if is_native_material(&mat) { 0.0 } else { 10.0 };

    let (tx, ty, win_w, win_h, anchor, u_mode, pointer_offset) = match cur_mode.as_str() {
        "dock-right" => {
            let ww = bw + beak_pad;
            let wh = bh;
            let x = (main_x - ww - 4.0).clamp(mx + 4.0, (mx + mw - ww - 4.0).max(mx + 4.0));
            let star_y = main_y + 34.0;
            let y = (star_y - 24.0).clamp(my + 8.0, (my + mh - wh - 44.0).max(my + 8.0));
            let ptr = (star_y - y).clamp(20.0, (wh - 20.0).max(20.0));
            (x, y, ww, wh, "right".to_string(), 4, ptr)
        }
        "dock-left" => {
            let ww = bw + beak_pad;
            let wh = bh;
            let x = (main_x + main_w + 4.0).clamp(mx + 4.0, (mx + mw - ww - 4.0).max(mx + 4.0));
            let star_y = main_y + 34.0;
            let y = (star_y - 24.0).clamp(my + 8.0, (my + mh - wh - 44.0).max(my + 8.0));
            let ptr = (star_y - y).clamp(20.0, (wh - 20.0).max(20.0));
            (x, y, ww, wh, "left".to_string(), 5, ptr)
        }
        "notch" => {
            let ww = bw;
            let wh = bh + beak_pad;
            let y = (main_y + main_h + 4.0).clamp(my + 4.0, (my + mh - wh - 44.0).max(my + 4.0));
            let star_x = main_x + 40.0;
            let x = (star_x - 36.0).clamp(mx + 8.0, (mx + mw - ww - 8.0).max(mx + 8.0));
            let ptr = (star_x - x).clamp(20.0, (ww - 20.0).max(20.0));
            (x, y, ww, wh, "top".to_string(), 6, ptr)
        }
        _ => {
            let ww = bw;
            let wh = bh + beak_pad;
            let above_y = main_y - wh - 6.0;
            let (y, anc, um) = if above_y >= my + 8.0 {
                (above_y, "bottom".to_string(), 7)
            } else {
                let below_y = (main_y + main_h + 6.0).min((my + mh - wh - 44.0).max(my + 8.0));
                (below_y, "top".to_string(), 6)
            };
            let x = (main_x + (main_w - ww) * 0.5)
                .clamp(mx + 8.0, (mx + mw - ww - 8.0).max(mx + 8.0));
            let ptr = (main_x + main_w * 0.5 - x).clamp(20.0, (ww - 20.0).max(20.0));
            (x, y, ww, wh, anc, um, ptr)
        }
    };

    let px = (tx * scale).round() as i32;
    let py = (ty * scale).round() as i32;
    let pw = (win_w * scale).round().max(1.0) as i32;
    let ph = (win_h * scale).round().max(1.0) as i32;

    let want_top = state
        .config
        .lock()
        .map(|c| c.always_on_top)
        .unwrap_or(true)
        && !state.temp_unpinned.load(Ordering::Relaxed);

    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let tw_clone = toast_win.clone();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "windows")]
        window_ops::set_window_rect_topmost_px(&tw_clone, px, py, pw, ph, want_top);
        #[cfg(not(target_os = "windows"))]
        {
            use tauri::{LogicalPosition, Position};
            let _ = (px, py, pw, ph, want_top);
            let _ = tw_clone.set_size(Size::Logical(LogicalSize::new(win_w, win_h)));
            let _ = tw_clone.set_position(Position::Logical(LogicalPosition::new(tx, ty)));
        }
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv();

    Ok(ToastLayoutResponse {
        u_mode,
        anchor,
        pointer_offset,
        win_w,
        win_h,
    })
}

#[tauri::command]
fn reveal_toast(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    id: u64,
    height: Option<f64>,
) {
    let is_active = state
        .toast_state
        .lock()
        .map(|ts| ts.active_id == Some(id))
        .unwrap_or(false);
    if !is_active {
        return;
    }
    if let Some(toast_win) = app.get_webview_window("toast") {
        let tw = toast_win.clone();
        let target_h = height.filter(|h| h.is_finite()).map(|h| h.clamp(48.0, 230.0));
        let _ = app.run_on_main_thread(move || {
            if let Some(nh) = target_h {
                if let (Ok(sz), Ok(Some(mon))) = (tw.outer_size(), tw.current_monitor()) {
                    let scale = mon.scale_factor();
                    let cur_h = sz.height as f64 / scale;
                    if (nh - cur_h).abs() > 1.0 {
                        #[cfg(target_os = "windows")]
                        {
                            let pw = sz.width as i32;
                            let ph = (nh * scale).round().max(1.0) as i32;
                            window_ops::set_window_size_px(&tw, pw, ph);
                        }
                        #[cfg(not(target_os = "windows"))]
                        {
                            let cur_w = sz.width as f64 / scale;
                            let _ = tw.set_size(Size::Logical(LogicalSize::new(cur_w, nh)));
                        }
                    }
                }
            }
            window_ops::show_window_noactivate(&tw, true);
        });
    }
}

#[tauri::command]
fn toast_finished(app: AppHandle, state: tauri::State<'_, Arc<AppState>>, id: u64) {
    let next_payload = {
        let Ok(mut ts) = state.toast_state.lock() else {
            return;
        };
        if ts.active_id != Some(id) {
            return;
        }
        ts.active_id = None;
        ts.queue.pop_front()
    };

    if let Some(p) = next_payload {
        start_toast_item(&app, &state, p);
    } else if let Some(toast_win) = app.get_webview_window("toast") {
        let tw = toast_win.clone();
        let _ = app.run_on_main_thread(move || {
            #[cfg(target_os = "windows")]
            clear_toast_backdrop(&tw);
            window_ops::show_window_noactivate(&tw, false);
        });
    }
}

#[derive(Debug, Clone, Serialize)]
struct MenuOpenEvent {
    show_expand: bool,
    material: String,
    color_scheme: String,
}

#[tauri::command]
fn get_compact_menu_state(state: tauri::State<'_, Arc<AppState>>) -> MenuOpenEvent {
    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    let (material, color_scheme) = state
        .config
        .lock()
        .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
        .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
    MenuOpenEvent {
        show_expand: cur_mode != "full",
        material,
        color_scheme,
    }
}

fn ensure_compact_menu_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    if let Some(w) = app.get_webview_window("menu") {
        return Ok(w);
    }
    let w = tauri::WebviewWindowBuilder::new(
        app,
        "menu",
        tauri::WebviewUrl::App("menu.html".into()),
    )
    .title("LiquidQuota · 快捷菜单")
    .inner_size(156.0, 148.0)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .skip_taskbar(true)
    .always_on_top(true)
    .visible(false)
    .build()
    .map_err(|e| format!("创建快捷菜单窗口失败: {e}"))?;

    #[cfg(target_os = "windows")]
    if let Ok(hwnd) = w.hwnd() {
        use windows_sys::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWCP_DONOTROUND, DWMWA_BORDER_COLOR,
            DWMWA_WINDOW_CORNER_PREFERENCE,
        };
        let raw = hwnd.0 as *mut core::ffi::c_void;
        unsafe {
            let border_none: u32 = 0xFFFFFFFE;
            let _ = DwmSetWindowAttribute(
                raw,
                DWMWA_BORDER_COLOR as u32,
                &border_none as *const _ as *const core::ffi::c_void,
                core::mem::size_of::<u32>() as u32,
            );
            let corner: i32 = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                raw,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &corner as *const _ as *const core::ffi::c_void,
                core::mem::size_of::<i32>() as u32,
            );
        }
    }
    Ok(w)
}

#[tauri::command]
fn open_compact_menu(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    x: f64,
    y: f64,
) -> Result<(), String> {
    let win = ensure_compact_menu_window(&app)?;
    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    let show_expand = cur_mode != "full";
    let menu_w = 156.0_f64;
    let menu_h = if show_expand { 182.0_f64 } else { 148.0_f64 };

    let (mat, scheme) = state
        .config
        .lock()
        .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
        .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));

    let mon_opt = win
        .available_monitors()
        .ok()
        .and_then(|mons| {
            mons.into_iter().find(|m| {
                let s = m.scale_factor();
                let mx = m.position().x as f64 / s;
                let my = m.position().y as f64 / s;
                let mw = m.size().width as f64 / s;
                let mh = m.size().height as f64 / s;
                x >= mx && x < mx + mw && y >= my && y < my + mh
            })
        })
        .or_else(|| {
            app.get_webview_window("main")
                .and_then(|m| m.current_monitor().ok().flatten())
        })
        .or_else(|| win.primary_monitor().ok().flatten());

    let (tx, ty, scale) = if let Some(mon) = mon_opt {
        let s = mon.scale_factor();
        let mx = mon.position().x as f64 / s;
        let my = mon.position().y as f64 / s;
        let mw = mon.size().width as f64 / s;
        let mh = mon.size().height as f64 / s;
        let px = if x + menu_w <= mx + mw - 6.0 {
            x
        } else {
            x - menu_w
        }
        .clamp(mx + 6.0, (mx + mw - menu_w - 6.0).max(mx + 6.0));
        let py = if y + menu_h <= my + mh - 44.0 {
            y
        } else {
            y - menu_h
        }
        .clamp(my + 6.0, (my + mh - menu_h - 44.0).max(my + 6.0));
        (px, py, s)
    } else {
        (x, y, 1.0)
    };

    let payload = MenuOpenEvent {
        show_expand,
        material: mat.clone(),
        color_scheme: scheme.clone(),
    };
    let w_clone = win.clone();
    let _ = app.run_on_main_thread(move || {
        #[cfg(target_os = "windows")]
        {
            let px = (tx * scale).round() as i32;
            let py = (ty * scale).round() as i32;
            let pw = (menu_w * scale).round().max(1.0) as i32;
            let ph = (menu_h * scale).round().max(1.0) as i32;
            window_ops::set_window_rect_topmost_px(&w_clone, px, py, pw, ph, true);
            window_ops::apply_window_material(&w_clone, &mat, false, &scheme);
        }
        #[cfg(not(target_os = "windows"))]
        {
            use tauri::{LogicalPosition, Position};
            let _ = scale;
            let _ = w_clone.set_size(Size::Logical(LogicalSize::new(menu_w, menu_h)));
            let _ = w_clone.set_position(Position::Logical(LogicalPosition::new(tx, ty)));
        }
        let _ = w_clone.show();
        let _ = w_clone.set_focus();
        let _ = w_clone.emit_to("menu", "menu-open", &payload);
    });
    Ok(())
}

#[tauri::command]
fn hide_compact_menu(app: AppHandle) {
    if let Some(w) = app.get_webview_window("menu") {
        let _ = app.run_on_main_thread(move || {
            let _ = w.hide();
        });
    }
}

#[tauri::command]
async fn compact_menu_action(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    action: String,
) -> Result<(), String> {
    if let Some(mw) = app.get_webview_window("menu") {
        let mw_hide = mw.clone();
        let _ = app.run_on_main_thread(move || {
            let _ = mw_hide.hide();
        });
    }
    match action.as_str() {
        "expand" => {
            let app_m = app.clone();
            let st_m = Arc::clone(&*state);
            let _ = app.run_on_main_thread(move || {
                if let Some(w) = app_m.get_webview_window("main") {
                    switch_mode(&w, &st_m, "full", true);
                }
            });
        }
        "refresh" => {
            reset_refresh_backoff(&state);
            let mask = state
                .config
                .lock()
                .map(|c| enabled_refresh_mask(&c))
                .unwrap_or(0);
            let app_r = app.clone();
            let st_r = Arc::clone(&*state);
            tauri::async_runtime::spawn(async move {
                let _ = run_refresh_inner(&app_r, &st_r, mask, true).await;
            });
        }
        "insights" => {
            window_ops::open_insights_window_inner(&app)?;
        }
        "settings" => {
            window_ops::open_settings_window_inner(&app)?;
        }
        "exit" => {
            app.exit(0);
        }
        _ => {}
    }
    Ok(())
}

#[tauri::command]
fn close_app(app: AppHandle) {
    app.exit(0);
}

fn current_snapshot(state: &Arc<AppState>, flash_ids: Vec<String>) -> QuotaSnapshot {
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

fn commit_snapshot(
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
    if agy_auth_alert {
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
    mask
}

fn target_fingerprint(target: u8, cfg: &AppConfig, cache: &QuotaCache) -> String {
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
        TARGET_STUDIO => format!(
            "st:{:?}",
            if cfg.show_studio && cache.studio.ok { cache.studio.peak_pct } else { None },
        ),
        _ => String::new(),
    }
}

/// 子集刷新只更新本次涉及的来源通道状态；未涉及的来源保留上一次状态，避免单池提速刷新把其它来源闪成“缓存”。
fn preserve_untargeted_channel_states(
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
}

fn reset_refresh_backoff(state: &Arc<AppState>) {
    if let Ok(mut sched) = state.refresh_sched.lock() {
        sched.reset_backoff();
    }
}

fn update_agy_auth_streak(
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
        && (cache.agy.mode == "api" || cache.agy.mode.starts_with("cdp"))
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

fn record_refresh_outcome(
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
    targets: u8,
    track_activity: bool,
) -> bool {
    let now = api_client::now_unix_secs();
    let has_429 = snapshot.message.contains("429");
    let is_fail = has_429 || (snapshot.status != "live" && !snapshot.message.is_empty());
    let fps: Vec<(u8, String)> = [TARGET_GEM, TARGET_AGY, TARGET_STUDIO]
        .into_iter()
        .filter(|t| targets & t != 0)
        .map(|t| (t, target_fingerprint(t, cfg, cache)))
        .collect();

    if let Ok(mut sched) = state.refresh_sched.lock() {
        record_success(&mut sched, now, targets, track_activity, &fps);
        if is_fail {
            record_failure(&mut sched, now);
        } else {
            sched.reset_backoff();
        }
        let cutoff = (now as i64) - 3600;
        sched.triggered_reset_ts.retain(|&ts| ts >= cutoff);
    }

    update_agy_auth_streak(state, cfg, cache, snapshot, targets)
}

pub(crate) fn collect_enabled_reset_ts(cfg: &AppConfig, cache: &QuotaCache) -> Vec<f64> {
    let mut out = Vec::with_capacity(6);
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

fn clear_debug_mock_state(app: &AppHandle, state: &Arc<AppState>) {
    let was_mock = state.debug_mock_active.swap(false, Ordering::SeqCst);
    if let Ok(mut g) = state.debug_mock_snapshot.lock() {
        *g = None;
    }
    if was_mock {
        let _ = app.emit("debug-mock-cleared", ());
    }
}

fn record_telemetry_observations(
    app: &AppHandle,
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
) {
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
        let _ = app.emit("calibrate-progress", "正在连接已启用的 Google 服务...");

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
        )
        .await;
        preserve_untargeted_channel_states(state, &cache, &mut snapshot, mask);

        let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, mask, true);
        record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
        let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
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

fn drain_pending_refresh(app: &AppHandle, state: &Arc<AppState>) {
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
    )
    .await;
    preserve_untargeted_channel_states(state, &cache, &mut snapshot, TARGET_AGY);

    let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, TARGET_AGY, false);
    record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
    let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
    drop(guard);
    drain_pending_refresh(app, state);
    committed
}

#[tauri::command]
fn get_local_telemetry(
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
fn get_telemetry_badges(
    state: tauri::State<'_, Arc<AppState>>,
) -> HashMap<String, local_telemetry::PoolBadge> {
    state
        .telemetry
        .lock()
        .map(|tel| tel.build_pool_badges())
        .unwrap_or_default()
}

pub(crate) fn merge_gemini_desktop_live(
    state: &AppState,
    summary: &mut local_telemetry::LiveWorkSummary,
) {
    if let Ok(gem) = state.gemini_desktop.lock() {
        if let Some(gem_pool) = gem.to_pool_live_state() {
            summary.by_source.insert("gem".to_string(), gem_pool);
        }
    }
}

#[tauri::command]
async fn set_gemini_model_alias(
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
async fn trigger_gemini_sync_now(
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
async fn get_gemini_sync_summary(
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
async fn get_live_work_summary(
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
        merge_gemini_desktop_live(&state_arc, &mut summary);
        summary
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_insights_data(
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
async fn get_pricing_info(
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
async fn sync_pricing_now(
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
fn export_telemetry_data(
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
async fn get_quota_snapshot(state: tauri::State<'_, Arc<AppState>>) -> Result<QuotaSnapshot, String> {
    let state_arc = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || current_snapshot(&state_arc, Vec::new()))
        .await
        .map_err(|e| e.to_string())
}

#[derive(Clone, Serialize)]
struct PoolRefreshStatus {
    id: String,
    family: String,
    state: String,
    last_refresh_ts: f64,
}

#[derive(Clone, Serialize)]
struct RefreshSchedStatus {
    mode: String,
    refresh_seconds: i64,
    pools: Vec<PoolRefreshStatus>,
}

#[tauri::command]
fn get_refresh_sched_status(state: tauri::State<'_, Arc<AppState>>) -> RefreshSchedStatus {
    let (refresh_seconds, enabled_mask) = {
        let cfg = state.config.lock().map(|c| c.clone()).unwrap_or_default();
        (cfg.refresh_seconds, enabled_refresh_mask(&cfg))
    };
    let now = api_client::now_unix_secs();
    let idle = get_user_idle_secs();

    let mut pools = Vec::new();
    if let Ok(sched) = state.refresh_sched.lock() {
        let fg_mask = sched.last_fg_mask;
        for (target, id, family) in [
            (TARGET_GEM, "gem", "W"),
            (TARGET_AGY, "agy", "L"),
            (TARGET_STUDIO, "studio", "W"),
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
    }
}

#[tauri::command]
async fn get_workbuddy_summary(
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
async fn get_wb_billing(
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
async fn refresh_wb_billing(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<workbuddy_billing::WbBilling, String> {
    let data_dir = state.data_dir.clone();
    match workbuddy_billing::fetch_billing(&state.http_client, &data_dir).await {
        Ok(b) => {
            if let Ok(mut g) = state.wb_billing.lock() {
                *g = b.clone();
            }
            let _ = app.emit("wb-billing-updated", &b);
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
            Err(e)
        }
    }
}

#[tauri::command]
fn open_wb_login(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<String, String> {
    let wait_msg = "请在新打开的 WorkBuddy 登录窗口完成登录，成功后会自动同步积分余额与到期批次".to_string();
    if state
        .wb_login_watching
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Ok(wait_msg);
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
async fn refresh_quota(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    reset_refresh_backoff(&state);
    let mask = state
        .config
        .lock()
        .map(|c| enabled_refresh_mask(&c))
        .unwrap_or(0);
    Ok(run_refresh_inner(&app, &state, mask, true).await)
}

#[tauri::command]
fn apply_debug_mock_snapshot(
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
async fn toggle_debug_preview_all(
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
fn apply_debug_work_state(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    mode: String,
) -> Result<local_telemetry::LiveWorkSummary, String> {
    let trimmed = mode.trim();
    if trimmed.is_empty() || trimmed == "clear" {
        if let Ok(mut g) = state.debug_work_override.lock() {
            *g = None;
        }
        let real = state
            .telemetry
            .lock()
            .map(|tel| tel.live_work_summary())
            .unwrap_or_default();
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
fn apply_debug_glass_tuning(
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
fn get_debug_glass_tuning(
    state: tauri::State<'_, Arc<AppState>>,
) -> Option<serde_json::Value> {
    state
        .debug_glass_tuning
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

#[tauri::command]
fn clear_debug_mock(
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
    let real_work = state
        .telemetry
        .lock()
        .map(|tel| tel.live_work_summary())
        .unwrap_or_default();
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

    let mut snapshot = api_client::calibrate_all_cdp(
        &state.cdp_lock,
        &state.data_dir,
        &cfg,
        &mut cache,
        &mut history,
        |msg| {
            let _ = app.emit("calibrate-progress", msg);
        },
    )
    .await;

    let targets = enabled_refresh_mask(&cfg);
    preserve_untargeted_channel_states(state, &cache, &mut snapshot, targets);
    let agy_auth_alert = record_refresh_outcome(state, &cfg, &cache, &snapshot, targets, true);
    record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
    let committed = commit_snapshot(app, state, cache, history, snapshot, agy_auth_alert);
    drop(guard);
    drain_pending_refresh(app, state);
    committed
}

#[tauri::command]
async fn calibrate_all(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<QuotaSnapshot, String> {
    clear_debug_mock_state(&app, &state);
    Ok(calibrate_all_inner(&app, &state).await)
}

#[tauri::command]
fn open_login_browser(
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

#[tauri::command]
fn get_config(state: tauri::State<'_, Arc<AppState>>) -> AppConfig {
    let mut cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    cfg.auto_start = config::is_windows_autostart_enabled();
    cfg
}

#[tauri::command]
fn save_config(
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
    let live_full_h = state
        .full_height
        .lock()
        .ok()
        .map(|h| h.clamp(220.0, 580.0))
        .filter(|h| h.is_finite());
    new_config.full_height = old_cfg
        .full_height
        .filter(|h| h.is_finite())
        .map(|h| h.clamp(220.0, 580.0))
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

    if (need_gem_backfill || need_ag_gem_backfill || need_ag_cg_backfill || need_studio_backfill)
        && state.data_dir.join("browser_profile").is_dir()
    {
        let app_bg = app.clone();
        let state_bg = Arc::clone(&*state);
        let backfill_mask = enabled_refresh_mask(&new_config);
        tauri::async_runtime::spawn(async move {
            let _ = run_refresh_inner(&app_bg, &state_bg, backfill_mask, false).await;
        });
    }

    Ok(new_config)
}

#[tauri::command]
fn sync_system_theme(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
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
fn cycle_sparkline_window(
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
fn set_sparkline_window(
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

fn restore_main_window(win: &WebviewWindow, cfg: &AppConfig) {
    let enabled_count = enabled_source_count(cfg);
    let mode = cfg.last_mode.as_str();
    let full_h = cfg
        .full_height
        .map(|h| h.clamp(220.0, 580.0))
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
        .map(|h| h.clamp(220.0, 580.0))
        .unwrap_or(FULL_H);

    let state = Arc::new(AppState {
        mode: Mutex::new(init_mode.clone()),
        full_height: Mutex::new(init_full_h),
        dock_height: Mutex::new(None),
        notch_width: Mutex::new(None),
        anim_gen: AtomicU64::new(0),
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
        http_client: Arc::new(AsyncMutex::new(http_client)),
        cdp_lock: Arc::new(AsyncMutex::new(())),
        last_status: Mutex::new(init_status),
        last_channels: Mutex::new(init_channels),
        bubble_engine: Mutex::new(bubble_engine),
        toast_state: Mutex::new(ToastQueueState::default()),
        tray_topmost: Mutex::new(None),
        hidden_in_tray: AtomicBool::new(false),
        temp_unpinned: AtomicBool::new(false),
        active_detail_source: Mutex::new(None),
        active_mica_rgb: Mutex::new(None),
        telemetry: Mutex::new(telemetry),
        workbuddy: Mutex::new(wb_telemetry),
        wb_billing: Mutex::new(wb_billing_cache),
        gemini_desktop: Mutex::new(providers::gemini::GeminiDesktopMonitor::new()),
        gemini_sync: Mutex::new(providers::gemini::GeminiSyncState::default()),
        gemini_sync_notify: Arc::new(tokio::sync::Notify::new()),
        gemini_sync_epoch: Arc::new(AtomicU64::new(0)),
        gemini_sync_cancel: Arc::new(tokio::sync::Notify::new()),
        wb_login_watching: AtomicBool::new(false),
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
            let item_sep = PredefinedMenuItem::separator(app)?;
            let item_exit = MenuItem::with_id(app, "tray_exit", "退出挂件", true, None::<&str>)?;

            if let Ok(mut guard) = state_for_setup.tray_topmost.lock() {
                *guard = Some(item_topmost.clone());
            }

            let tray_menu = Menu::with_items(
                app,
                &[
                    &item_toggle,
                    &item_refresh,
                    &item_topmost,
                    &item_insights,
                    &item_settings,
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
            }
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
            if label != "main" && label != "settings" && label != "detail" && label != "insights" {
                return;
            }
            if matches!(label.as_str(), "settings" | "detail" | "insights") {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                    let _ = window.emit_to(&label, "window-hidden", ());
                    if label == "settings" {
                        window_ops::close_debug_preview_windows(window.app_handle());
                    } else if label == "detail" {
                        if let Ok(mut g) = state_for_events.active_detail_source.lock() {
                            *g = None;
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
            set_view_mode,
            set_dock_height,
            set_notch_width,
            set_full_height,
            window_ops::open_settings_window,
            window_ops::reveal_settings_window,
            window_ops::open_insights_window,
            window_ops::reveal_insights_window,
            window_ops::open_external_url,
            detail::get_source_detail,
            detail::toggle_source_detail,
            detail::reveal_detail_window,
            window_ops::hide_popup_window,
            detail::close_detail_window,
            open_bubbles_file,
            trigger_poke_bubble,
            test_bubble_cycle,
            position_and_show_toast,
            reveal_toast,
            toast_finished,
            open_compact_menu,
            get_compact_menu_state,
            hide_compact_menu,
            compact_menu_action,
            close_app,
            get_quota_snapshot,
            get_refresh_sched_status,
            get_workbuddy_summary,
            get_wb_billing,
            get_gemini_sync_summary,
            trigger_gemini_sync_now,
            set_gemini_model_alias,
            refresh_wb_billing,
            open_wb_login,
            get_local_telemetry,
            get_telemetry_badges,
            get_live_work_summary,
            get_insights_data,
            get_pricing_info,
            sync_pricing_now,
            export_telemetry_data,
            refresh_quota,
            apply_debug_mock_snapshot,
            apply_debug_work_state,
            apply_debug_glass_tuning,
            get_debug_glass_tuning,
            toggle_debug_preview_all,
            clear_debug_mock,
            calibrate_all,
            open_login_browser,
            get_config,
            save_config,
            sync_system_theme,
            cycle_sparkline_window,
            set_sparkline_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
