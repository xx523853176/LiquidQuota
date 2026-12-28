use crate::bubble;
use crate::capture;
use crate::config;
use crate::window_ops;
use crate::{
    compute_dock_height, compute_notch_width, current_snapshot, edge_gap_for_material,
    enabled_refresh_mask, enabled_source_count, is_native_material, reset_refresh_backoff,
    run_refresh_inner, shaped_for_mode, AppState, DOCK_W, FULL_H, FULL_W, NOTCH_H,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, LogicalSize, Manager, Size, WebviewWindow};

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
pub(crate) struct ToastLayoutResponse {
    u_mode: i32,
    anchor: String,
    pointer_offset: f64,
    win_w: f64,
    win_h: f64,
}
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn persist_main_window_geometry(window: &WebviewWindow, state: &Arc<AppState>) {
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
        .map(|h| h.clamp(220.0, crate::MAX_FULL_H))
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

fn defer_resize(state: &AppState) -> bool {
    state.mode_target.lock().is_ok_and(|target| target.is_some())
        || state.drag_watch_labels.lock().is_ok_and(|labels| labels.contains("main"))
}

fn finish_mode(window: &WebviewWindow, state: &AppState, mode: &str) {
    #[cfg(target_os = "windows")]
    if mode == "full" {
        let (mat, scheme, _) = window_ops::read_popup_style(window.app_handle());
        window_ops::apply_window_material(window, &mat, false, &scheme);
    }
    if let Ok(mut target) = state.mode_target.lock() {
        *target = None;
    }
    let _ = window.emit_to(window.label(), "view-mode-end", mode);
}

// Transfer movement to Windows only after retiring all queued position writes.
// Finish any interrupted morph at the current position, never at the old snap point.
#[tauri::command]
pub(crate) fn start_main_drag(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if window.label() != "main" {
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    if !crate::is_left_mouse_down() {
        return Err("鼠标已松开".into());
    }
    state.anim_gen.fetch_add(1, Ordering::SeqCst);
    let target = state.mode_target.lock().ok().and_then(|g| *g);
    if let Some((width, height)) = target {
        let mode = state.mode.lock().map_err(|e| e.to_string())?.clone();
        let _ = window.set_size(Size::Logical(LogicalSize::new(width, height)));
        let _ = window.emit_to("main", "view-mode", &mode);
        finish_mode(&window, &state, &mode);
    }
    state.suppress_until_ms.store(0, Ordering::SeqCst);
    window.start_dragging().map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn animate_window_rect(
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
    // A background measurement must never cancel the frame publishing view-mode.
    if let Ok(mut target) = state.mode_target.lock() {
        if mode_to_emit.is_some() {
            *target = Some((tw, th));
        } else if target.is_some() {
            return;
        }
    }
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
                    if let Some(ref mode) = mode_final {
                        finish_mode(&w, &st, mode);
                    }
                }
                let _ = w.emit_to(&lbl_done, "backdrop-dirty", ());
            }
        });
    });
}

pub(crate) fn switch_mode(window: &WebviewWindow, state: &Arc<AppState>, new_mode: &str, snap_position: bool) {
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
        state.anim_gen.fetch_add(1, Ordering::SeqCst);
        let _ = window.set_size(Size::Logical(LogicalSize::new(tw, th)));
        let _ = window.emit_to(window.label(), "view-mode", new_mode);
        finish_mode(window, state, new_mode);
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

pub(crate) fn resize_dock_or_notch(
    window: &WebviewWindow,
    state: &Arc<AppState>,
    mode: &str,
    enabled_count: usize,
) {
    if defer_resize(state) {
        return;
    }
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

pub(crate) fn evaluate_edge_snap(window: &WebviewWindow, state: &Arc<AppState>) -> bool {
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
pub(crate) fn set_view_mode(window: WebviewWindow, state: tauri::State<'_, Arc<AppState>>, mode: String) {
    if !state.mode.lock().is_ok_and(|m| *m == mode) {
        switch_mode(&window, &state, &mode, true);
    }
}

#[tauri::command]
pub(crate) fn set_notch_width(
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
    if !is_notch || defer_resize(&state) {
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
pub(crate) fn set_dock_height(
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
    if !matches!(cur_mode.as_str(), "dock-right" | "dock-left") || defer_resize(&state) {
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
pub(crate) fn set_full_height(
    window: WebviewWindow,
    state: tauri::State<'_, Arc<AppState>>,
    height: f64,
    cache_only: Option<bool>,
) {
    if !height.is_finite() {
        return;
    }
    let clamped = height.clamp(220.0, crate::MAX_FULL_H);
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
    if cache_only.unwrap_or(false) || !is_full || defer_resize(&state) {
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
pub(crate) fn open_bubbles_file(state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    let path = state.data_dir.join("bubbles.json");
    if !path.is_file() {
        let fallback = include_str!("../../../bubbles.json");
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

pub(crate) fn hide_toast_internal(app: &AppHandle, state: &Arc<AppState>) {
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
pub(crate) fn trigger_poke_bubble(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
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
pub(crate) fn test_bubble_cycle(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) {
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
pub(crate) fn position_and_show_toast(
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
pub(crate) fn reveal_toast(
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
pub(crate) fn toast_finished(app: AppHandle, state: tauri::State<'_, Arc<AppState>>, id: u64) {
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
pub(crate) struct MenuOpenEvent {
    show_expand: bool,
    material: String,
    color_scheme: String,
}

#[tauri::command]
pub(crate) fn get_compact_menu_state(state: tauri::State<'_, Arc<AppState>>) -> MenuOpenEvent {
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

pub(crate) fn ensure_compact_menu_window(app: &AppHandle) -> Result<WebviewWindow, String> {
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
pub(crate) fn open_compact_menu(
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
pub(crate) fn hide_compact_menu(app: AppHandle) {
    if let Some(w) = app.get_webview_window("menu") {
        let _ = app.run_on_main_thread(move || {
            let _ = w.hide();
        });
    }
}

#[tauri::command]
pub(crate) async fn compact_menu_action(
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
pub(crate) fn close_app(app: AppHandle) {
    app.exit(0);
}

#[tauri::command]
pub(crate) async fn focus_agent_window(source: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || crate::focus_agent::focus_agent_window(&source))
        .await
        .unwrap_or(false)
}

