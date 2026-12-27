use crate::window_ops;
use serde::Serialize;
use std::sync::{Mutex, OnceLock};
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder};

#[derive(Debug, Clone, Serialize)]
pub(crate) struct TooltipPayload {
    text: String,
    theme: String,
}

static LATEST_TOOLTIP: OnceLock<Mutex<Option<TooltipPayload>>> = OnceLock::new();

fn tooltip_cache() -> &'static Mutex<Option<TooltipPayload>> {
    LATEST_TOOLTIP.get_or_init(|| Mutex::new(None))
}

/// 粗估文本逻辑尺寸（中文 12.5px、ASCII 7.2px，留足裕量），避免多行子代理列表与 WB 时间提醒被裁字。
fn estimate_tooltip_size(text: &str) -> (f64, f64) {
    let max_w: f64 = 360.0;
    let pad_x: f64 = 24.0;
    let pad_y: f64 = 18.0;
    let line_h: f64 = 18.0;

    let mut longest_line: f64 = 0.0;
    let mut total_lines: usize = 0;

    for raw_line in text.lines() {
        let mut line_w: f64 = 0.0;
        for ch in raw_line.chars() {
            line_w += if ch.is_ascii() { 7.2 } else { 12.5 };
        }
        let inner_max = (max_w - pad_x).max(80.0);
        let wrapped = ((line_w / inner_max).ceil() as usize).max(1);
        total_lines += wrapped;
        longest_line = longest_line.max(line_w.min(inner_max));
    }

    if total_lines == 0 {
        total_lines = 1;
    }

    let w = (longest_line + pad_x).clamp(68.0, max_w);
    let h = (total_lines as f64 * line_h + pad_y).clamp(32.0, 300.0);
    (w.ceil(), h.ceil())
}

#[allow(clippy::too_many_arguments)]
fn compute_native_tooltip_pos(
    main_x: i32,
    main_y: i32,
    main_w: i32,
    main_h: i32,
    mon_x: i32,
    mon_y: i32,
    mon_w: i32,
    mon_h: i32,
    elem_left_px: i32,
    elem_top_px: i32,
    elem_w_px: i32,
    elem_h_px: i32,
    tip_w_px: i32,
    tip_h_px: i32,
    gap_px: i32,
    pad_px: i32,
) -> (i32, i32) {
    let min_x = mon_x + pad_px;
    let max_x = (mon_x + mon_w - tip_w_px - pad_px).max(min_x);
    let min_y = mon_y + pad_px;
    let max_y = (mon_y + mon_h - tip_h_px - pad_px).max(min_y);

    let is_vertical_dock = (main_w as f64) < (main_h as f64) * 0.75;
    if is_vertical_dock {
        let on_right_half = (main_x + main_w / 2) > (mon_x + mon_w / 2);
        let x = if on_right_half {
            main_x - tip_w_px - gap_px
        } else {
            main_x + main_w + gap_px
        };
        let target_y = main_y + elem_top_px + (elem_h_px - tip_h_px) / 2;
        return (x.clamp(min_x, max_x), target_y.clamp(min_y, max_y));
    }

    // 横条 / 卡片态：优先停在主浮窗正上方外侧 10px（物理避开鼠标本体）
    let elem_center_x = main_x + elem_left_px + elem_w_px / 2;
    let x = (elem_center_x - tip_w_px / 2).clamp(min_x, max_x);
    let above_y = main_y - tip_h_px - gap_px;
    let y = if above_y >= min_y {
        above_y
    } else {
        (main_y + main_h + gap_px + 2).clamp(min_y, max_y)
    };
    (x, y)
}

pub(crate) fn hide_native_tooltip_sync(app: &AppHandle) {
    if let Ok(mut g) = tooltip_cache().lock() {
        *g = None;
    }
    if let Some(win) = app.get_webview_window("tooltip") {
        let _ = win.hide();
        window_ops::show_window_noactivate(&win, false);
    }
}

#[tauri::command]
pub(crate) fn get_native_tooltip_payload() -> Option<TooltipPayload> {
    tooltip_cache().lock().ok().and_then(|g| g.clone())
}

#[tauri::command]
pub(crate) async fn show_native_tooltip(
    app: AppHandle,
    text: String,
    theme: String,
    elem_left: f64,
    elem_top: f64,
    elem_width: f64,
    elem_height: f64,
    #[allow(unused_variables)] mouse_x: f64,
    #[allow(unused_variables)] mouse_y: f64,
) -> Result<(), String> {
    let clean_text = text.trim().to_string();
    if clean_text.is_empty() {
        hide_native_tooltip_sync(&app);
        return Ok(());
    }
    let Some(main_win) = app.get_webview_window("main") else {
        return Ok(());
    };
    if !main_win.is_visible().unwrap_or(false) {
        return Ok(());
    }

    let payload = TooltipPayload {
        text: clean_text.clone(),
        theme: if theme == "light" {
            "light".to_string()
        } else {
            "dark".to_string()
        },
    };
    // 先写入缓存，避免首次懒创建 tooltip WebView 时丢事件竞态
    if let Ok(mut g) = tooltip_cache().lock() {
        *g = Some(payload.clone());
    }

    let win = if let Some(existing) = app.get_webview_window("tooltip") {
        existing
    } else {
        let built = WebviewWindowBuilder::new(&app, "tooltip", WebviewUrl::App("tooltip.html".into()))
            .title("LiquidQuota Tooltip")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .resizable(false)
            .shadow(false)
            .visible(false)
            .focused(false)
            .inner_size(240.0, 52.0)
            .build()
            .map_err(|e| format!("tooltip build failed: {e}"))?;
        let _ = built.set_ignore_cursor_events(true);
        built
    };

    let scale = main_win.scale_factor().unwrap_or(1.0).max(0.5);
    let main_pos = main_win.outer_position().map_err(|e| e.to_string())?;
    let main_sz = main_win.outer_size().map_err(|e| e.to_string())?;
    let (mon_x, mon_y, mon_w, mon_h) = main_win
        .current_monitor()
        .ok()
        .flatten()
        .map(|m| {
            let p = m.position();
            let s = m.size();
            (p.x, p.y, s.width as i32, s.height as i32)
        })
        .unwrap_or((0, 0, 1920, 1080));

    let (tip_w_log, tip_h_log) = estimate_tooltip_size(&clean_text);
    let tip_w_px = (tip_w_log * scale).round() as i32;
    let tip_h_px = (tip_h_log * scale).round() as i32;
    let gap_px = (10.0 * scale).round() as i32;
    let pad_px = (8.0 * scale).round() as i32;

    let (x, y) = compute_native_tooltip_pos(
        main_pos.x,
        main_pos.y,
        main_sz.width as i32,
        main_sz.height as i32,
        mon_x,
        mon_y,
        mon_w,
        mon_h,
        (elem_left * scale).round() as i32,
        (elem_top * scale).round() as i32,
        (elem_width * scale).round() as i32,
        (elem_height * scale).round() as i32,
        tip_w_px,
        tip_h_px,
        gap_px,
        pad_px,
    );

    let _ = win.emit_to("tooltip", "tooltip-payload", &payload);
    let _ = win.set_ignore_cursor_events(true);
    let _ = win.set_size(PhysicalSize::new(tip_w_px as u32, tip_h_px as u32));
    let _ = win.set_position(PhysicalPosition::new(x, y));

    let h = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(tw) = h.get_webview_window("tooltip") {
            window_ops::show_window_noactivate(&tw, true);
        }
    });
    Ok(())
}

#[tauri::command]
pub(crate) fn hide_native_tooltip(app: AppHandle) {
    hide_native_tooltip_sync(&app);
}
