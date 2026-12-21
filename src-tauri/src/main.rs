#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analytics;
mod bubble;
mod cdp;
mod config;
#[cfg(target_os = "windows")]
mod dxgi_capture;
mod foreground;
mod models;
mod pricing;
mod providers;
mod scheduler;
mod turn_log;

use providers::antigravity as local_telemetry;
use providers::google_web as api_client;
use providers::workbuddy as workbuddy_billing;
use providers::workbuddy as workbuddy_telemetry;

use config::{AppConfig, ChannelStates, QuotaCache, QuotaSnapshot};
use scheduler::{
    compute_due_mask, record_failure, record_success, RefreshSchedulerState, TARGET_AGY, TARGET_GEM,
    TARGET_STUDIO,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tauri::{
    ipc::Response,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    window::{Effect, EffectsBuilder},
    AppHandle, Emitter, LogicalSize, Manager, Size, WebviewWindow, WindowEvent,
};
use tokio::sync::Mutex as AsyncMutex;

const FULL_W: f64 = 316.0;
const FULL_H: f64 = 432.0;
const DOCK_W: f64 = 54.0;
const NOTCH_H: f64 = 38.0;

fn enabled_source_count(cfg: &AppConfig) -> usize {
    [
        cfg.show_gemini,
        cfg.show_ag_gemini,
        cfg.show_ag_cg,
        cfg.show_studio,
    ]
    .into_iter()
    .filter(|&enabled| enabled)
    .count()
}

fn compute_dock_height(count: usize, is_native: bool) -> f64 {
    let base = if is_native { 94.0 } else { 120.0 };
    base + (count.clamp(1, 4) as f64) * 66.0
}

fn compute_notch_width(count: usize) -> f64 {
    96.0 + (count.clamp(1, 4) as f64) * 82.0
}

#[derive(Default)]
struct ToastQueueState {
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

struct AppState {
    mode: Mutex<String>,
    full_height: Mutex<f64>,
    notch_width: Mutex<Option<f64>>,
    anim_gen: AtomicU64,
    move_seq: AtomicU64,
    drag_watch_labels: Mutex<HashSet<String>>,
    last_move_emit_ms: AtomicU64,
    last_backdrop_hash: Mutex<HashMap<String, u64>>,
    suppress_until_ms: AtomicU64,
    data_dir: PathBuf,
    config: Mutex<AppConfig>,
    cache: Mutex<QuotaCache>,
    history: Mutex<HashMap<String, Vec<[f64; 2]>>>,
    refreshing: AtomicBool,
    taking_screenshot: AtomicBool,
    login_watching: AtomicBool,
    debug_mock_active: AtomicBool,
    debug_mock_snapshot: Mutex<Option<QuotaSnapshot>>,
    debug_work_override: Mutex<Option<local_telemetry::LiveWorkSummary>>,
    debug_glass_tuning: Mutex<Option<serde_json::Value>>,
    refresh_sched: Mutex<RefreshSchedulerState>,
    http_client: Arc<AsyncMutex<reqwest::Client>>,
    cdp_lock: Arc<AsyncMutex<()>>,
    last_status: Mutex<(String, String, String)>,
    last_channels: Mutex<ChannelStates>,
    bubble_engine: Mutex<bubble::BubbleEngine>,
    toast_state: Mutex<ToastQueueState>,
    tray_topmost: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    hidden_in_tray: AtomicBool,
    temp_unpinned: AtomicBool,
    active_detail_source: Mutex<Option<String>>,
    active_mica_rgb: Mutex<Option<(u8, u8, u8, bool)>>,
    telemetry: Mutex<local_telemetry::LocalTelemetry>,
    workbuddy: Mutex<workbuddy_telemetry::WorkbuddyTelemetry>,
    wb_billing: Mutex<workbuddy_billing::WbBilling>,
    wb_login_watching: AtomicBool,
    last_pricing_try_secs: AtomicU64,
}

#[derive(Debug, Clone, Serialize)]
struct DetailCard {
    title: String,
    pct: String,
    color: String,
    qty: String,
    reset: String,
}

#[derive(Debug, Clone, Serialize)]
struct DetailUsageRow {
    name: String,
    pct: f64,
    color: String,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
struct DetailModelItem {
    name: String,
    depth: String,
}

#[derive(Debug, Clone, Serialize)]
struct DetailModelGroup {
    group: String,
    locked: bool,
    items: Vec<DetailModelItem>,
}

#[derive(Debug, Clone, Serialize)]
struct SourceDetail {
    source_id: String,
    head: String,
    dot_color: String,
    sub: String,
    cards: Vec<DetailCard>,
    usage_details: Vec<DetailUsageRow>,
    model_groups: Vec<DetailModelGroup>,
}

struct RefreshGuard<'a>(&'a AtomicBool);
impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct TakingShotGuard(Arc<AppState>);
impl Drop for TakingShotGuard {
    fn drop(&mut self) {
        self.0.taking_screenshot.store(false, Ordering::SeqCst);
    }
}

fn is_native_material(mat: &str) -> bool {
    matches!(mat, "acrylic" | "mica" | "blur")
}

fn shaped_for_mode(mat: &str, mode: &str) -> bool {
    mode != "full" && !is_native_material(mat)
}

fn edge_gap_for_material(mat: &str) -> f64 {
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
fn get_user_idle_secs() -> u64 {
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
fn get_user_idle_secs() -> u64 {
    0
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut core::ffi::c_void,
    cb_data: usize,
}

#[cfg(target_os = "windows")]
unsafe fn set_swca_accent(
    hwnd: *mut core::ffi::c_void,
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
) {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

    let mod_name: Vec<u16> = "user32.dll\0".encode_utf16().collect();
    let mut hmod = GetModuleHandleW(mod_name.as_ptr());
    if hmod.is_null() {
        hmod = LoadLibraryW(mod_name.as_ptr());
    }
    if hmod.is_null() {
        return;
    }
    let Some(proc_addr) = GetProcAddress(hmod, b"SetWindowCompositionAttribute\0".as_ptr()) else {
        return;
    };
    type SwcaFn = unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *mut WindowCompositionAttribData,
    ) -> i32;
    let swca: SwcaFn = core::mem::transmute(proc_addr);
    let mut policy = AccentPolicy {
        accent_state,
        accent_flags,
        gradient_color,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: 19, // WCA_ACCENT_POLICY
        pv_data: &mut policy as *mut _ as *mut core::ffi::c_void,
        cb_data: core::mem::size_of::<AccentPolicy>(),
    };
    let _ = swca(hwnd, &mut data);
}

#[cfg(target_os = "windows")]
fn is_windows_light_theme() -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    };

    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let val_name: Vec<u16> = "AppsUseLightTheme\0".encode_utf16().collect();
    unsafe {
        let mut hkey: HKEY = core::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return false;
        }
        let mut val_type: u32 = 0;
        let mut data: u32 = 0;
        let mut size: u32 = core::mem::size_of::<u32>() as u32;
        let rc = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            core::ptr::null_mut(),
            &mut val_type,
            &mut data as *mut u32 as *mut u8,
            &mut size,
        );
        let _ = RegCloseKey(hkey);
        rc == ERROR_SUCCESS && val_type == REG_DWORD && data == 1
    }
}

#[cfg(target_os = "windows")]
fn resolve_is_light_theme(scheme: &str) -> bool {
    match scheme {
        "dark" => false,
        "light" => true,
        _ => is_windows_light_theme(),
    }
}

#[cfg(target_os = "windows")]
fn apply_window_material(
    window: &WebviewWindow,
    material: &str,
    is_shaped_mode: bool,
    color_scheme: &str,
) {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWA_BORDER_COLOR,
        DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    };
    use windows_sys::Win32::Graphics::Gdi::{InvalidateRect, UpdateWindow};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };

    if let Ok(hwnd) = window.hwnd() {
        let raw = hwnd.0 as *mut core::ffi::c_void;
        let is_native = !is_shaped_mode && is_native_material(material);
        unsafe {
            let border_none: u32 = 0xFFFFFFFE;
            let _ = DwmSetWindowAttribute(
                raw,
                DWMWA_BORDER_COLOR as u32,
                &border_none as *const _ as *const core::ffi::c_void,
                core::mem::size_of::<u32>() as u32,
            );

            if !is_native {
                set_swca_accent(raw, 0, 0, 0); // ACCENT_DISABLED
                let _ = window.set_effects(None);
                let _ = SetWindowDisplayAffinity(raw, WDA_EXCLUDEFROMCAPTURE);

                let corner: i32 = DWMWCP_DONOTROUND;
                let _ = DwmSetWindowAttribute(
                    raw,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &corner as *const _ as *const core::ffi::c_void,
                    core::mem::size_of::<i32>() as u32,
                );
            } else {
                let _ = SetWindowDisplayAffinity(raw, WDA_NONE);

                let is_light = resolve_is_light_theme(color_scheme);
                let dark_val: i32 = if is_light { 0 } else { 1 };
                let _ = DwmSetWindowAttribute(
                    raw,
                    DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                    &dark_val as *const _ as *const core::ffi::c_void,
                    core::mem::size_of::<i32>() as u32,
                );

                let corner: i32 = DWMWCP_ROUND;
                let _ = DwmSetWindowAttribute(
                    raw,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &corner as *const _ as *const core::ffi::c_void,
                    core::mem::size_of::<i32>() as u32,
                );

                match material {
                    "acrylic" => {
                        if window.label() == "toast" {
                            let backdrop_auto: i32 = 0; // DWMSBT_AUTO
                            let _ = DwmSetWindowAttribute(
                                raw,
                                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                                &backdrop_auto as *const _ as *const core::ffi::c_void,
                                core::mem::size_of::<i32>() as u32,
                            );
                            let tint: u32 = if is_light { 0x38F8F8FA } else { 0x381E1A18 };
                            set_swca_accent(raw, 4, 2, tint);
                        } else {
                            set_swca_accent(raw, 0, 0, 0);
                            let _ = window.set_effects(
                                EffectsBuilder::new().effect(Effect::Acrylic).build(),
                            );
                        }
                    }
                    "mica" => {
                        if window.label() == "toast" {
                            let _ = window.set_effects(None);
                            set_swca_accent(raw, 0, 0, 0); // 云母气泡使用采样纯色不透明底
                        } else {
                            set_swca_accent(raw, 0, 0, 0);
                            let _ = window.set_effects(EffectsBuilder::new().effect(Effect::Mica).build());
                        }
                    }
                    "blur" => {
                        let backdrop_auto: i32 = 0; // DWMSBT_AUTO
                        let _ = DwmSetWindowAttribute(
                            raw,
                            DWMWA_SYSTEMBACKDROP_TYPE as u32,
                            &backdrop_auto as *const _ as *const core::ffi::c_void,
                            core::mem::size_of::<i32>() as u32,
                        );
                        let tint: u32 = if is_light { 0x08FAF8F4 } else { 0x08141820 };
                        set_swca_accent(raw, 4, 2, tint);
                    }
                    _ => {}
                }
            }

            let _ = InvalidateRect(raw as _, core::ptr::null(), 0);
            let _ = UpdateWindow(raw as _);
        }
    }
}

#[cfg(target_os = "windows")]
fn sample_active_mica_rgb(window: &WebviewWindow, state: &Arc<AppState>, is_light: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    if state.taking_screenshot.load(Ordering::SeqCst) || !window.is_visible().unwrap_or(false) {
        return;
    }
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    let fg = unsafe { GetForegroundWindow() } as isize;
    if fg != hwnd.0 as isize {
        return;
    }
    let (Ok(pos), Ok(sz), Ok(Some(mon))) = (
        window.outer_position(),
        window.outer_size(),
        window.current_monitor(),
    ) else {
        return;
    };
    let scale = mon.scale_factor();
    let sw = (10.0 * scale).round().max(8.0) as i32;
    let sh = (6.0 * scale).round().max(6.0) as i32;
    let sx = pos.x + ((sz.width as f64) * 0.58).round() as i32;
    let sy = pos.y + (5.0 * scale).round() as i32;
    if sx + sw > pos.x + sz.width as i32 || sy + sh > pos.y + sz.height as i32 {
        return;
    }
    if let Some((dw, dh, rgba)) = grab_region_rgba(sx, sy, sw, sh, 10, 6, false) {
        let n = (dw as usize) * (dh as usize);
        if n == 0 || rgba.len() < n * 4 {
            return;
        }
        let mut sr: u64 = 0;
        let mut sg: u64 = 0;
        let mut sb: u64 = 0;
        for i in 0..n {
            let idx = i * 4;
            sr += rgba[idx] as u64;
            sg += rgba[idx + 1] as u64;
            sb += rgba[idx + 2] as u64;
        }
        let r = (sr / n as u64) as u8;
        let g = (sg / n as u64) as u8;
        let b = (sb / n as u64) as u8;
        if let Ok(mut guard) = state.active_mica_rgb.lock() {
            *guard = Some((r, g, b, is_light));
        }
    }
}

fn resolve_mica_bg_css(state: &Arc<AppState>, is_light: bool) -> String {
    let (r, g, b) = state
        .active_mica_rgb
        .lock()
        .ok()
        .and_then(|g| *g)
        .filter(|(_, _, _, light)| *light == is_light)
        .map(|(r, g, b, _)| (r, g, b))
        .unwrap_or(if is_light { (243, 243, 243) } else { (32, 32, 32) });
    format!("rgb({r}, {g}, {b})")
}

/// GDI 区域抓取：1:1 走 BitBlt，高质量缩屏走 HALFTONE，极速全屏快照走 COLORONCOLOR
#[cfg(target_os = "windows")]
fn grab_region_rgba(
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    dw: i32,
    dh: i32,
    halftone: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, COLORONCOLOR, DIB_RGB_COLORS, HALFTONE, SRCCOPY,
    };

    if sw <= 4 || sh <= 4 {
        return None;
    }
    let dw = dw.max(8);
    let dh = dh.max(8);

    unsafe {
        let screen_dc = GetDC(core::ptr::null_mut());
        if screen_dc.is_null() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(core::ptr::null_mut(), screen_dc);
            return None;
        }
        let bmp = CreateCompatibleBitmap(screen_dc, dw, dh);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(core::ptr::null_mut(), screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, bmp);
        if dw == sw && dh == sh {
            let _ = BitBlt(mem_dc, 0, 0, dw, dh, screen_dc, sx, sy, SRCCOPY);
        } else if halftone {
            SetStretchBltMode(mem_dc, HALFTONE);
            let _ = SetBrushOrgEx(mem_dc, 0, 0, core::ptr::null_mut());
            let _ = StretchBlt(mem_dc, 0, 0, dw, dh, screen_dc, sx, sy, sw, sh, SRCCOPY);
        } else {
            SetStretchBltMode(mem_dc, COLORONCOLOR);
            let _ = StretchBlt(mem_dc, 0, 0, dw, dh, screen_dc, sx, sy, sw, sh, SRCCOPY);
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dw,
                biHeight: -dh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [core::mem::zeroed()],
        };

        let px_bytes = (dw as usize) * (dh as usize) * 4;
        let mut rgba = vec![0u8; px_bytes];

        let got = GetDIBits(
            mem_dc,
            bmp,
            0,
            dh as u32,
            rgba.as_mut_ptr() as *mut core::ffi::c_void,
            &mut bmi,
            DIB_RGB_COLORS,
        );

        SelectObject(mem_dc, old);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(core::ptr::null_mut(), screen_dc);

        if got == 0 {
            return None;
        }

        // BGRA -> RGBA
        for chunk in rgba.chunks_exact_mut(4) {
            chunk.swap(0, 2);
            chunk[3] = 255;
        }
        Some((dw as u32, dh as u32, rgba))
    }
}

#[cfg(target_os = "windows")]
fn fnv1a_backdrop_hash(
    cx0: i32,
    cy0: i32,
    cw: i32,
    ch: i32,
    dw: u32,
    dh: u32,
    rgba: &[u8],
) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let prime: u64 = 0x100000001b3;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(prime);
        }
    };
    mix(&cx0.to_le_bytes());
    mix(&cy0.to_le_bytes());
    mix(&cw.to_le_bytes());
    mix(&ch.to_le_bytes());
    mix(&dw.to_le_bytes());
    mix(&dh.to_le_bytes());

    let w = dw as usize;
    let ht = dh as usize;
    if w > 0 && ht > 0 {
        for gy in 0..8usize {
            let py = ((gy * ht) / 8).min(ht - 1);
            for gx in 0..8usize {
                let px = ((gx * w) / 8).min(w - 1);
                let idx = (py * w + px) * 4;
                if idx + 2 < rgba.len() {
                    mix(&rgba[idx..idx + 3]);
                }
            }
        }
    }
    h
}

/// 静止时轻量局部采样（含 18px 外扩安全区 + 64 点 FNV-1a 去重）：前 28 字节为
/// [dw: u32, dh: u32, luma: u32, off_x: i32, off_y: i32, cap_w: u32, cap_h: u32]
#[tauri::command]
async fn capture_backdrop(window: WebviewWindow, force: Option<bool>) -> Response {
    #[cfg(target_os = "windows")]
    {
        let state_arc = Arc::clone(&*window.state::<Arc<AppState>>());
        if state_arc.taking_screenshot.load(Ordering::SeqCst) {
            return Response::new(Vec::new());
        }
        if let (Ok(pos), Ok(sz)) = (window.outer_position(), window.outer_size()) {
            let (cx0, cy0, cw, ch, scale) = if let Ok(Some(mon)) = window.current_monitor() {
                let scale = mon.scale_factor();
                let pad = (18.0 * scale).round() as i32;
                let mx = mon.position().x;
                let my = mon.position().y;
                let mw = mon.size().width as i32;
                let mh = mon.size().height as i32;
                let x0 = (pos.x - pad).max(mx).min(mx + mw - 16);
                let y0 = (pos.y - pad).max(my).min(my + mh - 16);
                let x1 = (pos.x + sz.width as i32 + pad).min(mx + mw).max(x0 + 16);
                let y1 = (pos.y + sz.height as i32 + pad).min(my + mh).max(y0 + 16);
                (x0, y0, x1 - x0, y1 - y0, scale)
            } else {
                (pos.x, pos.y, sz.width as i32, sz.height as i32, 1.0)
            };

            let win_x = pos.x;
            let win_y = pos.y;
            let target_dw = (cw as f64 / scale).round().max(8.0) as i32;
            let target_dh = (ch as f64 / scale).round().max(8.0) as i32;
            let win_label = window.label().to_string();
            let is_force = force.unwrap_or(false);

            if let Ok(bytes) = tauri::async_runtime::spawn_blocking(move || {
                if let Some((dw, dh, rgba)) =
                    dxgi_capture::capture_region_rgba(cx0, cy0, cw, ch, target_dw, target_dh, true, true)
                        .or_else(|| grab_region_rgba(cx0, cy0, cw, ch, target_dw, target_dh, true))
                {
                    let hash = fnv1a_backdrop_hash(cx0, cy0, cw, ch, dw, dh, &rgba);
                    let same_prev = state_arc
                        .last_backdrop_hash
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&win_label).copied())
                        .map(|h| h == hash)
                        .unwrap_or(false);
                    if !is_force && same_prev {
                        return Vec::new();
                    }
                    if let Ok(mut map) = state_arc.last_backdrop_hash.lock() {
                        map.insert(win_label, hash);
                    }

                    let off_x = cx0 - win_x;
                    let off_y = cy0 - win_y;
                    let cap_w = cw as u32;
                    let cap_h = ch as u32;
                    let mut out = Vec::with_capacity(28 + rgba.len());
                    out.extend_from_slice(&dw.to_le_bytes());
                    out.extend_from_slice(&dh.to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    out.extend_from_slice(&off_x.to_le_bytes());
                    out.extend_from_slice(&off_y.to_le_bytes());
                    out.extend_from_slice(&cap_w.to_le_bytes());
                    out.extend_from_slice(&cap_h.to_le_bytes());
                    out.extend_from_slice(&rgba);
                    out
                } else {
                    Vec::new()
                }
            })
            .await
            {
                return Response::new(bytes);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = (window, force);
    Response::new(Vec::new())
}

/// 拖动启动瞬间抓 1 次整屏快照（1/2 降采样）：前 36 字节为
/// [mon_x: i32, mon_y: i32, dw: u32, dh: u32, div: u32, win_x: i32, win_y: i32, mw: u32, mh: u32]
#[tauri::command]
async fn capture_monitor_snapshot(window: WebviewWindow) -> Response {
    #[cfg(target_os = "windows")]
    {
        let state_arc = window.state::<Arc<AppState>>();
        if state_arc.taking_screenshot.load(Ordering::SeqCst) {
            return Response::new(Vec::new());
        }
        if let (Ok(Some(mon)), Ok(wpos)) = (window.current_monitor(), window.outer_position()) {
            let mx = mon.position().x;
            let my = mon.position().y;
            let mw = mon.size().width as i32;
            let mh = mon.size().height as i32;
            let wx = wpos.x;
            let wy = wpos.y;
            let div = 2i32;
            let target_dw = (mw / div).max(8);
            let target_dh = (mh / div).max(8);

            if let Ok(bytes) = tauri::async_runtime::spawn_blocking(move || {
                // 拖动瞬间走 GDI 抓取（不含鼠标光标）；静态刷新仍走 DXGI
                if let Some((dw, dh, rgba)) =
                    grab_region_rgba(mx, my, mw, mh, target_dw, target_dh, false)
                {
                    let mut out = Vec::with_capacity(36 + rgba.len());
                    out.extend_from_slice(&mx.to_le_bytes());
                    out.extend_from_slice(&my.to_le_bytes());
                    out.extend_from_slice(&dw.to_le_bytes());
                    out.extend_from_slice(&dh.to_le_bytes());
                    out.extend_from_slice(&(div as u32).to_le_bytes());
                    out.extend_from_slice(&wx.to_le_bytes());
                    out.extend_from_slice(&wy.to_le_bytes());
                    out.extend_from_slice(&(mw as u32).to_le_bytes());
                    out.extend_from_slice(&(mh as u32).to_le_bytes());
                    out.extend_from_slice(&rgba);
                    out
                } else {
                    Vec::new()
                }
            })
            .await
            {
                return Response::new(bytes);
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = window;
    Response::new(Vec::new())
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
                    {
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
                        };
                        if let Ok(hwnd) = w.hwnd() {
                            unsafe {
                                let _ = SetWindowPos(
                                    hwnd.0 as *mut core::ffi::c_void,
                                    core::ptr::null_mut(),
                                    px,
                                    py,
                                    pw,
                                    ph,
                                    SWP_NOZORDER | SWP_NOACTIVATE,
                                );
                            }
                        }
                    }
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
                        apply_window_material(&w, &mat, false, &scheme);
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
        apply_window_material(window, &mat, shaped_for_mode(&mat, new_mode), &scheme);
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &scheme;

    let full_h = state.full_height.lock().map(|h| *h).unwrap_or(FULL_H);
    let notch_w = state
        .notch_width
        .lock()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_else(|| compute_notch_width(enabled_count));
    let (tw, th) = match new_mode {
        "dock-right" | "dock-left" => (DOCK_W, compute_dock_height(enabled_count, mat != "liquid_glass")),
        "notch" => (notch_w, NOTCH_H),
        _ => (FULL_W, full_h),
    };

    let Ok(Some(mon)) = window.current_monitor() else {
        let _ = window.set_size(Size::Logical(LogicalSize::new(tw, th)));
        let _ = window.emit_to(window.label(), "view-mode", new_mode);
        #[cfg(target_os = "windows")]
        if new_mode == "full" {
            apply_window_material(window, &mat, false, &scheme);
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

#[cfg(target_os = "windows")]
fn is_window_capture_excluded(lbl: &str, mat: &str, is_shaped_main: bool) -> bool {
    match lbl {
        "main" => is_shaped_main || mat == "liquid_glass",
        "toast" | "detail" | "settings" | "insights" => mat == "liquid_glass",
        _ => false,
    }
}

#[cfg(target_os = "windows")]
fn set_windows_display_affinity_on_main(
    app: &AppHandle,
    hwnds: &[isize],
    affinity: u32,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowDisplayAffinity;

    if hwnds.is_empty() {
        return Ok(());
    }
    let hwnds_owned = hwnds.to_vec();
    let (tx, rx) = std::sync::mpsc::channel();
    app.run_on_main_thread(move || {
        let mut first_err: Option<String> = None;
        for hwnd_val in hwnds_owned {
            let hwnd = hwnd_val as *mut core::ffi::c_void;
            let ok = unsafe { SetWindowDisplayAffinity(hwnd, affinity) };
            if ok == 0 && first_err.is_none() {
                let err = unsafe { GetLastError() };
                first_err = Some(format!(
                    "SetWindowDisplayAffinity({affinity}) failed (win32={err})"
                ));
            }
        }
        let _ = tx.send(match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        });
    })
    .map_err(|e| format!("run_on_main_thread failed: {e}"))?;

    rx.recv()
        .map_err(|e| format!("display affinity channel closed: {e}"))?
}

#[tauri::command]
async fn take_screenshot(app: tauri::AppHandle, window: WebviewWindow) -> Result<String, String> {
    #[cfg(target_os = "windows")]
    {
        return tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
            use windows_sys::Win32::Foundation::{GetLastError, GlobalFree};
            use windows_sys::Win32::Graphics::Gdi::{
                BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
                GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
                DIB_RGB_COLORS, SRCCOPY,
            };
            use windows_sys::Win32::System::DataExchange::{
                CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
            };
            use windows_sys::Win32::System::Memory::{
                GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
            };
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
            };

            let clip_hwnd_val = window
                .hwnd()
                .map_err(|e| format!("hwnd failed: {e}"))?
                .0 as isize;

            let st = app.state::<Arc<AppState>>();
            let st_arc = Arc::clone(&*st);
            st_arc.taking_screenshot.store(true, Ordering::SeqCst);
            let _shot_guard = TakingShotGuard(Arc::clone(&st_arc));

            let mat = st
                .config
                .lock()
                .map(|c| c.window_material.clone())
                .unwrap_or_else(|_| "liquid_glass".to_string());
            let is_shaped_main = st
                .mode
                .lock()
                .map(|m| shaped_for_mode(&mat, m.as_str()))
                .unwrap_or(false);

            let mut target_windows: Vec<WebviewWindow> = vec![window.clone()];
            if window.label() == "main" {
                for extra_lbl in ["toast", "detail"] {
                    if let Some(ew) = app.get_webview_window(extra_lbl) {
                        if ew.is_visible().unwrap_or(false) {
                            target_windows.push(ew);
                        }
                    }
                }
            }

            let mut excluded_hwnds: Vec<isize> = Vec::new();
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;

            for tw in &target_windows {
                let (Ok(hwnd), Ok(pos), Ok(sz)) =
                    (tw.hwnd(), tw.outer_position(), tw.outer_size())
                else {
                    continue;
                };
                if sz.width == 0 || sz.height == 0 {
                    continue;
                }
                min_x = min_x.min(pos.x);
                min_y = min_y.min(pos.y);
                max_x = max_x.max(pos.x + sz.width as i32);
                max_y = max_y.max(pos.y + sz.height as i32);

                if is_window_capture_excluded(tw.label(), &mat, is_shaped_main) {
                    excluded_hwnds.push(hwnd.0 as isize);
                }
            }

            if min_x > max_x || min_y > max_y {
                let pos = window
                    .outer_position()
                    .map_err(|e| format!("outer_position failed: {e}"))?;
                let sz = window
                    .outer_size()
                    .map_err(|e| format!("outer_size failed: {e}"))?;
                min_x = pos.x;
                min_y = pos.y;
                max_x = pos.x + sz.width as i32;
                max_y = pos.y + sz.height as i32;
            }

            // 1. 若目标窗口处于 WDA_EXCLUDEFROMCAPTURE，必须在 GUI 主线程批量临时解除并等待 120ms
            if !excluded_hwnds.is_empty() {
                set_windows_display_affinity_on_main(&app, &excluded_hwnds, WDA_NONE)?;
                std::thread::sleep(Duration::from_millis(120));
            }

            // 2. 1:1 高清截取联合外接矩形 + 周围 32px 真实桌面背景（裁剪到虚拟屏幕避免黑边）
            let pad = 32i32;
            let mut sx = min_x - pad;
            let mut sy = min_y - pad;
            let mut ex = max_x + pad;
            let mut ey = max_y + pad;

            unsafe {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                if vw > 0 && vh > 0 {
                    sx = sx.max(vx);
                    sy = sy.max(vy);
                    ex = ex.min(vx + vw);
                    ey = ey.min(vy + vh);
                }
            }

            let sw = (ex - sx).max(16);
            let sh = (ey - sy).max(16);
            let hwnd = clip_hwnd_val as *mut core::ffi::c_void;

            let capture_result: Result<String, String> = unsafe {
                let screen_dc = GetDC(core::ptr::null_mut());
                if screen_dc.is_null() {
                    Err(format!("GetDC failed (win32={})", GetLastError()))
                } else {
                    let mem_dc = CreateCompatibleDC(screen_dc);
                    let bmp = if !mem_dc.is_null() {
                        CreateCompatibleBitmap(screen_dc, sw, sh)
                    } else {
                        core::ptr::null_mut()
                    };

                    let res = if mem_dc.is_null() || bmp.is_null() {
                        Err(format!(
                            "CreateCompatibleDC/Bitmap failed (win32={})",
                            GetLastError()
                        ))
                    } else {
                        let old = SelectObject(mem_dc, bmp);
                        let blt_ok = BitBlt(mem_dc, 0, 0, sw, sh, screen_dc, sx, sy, SRCCOPY);
                        if blt_ok == 0 {
                            let err = GetLastError();
                            SelectObject(mem_dc, old);
                            Err(format!("BitBlt failed (win32={err})"))
                        } else {
                            let hdr_size = core::mem::size_of::<BITMAPINFOHEADER>();
                            let img_bytes = (sw as usize) * (sh as usize) * 4;
                            let mut bmi = BITMAPINFO {
                                bmiHeader: BITMAPINFOHEADER {
                                    biSize: hdr_size as u32,
                                    biWidth: sw,
                                    biHeight: sh, // 标准 CF_DIB 自底向上
                                    biPlanes: 1,
                                    biBitCount: 32,
                                    biCompression: BI_RGB,
                                    biSizeImage: img_bytes as u32,
                                    biXPelsPerMeter: 0,
                                    biYPelsPerMeter: 0,
                                    biClrUsed: 0,
                                    biClrImportant: 0,
                                },
                                bmiColors: [core::mem::zeroed()],
                            };

                            let total = hdr_size + img_bytes;
                            let hmem = GlobalAlloc(GMEM_MOVEABLE, total);
                            let clip_res = if hmem.is_null() {
                                Err(format!("GlobalAlloc failed (win32={})", GetLastError()))
                            } else {
                                let ptr = GlobalLock(hmem) as *mut u8;
                                if ptr.is_null() {
                                    let err = GetLastError();
                                    let _ = GlobalFree(hmem);
                                    Err(format!("GlobalLock failed (win32={err})"))
                                } else {
                                    core::ptr::copy_nonoverlapping(
                                        &bmi.bmiHeader as *const _ as *const u8,
                                        ptr,
                                        hdr_size,
                                    );
                                    let got = GetDIBits(
                                        mem_dc,
                                        bmp,
                                        0,
                                        sh as u32,
                                        ptr.add(hdr_size) as *mut core::ffi::c_void,
                                        &mut bmi,
                                        DIB_RGB_COLORS,
                                    );
                                    GlobalUnlock(hmem);

                                    if got == 0 {
                                        let err = GetLastError();
                                        let _ = GlobalFree(hmem);
                                        Err(format!("GetDIBits failed (win32={err})"))
                                    } else {
                                        let mut opened = false;
                                        for attempt in 0..3 {
                                            if OpenClipboard(hwnd) != 0 {
                                                opened = true;
                                                break;
                                            }
                                            if attempt < 2 {
                                                std::thread::sleep(Duration::from_millis(20));
                                            }
                                        }
                                        if !opened {
                                            let err = GetLastError();
                                            let _ = GlobalFree(hmem);
                                            Err(format!("OpenClipboard failed (win32={err})"))
                                        } else if EmptyClipboard() == 0 {
                                            let err = GetLastError();
                                            CloseClipboard();
                                            let _ = GlobalFree(hmem);
                                            Err(format!("EmptyClipboard failed (win32={err})"))
                                        } else {
                                            const CF_DIB: u32 = 8;
                                            let set_res = SetClipboardData(CF_DIB, hmem);
                                            CloseClipboard();
                                            if set_res.is_null() {
                                                let err = GetLastError();
                                                let _ = GlobalFree(hmem);
                                                Err(format!(
                                                    "SetClipboardData failed (win32={err})"
                                                ))
                                            } else {
                                                Ok("已复制".into())
                                            }
                                        }
                                    }
                                }
                            };

                            SelectObject(mem_dc, old);
                            clip_res
                        }
                    };

                    if !bmp.is_null() {
                        DeleteObject(bmp);
                    }
                    if !mem_dc.is_null() {
                        DeleteDC(mem_dc);
                    }
                    ReleaseDC(core::ptr::null_mut(), screen_dc);
                    res
                }
            };

            // 3. 无论截图成败，仅在原本开启自隐身时批量恢复 WDA_EXCLUDEFROMCAPTURE
            let restore_res = if !excluded_hwnds.is_empty() {
                set_windows_display_affinity_on_main(&app, &excluded_hwnds, WDA_EXCLUDEFROMCAPTURE)
            } else {
                Ok(())
            };
            match (capture_result, restore_res) {
                (Ok(msg), Ok(())) => Ok(msg),
                (Ok(_), Err(e)) => Err(format!("截图已复制，但恢复隐身失败: {e}")),
                (Err(e), Ok(())) => Err(e),
                (Err(e), Err(re)) => Err(format!("{e}; 恢复隐身失败: {re}")),
            }
        })
        .await
        .map_err(|e| format!("screenshot task failed: {e}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, window);
        Err("unsupported".into())
    }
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
    let new_w = width.clamp(240.0, 820.0);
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
    let Ok(Some(mon)) = window.current_monitor() else {
        return;
    };
    let scale = mon.scale_factor();
    let cur_w = window
        .outer_size()
        .map(|s| s.width as f64 / scale)
        .unwrap_or(0.0);
    if (new_w - cur_w).abs() <= 1.5 {
        return;
    }
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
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

    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
        let px = (tx * scale).round() as i32;
        let py = (ty * scale).round() as i32;
        let pw = (new_w * scale).round().max(1.0) as i32;
        let ph = (NOTCH_H * scale).round().max(1.0) as i32;
        if let Ok(hwnd) = window.hwnd() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd.0 as *mut core::ffi::c_void,
                    core::ptr::null_mut(),
                    px,
                    py,
                    pw,
                    ph,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        use tauri::{LogicalPosition, Position};
        let _ = window.set_size(Size::Logical(LogicalSize::new(new_w, NOTCH_H)));
        let _ = window.set_position(Position::Logical(LogicalPosition::new(tx, ty)));
    }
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
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
        };
        if let Ok(hwnd) = window.hwnd() {
            unsafe {
                let _ = SetWindowPos(
                    hwnd.0 as *mut core::ffi::c_void,
                    core::ptr::null_mut(),
                    0,
                    0,
                    pw,
                    ph,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (pw, ph);
        let _ = window.set_size(Size::Logical(LogicalSize::new(FULL_W, clamped)));
    }
    let _ = window.emit_to(window.label(), "backdrop-dirty", ());
}

#[cfg(target_os = "windows")]
fn set_window_topmost(window: &WebviewWindow, topmost: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, HWND_NOTOPMOST, HWND_TOPMOST,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_EX_TOPMOST,
    };
    if let Ok(hwnd) = window.hwnd() {
        let raw = hwnd.0 as *mut core::ffi::c_void;
        unsafe {
            let ex = GetWindowLongPtrW(raw, GWL_EXSTYLE);
            let is_currently_topmost = (ex & (WS_EX_TOPMOST as isize)) != 0;
            if is_currently_topmost == topmost {
                return;
            }
            let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
            let _ = SetWindowPos(
                raw,
                z,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn set_window_topmost(window: &WebviewWindow, topmost: bool) {
    let _ = window.set_always_on_top(topmost);
}

#[cfg(target_os = "windows")]
fn set_toast_noactivate(window: &WebviewWindow) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, SetWindowLongW, GWL_EXSTYLE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    if let Ok(hwnd) = window.hwnd() {
        let raw = hwnd.0 as *mut core::ffi::c_void;
        unsafe {
            let ex = GetWindowLongW(raw, GWL_EXSTYLE);
            let _ = SetWindowLongW(
                raw,
                GWL_EXSTYLE,
                ex | (WS_EX_NOACTIVATE as i32) | (WS_EX_TOOLWINDOW as i32),
            );
        }
    }
}

#[cfg(target_os = "windows")]
fn show_window_noactivate(window: &WebviewWindow, show: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOWNOACTIVATE};
    if let Ok(hwnd) = window.hwnd() {
        unsafe {
            let _ = ShowWindow(
                hwnd.0 as *mut core::ffi::c_void,
                if show { SW_SHOWNOACTIVATE } else { SW_HIDE },
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn show_window_noactivate(window: &WebviewWindow, show: bool) {
    if show {
        let _ = window.show();
    } else {
        let _ = window.hide();
    }
}

#[cfg(target_os = "windows")]
fn is_foreground_fullscreen(app: &AppHandle) -> bool {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, IsIconic, IsWindowVisible,
    };

    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        for lbl in ["main", "settings", "toast", "detail", "insights"] {
            if let Some(w) = app.get_webview_window(lbl) {
                if let Ok(h) = w.hwnd() {
                    if h.0 as *mut core::ffi::c_void == fg {
                        return false;
                    }
                }
            }
        }
        if IsWindowVisible(fg) == 0 || IsIconic(fg) != 0 {
            return false;
        }
        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(fg, cls_buf.as_mut_ptr(), cls_buf.len() as i32);
        if cls_len > 0 {
            let cls = String::from_utf16_lossy(&cls_buf[..cls_len as usize]);
            if matches!(
                cls.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }

        let mut fg_rect: RECT = core::mem::zeroed();
        if GetWindowRect(fg, &mut fg_rect) == 0 {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = core::mem::zeroed();
        mi.cbSize = core::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return false;
        }
        fg_rect.left <= mi.rcMonitor.left
            && fg_rect.top <= mi.rcMonitor.top
            && fg_rect.right >= mi.rcMonitor.right
            && fg_rect.bottom >= mi.rcMonitor.bottom
    }
}

#[cfg(not(target_os = "windows"))]
fn is_foreground_fullscreen(_app: &AppHandle) -> bool {
    false
}

fn compute_adjacent_window_pos(app: &AppHandle, sw: f64, sh: f64) -> Option<(f64, f64)> {
    let main_win = app.get_webview_window("main")?;
    let (Ok(Some(mon)), Ok(mpos), Ok(msz)) = (
        main_win.current_monitor(),
        main_win.outer_position(),
        main_win.outer_size(),
    ) else {
        return None;
    };
    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;
    let main_x = mpos.x as f64 / scale;
    let main_y = mpos.y as f64 / scale;
    let main_w = msz.width as f64 / scale;
    let gap = 12.0;

    let right_x = main_x + main_w + gap;
    let left_x = main_x - sw - gap;
    let tx = if right_x + sw <= mx + mw - 8.0 {
        right_x
    } else if left_x >= mx + 8.0 {
        left_x
    } else {
        let space_right = (mx + mw) - (main_x + main_w);
        let space_left = main_x - mx;
        let preferred = if space_right >= space_left {
            right_x
        } else {
            left_x
        };
        preferred.clamp(mx + 8.0, (mx + mw - sw - 8.0).max(mx + 8.0))
    };
    let ty = main_y.clamp(my + 8.0, (my + mh - sh - 44.0).max(my + 8.0));
    Some((tx, ty))
}

fn reveal_popup_window(
    app: &AppHandle,
    label: &str,
    sw: f64,
    min_h: f64,
    max_h: f64,
    height: f64,
    focus: bool,
) -> Result<(), String> {
    let Some(win) = app.get_webview_window(label) else {
        return Ok(());
    };
    let target_h = height.clamp(min_h, max_h);

    let (tx_opt, ty_opt, scale) = if let (Ok(Some(mon)), Ok(pos)) =
        (win.current_monitor(), win.outer_position())
    {
        let scale = mon.scale_factor();
        let my = mon.position().y as f64 / scale;
        let mh = mon.size().height as f64 / scale;
        let cur_x = pos.x as f64 / scale;
        let cur_y = pos.y as f64 / scale;
        let max_y = (my + mh - target_h - 44.0).max(my + 8.0);
        let ty = cur_y.clamp(my + 8.0, max_y);
        (Some(cur_x), Some(ty), scale)
    } else {
        (None, None, 1.0)
    };

    let win_clone = win.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let _ = app.run_on_main_thread(move || {
        let is_vis = win_clone.is_visible().unwrap_or(false);
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
            };
            if let Ok(hwnd) = win_clone.hwnd() {
                let pw = (sw * scale).round().max(1.0) as i32;
                let ph = (target_h * scale).round().max(1.0) as i32;
                if let (Some(tx), Some(ty)) = (tx_opt, ty_opt) {
                    let px = (tx * scale).round() as i32;
                    let py = (ty * scale).round() as i32;
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd.0 as *mut core::ffi::c_void,
                            core::ptr::null_mut(),
                            px,
                            py,
                            pw,
                            ph,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                } else {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd.0 as *mut core::ffi::c_void,
                            core::ptr::null_mut(),
                            0,
                            0,
                            pw,
                            ph,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (tx_opt, ty_opt, scale);
            let _ = win_clone.set_size(Size::Logical(LogicalSize::new(sw, target_h)));
        }
        if focus {
            let _ = win_clone.show();
            let _ = win_clone.set_focus();
        } else if !is_vis {
            show_window_noactivate(&win_clone, true);
        }
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv();
    Ok(())
}

fn read_popup_style(app: &AppHandle) -> (String, String, bool) {
    let st = app.state::<Arc<AppState>>();
    let (mat, scheme) = st
        .config
        .lock()
        .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
        .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
    let topmost = !st.temp_unpinned.load(Ordering::Relaxed);
    (mat, scheme, topmost)
}

fn refresh_popup_window_geometry_and_style(
    app: &AppHandle,
    win: &WebviewWindow,
    w: f64,
    h: f64,
    centered: bool,
) {
    use tauri::{LogicalPosition, Position};
    let pos_opt = if centered {
        compute_centered_window_pos(app, w, h)
    } else {
        compute_adjacent_window_pos(app, w, h)
    };
    if let Some((tx, ty)) = pos_opt {
        let _ = win.set_position(Position::Logical(LogicalPosition::new(tx, ty)));
    }
    let (mat, scheme, topmost) = read_popup_style(app);
    set_window_topmost(win, topmost);
    #[cfg(target_os = "windows")]
    apply_window_material(win, &mat, false, &scheme);
    #[cfg(not(target_os = "windows"))]
    let _ = (mat, scheme);
}

fn build_settings_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let sw = 468.0_f64;
    let sh = 468.0_f64;
    let pos_opt = compute_adjacent_window_pos(app, sw, sh);

    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        "settings",
        tauri::WebviewUrl::App("settings.html".into()),
    )
    .title("LiquidQuota · 偏好设置")
    .inner_size(sw, sh)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .focused(true)
    .visible(false);

    if let Some((tx, ty)) = pos_opt {
        builder = builder.position(tx, ty);
    } else {
        builder = builder.center();
    }

    let win = builder
        .build()
        .map_err(|e| format!("创建偏好设置窗口失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        let (mat, scheme, topmost) = read_popup_style(app);
        set_window_topmost(&win, topmost);
        apply_window_material(&win, &mat, false, &scheme);
    }

    Ok(win)
}

fn open_settings_window_inner(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("settings") {
        let is_vis = win.is_visible().unwrap_or(false);
        refresh_popup_window_geometry_and_style(app, &win, 468.0, 468.0, false);
        if !is_vis {
            let _ = app.emit_to("settings", "window-reopen", ());
        } else {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
        return Ok(());
    }

    build_settings_window(app)?;
    Ok(())
}

#[tauri::command]
async fn open_settings_window(app: AppHandle) -> Result<(), String> {
    open_settings_window_inner(&app)
}

#[tauri::command]
fn reveal_settings_window(app: AppHandle, height: f64) -> Result<(), String> {
    let _ = height;
    reveal_popup_window(&app, "settings", 468.0, 468.0, 468.0, 468.0, true)
}

fn compute_centered_window_pos(app: &AppHandle, sw: f64, sh: f64) -> Option<(f64, f64)> {
    let main_win = app.get_webview_window("main")?;
    let mon = main_win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| main_win.primary_monitor().ok().flatten())?;
    let scale = mon.scale_factor();
    let mx = mon.position().x as f64 / scale;
    let my = mon.position().y as f64 / scale;
    let mw = mon.size().width as f64 / scale;
    let mh = mon.size().height as f64 / scale;
    let tx = (mx + (mw - sw) * 0.5).clamp(mx + 8.0, (mx + mw - sw - 8.0).max(mx + 8.0));
    let ty = (my + (mh - sh) * 0.5).clamp(my + 8.0, (my + mh - sh - 44.0).max(my + 8.0));
    Some((tx, ty))
}

fn compute_insights_size(app: &AppHandle) -> (f64, f64) {
    let mut iw = 1100.0_f64;
    let mut ih = 740.0_f64;
    if let Some(mon) = app
        .get_webview_window("main")
        .and_then(|w| {
            w.current_monitor()
                .ok()
                .flatten()
                .or_else(|| w.primary_monitor().ok().flatten())
        })
        .or_else(|| app.primary_monitor().ok().flatten())
    {
        let scale = mon.scale_factor();
        let wa = mon.work_area();
        let max_w = ((wa.size.width as f64 / scale) * 0.90).max(900.0);
        let max_h = ((wa.size.height as f64 / scale) * 0.90).max(640.0);
        iw = iw.min(max_w);
        ih = ih.min(max_h);
    }
    (iw, ih)
}

fn build_insights_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let (iw, ih) = compute_insights_size(app);
    let pos_opt = compute_centered_window_pos(app, iw, ih);

    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        "insights",
        tauri::WebviewUrl::App("insights.html".into()),
    )
    .title("LiquidQuota · 用量洞察")
    .inner_size(iw, ih)
    .min_inner_size(900.0, 640.0)
    .resizable(true)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .visible(false);

    if let Some((tx, ty)) = pos_opt {
        builder = builder.position(tx, ty);
    } else {
        builder = builder.center();
    }

    let win = builder
        .build()
        .map_err(|e| format!("创建用量洞察窗口失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        let (mat, scheme, topmost) = read_popup_style(app);
        set_window_topmost(&win, topmost);
        apply_window_material(&win, &mat, false, &scheme);
    }

    Ok(win)
}

fn open_insights_window_inner(app: &AppHandle) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("insights") {
        let is_vis = win.is_visible().unwrap_or(false);
        let (iw, ih) = compute_insights_size(app);
        refresh_popup_window_geometry_and_style(app, &win, iw, ih, true);
        if !is_vis {
            let _ = app.emit_to("insights", "window-reopen", ());
        } else {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
        return Ok(());
    }

    build_insights_window(app)?;
    Ok(())
}

#[tauri::command]
async fn open_insights_window(app: AppHandle) -> Result<(), String> {
    open_insights_window_inner(&app)
}

#[tauri::command]
fn reveal_insights_window(app: AppHandle, height: Option<f64>) -> Result<(), String> {
    let _ = height;
    let Some(win) = app.get_webview_window("insights") else {
        return Ok(());
    };
    let win_clone = win.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let _ = app.run_on_main_thread(move || {
        let _ = win_clone.show();
        let _ = win_clone.set_focus();
        let _ = done_tx.send(());
    });
    let _ = done_rx.recv();
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    let trimmed = url.trim();
    if !trimmed.starts_with("https://")
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '&' || c == '|')
    {
        return Err("仅允许打开安全的 https:// 链接".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("打开外部链接失败: {e}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = trimmed;
    }
    Ok(())
}

fn pct_color_hex(pct: Option<f64>, exhausted: bool) -> String {
    if exhausted {
        return "#FDA4AF".to_string();
    }
    match pct {
        Some(v) if v >= 90.0 => "#FF6B7A".to_string(),
        Some(v) if v >= 80.0 => "#FBBF24".to_string(),
        Some(_) => "#FFFFFF".to_string(),
        None => "#9CA3AF".to_string(),
    }
}

fn fmt_credits(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        return String::new();
    }
    if let Ok(v) = t.parse::<f64>() {
        if v.is_finite() && (v - v.round()).abs() < 1e-6 {
            let n = v.round() as i64;
            let neg = n < 0;
            let s = n.abs().to_string();
            let mut rev = String::with_capacity(s.len() + s.len() / 3);
            for (idx, ch) in s.chars().rev().enumerate() {
                if idx > 0 && idx % 3 == 0 {
                    rev.push(',');
                }
                rev.push(ch);
            }
            let out: String = rev.chars().rev().collect();
            return if neg { format!("-{out}") } else { out };
        }
    }
    t.to_string()
}

fn format_reset_with_cd(ts_opt: Option<f64>, rst: &str, empty_fallback: &str) -> String {
    let trimmed = rst.trim();
    let now = api_client::now_unix_secs();
    if let Some(ts) = ts_opt {
        if ts > now {
            let cd = api_client::format_reset_countdown(Some(ts), trimmed);
            let label = if trimmed.is_empty() { "--" } else { trimmed };
            return format!("{label}（剩 {cd}）");
        }
    }
    if !trimmed.is_empty() && trimmed != "--" {
        format!("{trimmed} 重置")
    } else {
        empty_fallback.to_string()
    }
}

fn json_str_list(v: Option<&serde_json::Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(|s| s.to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn build_source_detail(state: &Arc<AppState>, source_id: &str) -> SourceDetail {
    let cache = state
        .cache
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    match source_id {
        "gem" => {
            let cp = cache.current_pct;
            let wp = cache.weekly_pct;
            let c_rem = fmt_credits(&cache.current_remaining);
            let w_rem = fmt_credits(&cache.weekly_remaining);
            let c_rst = format_reset_with_cd(cache.current_reset_ts, &cache.current_reset, "-- 重置");
            let w_rst = format_reset_with_cd(cache.weekly_reset_ts, &cache.weekly_reset, "-- 重置");

            let gm = cache.gemini_models.as_ref();
            let mut depths = json_str_list(gm.and_then(|v| v.get("depths")));
            if depths.is_empty() {
                depths = vec!["低".to_string(), "中".to_string(), "高".to_string()];
            }
            let depths_str = depths.join("/");
            let mut chat_list = json_str_list(gm.and_then(|v| v.get("chat")));
            if chat_list.is_empty() {
                chat_list = vec![
                    "自动".to_string(),
                    "4 Hydrogen".to_string(),
                    "4 Neon".to_string(),
                    "4 Carbon".to_string(),
                ];
            }
            let task_list = json_str_list(gm.and_then(|v| v.get("task")));
            let task_depths = json_str_list(gm.and_then(|v| v.get("taskDepths")));
            let locked_list = json_str_list(gm.and_then(|v| v.get("locked")));
            let has_task = gm
                .and_then(|v| v.get("hasTask"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true);

            let mut mgroups = vec![DetailModelGroup {
                group: format!("对话模式（可选思考深度：{depths_str}）"),
                locked: false,
                items: chat_list
                    .into_iter()
                    .map(|m| {
                        let d = if m == "自动" || m.eq_ignore_ascii_case("Auto") {
                            "自适应".to_string()
                        } else {
                            depths_str.clone()
                        };
                        DetailModelItem { name: m, depth: d }
                    })
                    .collect(),
            }];

            if !task_list.is_empty() {
                let t_depths_str = task_depths.join("/");
                let t_title = if t_depths_str.is_empty() {
                    "任务模式".to_string()
                } else {
                    format!("任务模式（可选深度：{t_depths_str}）")
                };
                mgroups.push(DetailModelGroup {
                    group: t_title,
                    locked: false,
                    items: task_list
                        .into_iter()
                        .map(|m| {
                            let d = if m == "自动" || m.eq_ignore_ascii_case("Auto") {
                                "自适应".to_string()
                            } else if !t_depths_str.is_empty() {
                                t_depths_str.clone()
                            } else {
                                "可用".to_string()
                            };
                            DetailModelItem { name: m, depth: d }
                        })
                        .collect(),
                });
            } else if has_task {
                mgroups.push(DetailModelGroup {
                    group: "任务模式（暂无深度选择）".to_string(),
                    locked: false,
                    items: vec![DetailModelItem {
                        name: "任务模式".to_string(),
                        depth: "默认".to_string(),
                    }],
                });
            }

            if !locked_list.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "未开放 / 需升级".to_string(),
                    locked: true,
                    items: locked_list
                        .into_iter()
                        .map(|m| DetailModelItem {
                            name: m,
                            depth: "需升级".to_string(),
                        })
                        .collect(),
                });
            }

            SourceDetail {
                source_id: "gem".to_string(),
                head: "Gemini".to_string(),
                dot_color: "#5B9BFF".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.current_exhausted),
                        qty: if c_rem.is_empty() {
                            String::new()
                        } else {
                            format!("剩余 {c_rem} Credits")
                        },
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.weekly_exhausted),
                        qty: if w_rem.is_empty() {
                            String::new()
                        } else {
                            format!("剩余 {w_rem} Credits")
                        },
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
            }
        }
        "ag_gem" => {
            let cp = cache.agy.gem_cur_pct;
            let wp = cache.agy.gem_wk_pct;
            let c_rst = format_reset_with_cd(
                cache.agy.gem_cur_reset_ts,
                &cache.agy.gem_cur_reset,
                "当前满额",
            );
            let w_rst = format_reset_with_cd(
                cache.agy.gem_wk_reset_ts,
                &cache.agy.gem_wk_reset,
                "当前满额",
            );

            let mut g4_items = Vec::new();
            let mut orch_items = Vec::new();
            for m in &cache.agy.gem_models {
                let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                if name.is_empty() {
                    continue;
                }
                let depth = json_str_list(m.get("depths")).join(" / ");
                if name.to_ascii_lowercase().contains("orchestrator") {
                    orch_items.push(DetailModelItem {
                        name: name.to_string(),
                        depth,
                    });
                } else {
                    g4_items.push(DetailModelItem {
                        name: name.replace("Gemini ", ""),
                        depth,
                    });
                }
            }
            let mut mgroups = Vec::new();
            if !g4_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "Gemini 系列（可用 · 含思考深度）".to_string(),
                    locked: false,
                    items: g4_items,
                });
            }
            if !orch_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "Orchestrator 系列（可用）".to_string(),
                    locked: false,
                    items: orch_items,
                });
            }
            if mgroups.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: "可用模型".to_string(),
                    locked: false,
                    items: vec![DetailModelItem {
                        name: "同步后自动解析".to_string(),
                        depth: String::new(),
                    }],
                });
            }

            SourceDetail {
                source_id: "ag_gem".to_string(),
                head: "Antigravity · Gemini".to_string(),
                dot_color: "#9D7BFF".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.agy.gem_cur_exhausted),
                        qty: String::new(),
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.agy.gem_wk_exhausted),
                        qty: String::new(),
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
            }
        }
        "ag_cg" => {
            let cp = cache.agy.cg_cur_pct;
            let wp = cache.agy.cg_wk_pct;
            let c_rst = format_reset_with_cd(
                cache.agy.cg_cur_reset_ts,
                &cache.agy.cg_cur_reset,
                "当前满额",
            );
            let w_rst = format_reset_with_cd(
                cache.agy.cg_wk_reset_ts,
                &cache.agy.cg_wk_reset,
                "当前满额",
            );

            let items: Vec<DetailModelItem> = cache
                .agy
                .cg_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: json_str_list(m.get("depths")).join(" / "),
                    })
                })
                .collect();

            let mgroups = vec![DetailModelGroup {
                group: "Claude & GPT 系列（可用 · 含思考深度）".to_string(),
                locked: false,
                items: if items.is_empty() {
                    vec![DetailModelItem {
                        name: "同步后自动解析".to_string(),
                        depth: String::new(),
                    }]
                } else {
                    items
                },
            }];

            SourceDetail {
                source_id: "ag_cg".to_string(),
                head: "Antigravity · Claude & GPT".to_string(),
                dot_color: "#F06A9E".to_string(),
                sub: String::new(),
                cards: vec![
                    DetailCard {
                        title: "5 小时已用".to_string(),
                        pct: cp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(cp, cp.is_some() && cache.agy.cg_cur_exhausted),
                        qty: String::new(),
                        reset: c_rst,
                    },
                    DetailCard {
                        title: "每周已用".to_string(),
                        pct: wp.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "未获取".to_string()),
                        color: pct_color_hex(wp, wp.is_some() && cache.agy.cg_wk_exhausted),
                        qty: String::new(),
                        reset: w_rst,
                    },
                ],
                usage_details: Vec::new(),
                model_groups: mgroups,
            }
        }
        _ => {
            let st = &cache.studio;
            let tier = if st.tier.trim().is_empty() {
                "免费层级".to_string()
            } else {
                st.tier.trim().to_string()
            };
            let peak_pct = st.peak_pct;
            let (left_pct_str, left_col, left_qty, left_rst) = if let Some(top0) = st.top_usage.first() {
                let tname = top0.get("name").and_then(|v| v.as_str()).unwrap_or("模型");
                let mut tqty = top0.get("qty").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if tqty.is_empty() {
                    if let Some(rpd) = top0.get("rpdRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("RPD {rpd}");
                    } else if let Some(tpm) = top0.get("tpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("TPM {tpm}");
                    } else if let Some(rpm) = top0.get("rpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        tqty = format!("RPM {rpm}");
                    }
                }
                let pval = peak_pct.or_else(|| top0.get("pct").and_then(|v| v.as_f64())).unwrap_or(0.0);
                let qty = if tqty.is_empty() {
                    tname.to_string()
                } else {
                    format!("{tname} · {tqty}")
                };
                let rst = top0
                    .get("reset")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("太平洋时间 00:00 重置")
                    .to_string();
                (
                    format!("{pval:.1}%"),
                    pct_color_hex(Some(pval), st.peak_exhausted),
                    qty,
                    rst,
                )
            } else {
                (
                    peak_pct.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "0.0%".to_string()),
                    peak_pct
                        .map(|v| pct_color_hex(Some(v), st.peak_exhausted))
                        .unwrap_or_else(|| "#FFFFFF".to_string()),
                    "今日暂无 API 调用记录".to_string(),
                    "太平洋时间 00:00 重置".to_string(),
                )
            };

            let cards = vec![
                DetailCard {
                    title: "今日峰值用量".to_string(),
                    pct: left_pct_str,
                    color: left_col,
                    qty: left_qty,
                    reset: left_rst,
                },
                DetailCard {
                    title: "可用模型数".to_string(),
                    pct: format!("{} 可用", st.avail_count),
                    color: "#34C78A".to_string(),
                    qty: format!("{} 个当前层级未开放", st.locked_count),
                    reset: "按最新主力自动排序".to_string(),
                },
            ];

            let mut usage_details = Vec::new();
            for item in &st.top_usage {
                let mut parts = Vec::new();
                if let Some(rpd) = item.get("rpdRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("RPD {rpd}"));
                }
                if let Some(rpm) = item.get("rpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("RPM {rpm}"));
                }
                if let Some(tpm) = item.get("tpmRaw").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    parts.push(format!("TPM {tpm}"));
                }
                if parts.is_empty() {
                    if let Some(q) = item.get("qty").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        parts.push(q.to_string());
                    }
                }
                let ipct = item.get("pct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let iexh = item
                    .get("exhausted")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                usage_details.push(DetailUsageRow {
                    name: item.get("name").and_then(|v| v.as_str()).unwrap_or("模型").to_string(),
                    pct: ipct,
                    color: pct_color_hex(Some(ipct), iexh),
                    detail: if parts.is_empty() {
                        "已调用".to_string()
                    } else {
                        parts.join(" · ")
                    },
                });
            }

            let mut mgroups = Vec::new();
            let avail_items: Vec<DetailModelItem> = st
                .avail_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    let lim = m.get("limit").and_then(|v| v.as_str()).unwrap_or("");
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: lim.to_string(),
                    })
                })
                .collect();
            if !avail_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: format!("最新主力可用（共 {} 个）", st.avail_count),
                    locked: false,
                    items: avail_items,
                });
            }
            let locked_items: Vec<DetailModelItem> = st
                .locked_models
                .iter()
                .filter_map(|m| {
                    let name = m.get("name").and_then(|v| v.as_str())?.trim();
                    if name.is_empty() {
                        return None;
                    }
                    Some(DetailModelItem {
                        name: name.to_string(),
                        depth: "限额 0".to_string(),
                    })
                })
                .collect();
            if !locked_items.is_empty() {
                mgroups.push(DetailModelGroup {
                    group: format!("当前层级未开放（共 {} 个）", st.locked_count),
                    locked: true,
                    items: locked_items,
                });
            }

            SourceDetail {
                source_id: "studio".to_string(),
                head: "AI Studio".to_string(),
                dot_color: "#34C78A".to_string(),
                sub: tier,
                cards,
                usage_details,
                model_groups: mgroups,
            }
        }
    }
}

#[tauri::command]
fn get_source_detail(
    state: tauri::State<'_, Arc<AppState>>,
    source_id: Option<String>,
) -> SourceDetail {
    let resolved = source_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| state.active_detail_source.lock().ok().and_then(|g| g.clone()))
        .unwrap_or_else(|| "gem".to_string());
    build_source_detail(&state, &resolved)
}

fn build_detail_window(app: &AppHandle) -> Result<WebviewWindow, String> {
    let dw = 386.0_f64;
    let dh = 320.0_f64;
    let pos_opt = compute_adjacent_window_pos(app, dw, dh);

    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        "detail",
        tauri::WebviewUrl::App("detail.html".into()),
    )
    .title("LiquidQuota · 来源详情")
    .inner_size(dw, dh)
    .resizable(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(true)
    .visible(false);

    if let Some((tx, ty)) = pos_opt {
        builder = builder.position(tx, ty);
    } else {
        builder = builder.center();
    }

    let win = builder
        .build()
        .map_err(|e| format!("创建详情窗口失败: {e}"))?;

    #[cfg(target_os = "windows")]
    {
        let (mat, scheme, topmost) = read_popup_style(app);
        set_window_topmost(&win, topmost);
        apply_window_material(&win, &mat, false, &scheme);
    }

    Ok(win)
}

#[tauri::command]
async fn toggle_source_detail(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    source_id: String,
) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("detail") {
        let is_vis = win.is_visible().unwrap_or(false);
        let cur_active = state
            .active_detail_source
            .lock()
            .ok()
            .and_then(|g| g.clone());
        if is_vis && cur_active.as_deref() == Some(source_id.as_str()) {
            if let Ok(mut g) = state.active_detail_source.lock() {
                *g = None;
            }
            let _ = win.hide();
            let _ = app.emit_to("detail", "window-hidden", ());
            return Ok(());
        }
        if let Ok(mut g) = state.active_detail_source.lock() {
            *g = Some(source_id.clone());
        }
        if is_vis {
            let w_hide = win.clone();
            let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
            let _ = app.run_on_main_thread(move || {
                let _ = w_hide.hide();
                let _ = done_tx.send(());
            });
            let _ = done_rx.recv();
        }
        refresh_popup_window_geometry_and_style(&app, &win, 386.0, 320.0, false);
        let detail = build_source_detail(&state, &source_id);
        let _ = app.emit_to("detail", "detail-switch", &detail);
        return Ok(());
    }

    if let Ok(mut g) = state.active_detail_source.lock() {
        *g = Some(source_id);
    }
    build_detail_window(&app)?;
    Ok(())
}

#[tauri::command]
fn reveal_detail_window(app: AppHandle, height: f64, focus: Option<bool>) -> Result<(), String> {
    reveal_popup_window(
        &app,
        "detail",
        386.0,
        180.0,
        540.0,
        height,
        focus.unwrap_or(true),
    )
}

#[tauri::command]
fn hide_popup_window(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    label: String,
) -> Result<(), String> {
    if !matches!(label.as_str(), "settings" | "detail" | "insights") {
        return Ok(());
    }
    if label == "settings" {
        close_debug_preview_windows(&app);
    } else if label == "detail" {
        if let Ok(mut g) = state.active_detail_source.lock() {
            *g = None;
        }
    }
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.hide();
        let _ = app.emit_to(&label, "window-hidden", ());
    }
    Ok(())
}

#[tauri::command]
fn close_detail_window(app: AppHandle, state: tauri::State<'_, Arc<AppState>>) -> Result<(), String> {
    hide_popup_window(app, state, "detail".to_string())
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
            #[cfg(target_os = "windows")]
            let is_light = resolve_is_light_theme(&scheme);
            #[cfg(not(target_os = "windows"))]
            let is_light = scheme == "light";
            #[cfg(target_os = "windows")]
            if let Some(main_win) = app.get_webview_window("main") {
                sample_active_mica_rgb(&main_win, state, is_light);
            }
            Some(resolve_mica_bg_css(state, is_light))
        } else {
            None
        };
        let tw_prep = toast_win.clone();
        let was_vis = toast_win.is_visible().unwrap_or(false);
        let mat_for_main = mat.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let _ = app.run_on_main_thread(move || {
            if was_vis {
                show_window_noactivate(&tw_prep, false);
            }
            #[cfg(target_os = "windows")]
            apply_window_material(&tw_prep, &mat_for_main, mat_for_main == "liquid_glass", &scheme);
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
fn clear_toast_backdrop(wt: &WebviewWindow) {
    let _ = wt.set_effects(None);
    if let Ok(hwnd) = wt.hwnd() {
        unsafe {
            set_swca_accent(hwnd.0 as *mut core::ffi::c_void, 0, 0, 0);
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
            show_window_noactivate(&tw, false);
        });
    }
}

fn enqueue_toast(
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
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE,
            };
            if let Ok(hwnd) = tw_clone.hwnd() {
                let z = if want_top { HWND_TOPMOST } else { HWND_NOTOPMOST };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd.0 as *mut core::ffi::c_void,
                        z,
                        px,
                        py,
                        pw,
                        ph,
                        SWP_NOACTIVATE,
                    );
                }
            }
        }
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
                            use windows_sys::Win32::UI::WindowsAndMessaging::{
                                SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
                            };
                            let pw = sz.width as i32;
                            let ph = (nh * scale).round().max(1.0) as i32;
                            if let Ok(hwnd) = tw.hwnd() {
                                unsafe {
                                    let _ = SetWindowPos(
                                        hwnd.0 as *mut core::ffi::c_void,
                                        core::ptr::null_mut(),
                                        0,
                                        0,
                                        pw,
                                        ph,
                                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                                    );
                                }
                            }
                        }
                        #[cfg(not(target_os = "windows"))]
                        {
                            let cur_w = sz.width as f64 / scale;
                            let _ = tw.set_size(Size::Logical(LogicalSize::new(cur_w, nh)));
                        }
                    }
                }
            }
            show_window_noactivate(&tw, true);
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
            show_window_noactivate(&tw, false);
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
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE,
            };
            let px = (tx * scale).round() as i32;
            let py = (ty * scale).round() as i32;
            let pw = (menu_w * scale).round().max(1.0) as i32;
            let ph = (menu_h * scale).round().max(1.0) as i32;
            if let Ok(hwnd) = w_clone.hwnd() {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd.0 as *mut core::ffi::c_void,
                        HWND_TOPMOST,
                        px,
                        py,
                        pw,
                        ph,
                        SWP_NOACTIVATE,
                    );
                }
            }
            apply_window_material(&w_clone, &mat, false, &scheme);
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
            open_insights_window_inner(&app)?;
        }
        "settings" => {
            open_settings_window_inner(&app)?;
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
                let detail = build_source_detail(state, &src_id);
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

    snapshot
}

fn enabled_refresh_mask(cfg: &AppConfig) -> u8 {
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
    snapshot: &mut QuotaSnapshot,
    targets: u8,
) {
    let Ok(prev) = state.last_channels.lock() else {
        return;
    };
    if targets & TARGET_GEM == 0 {
        snapshot.channels.gemini = prev.gemini.clone();
    }
    if targets & TARGET_AGY == 0 {
        snapshot.channels.agy = prev.agy.clone();
    }
    if targets & TARGET_STUDIO == 0 {
        snapshot.channels.studio = prev.studio.clone();
    }
}

fn reset_refresh_backoff(state: &Arc<AppState>) {
    if let Ok(mut sched) = state.refresh_sched.lock() {
        sched.reset_backoff();
    }
}

fn record_refresh_outcome(
    state: &Arc<AppState>,
    cfg: &AppConfig,
    cache: &QuotaCache,
    snapshot: &QuotaSnapshot,
    targets: u8,
    track_activity: bool,
) {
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
}

fn collect_enabled_reset_ts(cfg: &AppConfig, cache: &QuotaCache) -> Vec<f64> {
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

async fn run_refresh_inner(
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
        preserve_untargeted_channel_states(state, &mut snapshot, mask);

        record_refresh_outcome(state, &cfg, &cache, &snapshot, mask, true);
        record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
        let committed = commit_snapshot(app, state, cache, history, snapshot);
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

async fn run_agy_targeted_refresh(app: &AppHandle, state: &Arc<AppState>) -> QuotaSnapshot {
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
    preserve_untargeted_channel_states(state, &mut snapshot, TARGET_AGY);

    record_refresh_outcome(state, &cfg, &cache, &snapshot, TARGET_AGY, false);
    record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
    let committed = commit_snapshot(app, state, cache, history, snapshot);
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

#[tauri::command]
fn get_live_work_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> local_telemetry::LiveWorkSummary {
    if let Ok(g) = state.debug_work_override.lock() {
        if let Some(ref ov) = *g {
            return ov.clone();
        }
    }
    state
        .telemetry
        .lock()
        .map(|tel| tel.live_work_summary())
        .unwrap_or_default()
}

#[tauri::command]
fn get_insights_data(
    state: tauri::State<'_, Arc<AppState>>,
    pool: Option<String>,
    window: Option<String>,
    granularity: Option<String>,
) -> local_telemetry::InsightsPayload {
    let p = pool.unwrap_or_else(|| "all".to_string());
    let w = window.unwrap_or_else(|| "5h".to_string());
    let g = granularity.unwrap_or_else(|| "auto".to_string());
    let pool_resets = state
        .cache
        .lock()
        .map(|c| {
            HashMap::from([
                ("ag_gem", (c.agy.gem_cur_reset_ts, c.agy.gem_wk_reset_ts)),
                ("ag_cg", (c.agy.cg_cur_reset_ts, c.agy.cg_wk_reset_ts)),
            ])
        })
        .unwrap_or_default();
    let mut payload = state
        .telemetry
        .lock()
        .map(|tel| tel.build_insights_payload(&p, &w, &g, &pool_resets))
        .unwrap_or_default();

    let ov_opt = state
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
}

#[tauri::command]
fn get_pricing_info(state: tauri::State<'_, Arc<AppState>>) -> pricing::PricingCache {
    state
        .telemetry
        .lock()
        .map(|tel| tel.get_pricing_info())
        .unwrap_or_default()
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
    let pricing = pricing::sync_pricing_from_litellm(&client).await?;
    let badges = state.telemetry.lock().ok().map(|mut tel| {
        tel.set_pricing(pricing.clone());
        tel.build_pool_badges()
    });
    if let Some(b) = badges {
        let _ = app.emit("telemetry-updated", &b);
    }
    let _ = app.emit("pricing-updated", &pricing);
    Ok(pricing)
}

async fn try_sync_pricing(app: &AppHandle, state: &Arc<AppState>) -> bool {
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
    match pricing::sync_pricing_from_litellm(&client).await {
        Ok(pricing) => {
            let badges = state.telemetry.lock().ok().map(|mut tel| {
                tel.set_pricing(pricing.clone());
                tel.build_pool_badges()
            });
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
fn get_quota_snapshot(state: tauri::State<'_, Arc<AppState>>) -> QuotaSnapshot {
    current_snapshot(&state, Vec::new())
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
fn get_workbuddy_summary(
    state: tauri::State<'_, Arc<AppState>>,
) -> workbuddy_telemetry::WorkbuddySummary {
    let enabled = state
        .config
        .lock()
        .map(|c| c.show_workbuddy)
        .unwrap_or(false);
    if !enabled {
        return workbuddy_telemetry::WorkbuddySummary::default();
    }
    let pricing = state
        .telemetry
        .lock()
        .map(|t| t.get_pricing_info())
        .unwrap_or_default();
    if let Ok(mut wb) = state.workbuddy.lock() {
        let mut s = wb.summary();
        if s.updated_at <= 0.0 {
            wb.scan();
            s = wb.summary();
        }
        workbuddy_telemetry::apply_pricing(&mut s, &pricing);
        return s;
    }
    workbuddy_telemetry::WorkbuddySummary::default()
}

#[tauri::command]
fn get_wb_billing(state: tauri::State<'_, Arc<AppState>>) -> workbuddy_billing::WbBilling {
    state
        .wb_billing
        .lock()
        .map(|b| b.clone())
        .unwrap_or_default()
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

const DEBUG_PREVIEW_TARGETS: [(&str, &str); 3] = [
    ("debug_preview_full", "full"),
    ("debug_preview_dock", "dock-right"),
    ("debug_preview_notch", "notch"),
];

fn close_debug_preview_windows(app: &AppHandle) {
    for (lbl, _) in DEBUG_PREVIEW_TARGETS {
        if let Some(w) = app.get_webview_window(lbl) {
            let _ = w.destroy();
        }
    }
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
    close_debug_preview_windows(&app);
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
    let dock_h = compute_dock_height(enabled_count, mat != "liquid_glass");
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
            apply_window_material(&win, &mat, shaped_for_mode(&mat, pmode), &scheme);
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
            };
            let px = (tx * scale).round() as i32;
            let py = (ty * scale).round() as i32;
            let pw = (w * scale).round().max(1.0) as i32;
            let ph = (h * scale).round().max(1.0) as i32;
            if let Ok(hwnd) = win.hwnd() {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd.0 as *mut core::ffi::c_void,
                        std::ptr::null_mut(),
                        px,
                        py,
                        pw,
                        ph,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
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
    close_debug_preview_windows(&app);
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
    preserve_untargeted_channel_states(state, &mut snapshot, targets);
    record_refresh_outcome(state, &cfg, &cache, &snapshot, targets, true);
    record_telemetry_observations(app, state, &cfg, &cache, &snapshot);
    let committed = commit_snapshot(app, state, cache, history, snapshot);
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
            } else if cdp::check_login_ready_on_port(port).await {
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
    if new_config.screenshot_hotkey.trim().is_empty() {
        new_config.screenshot_hotkey = "Ctrl+Shift+S".to_string();
    }
    let old_cfg = state
        .config
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    // 保留实时窗口位置、当前形态与主卡片趋势时间窗，防止设置窗口覆盖
    new_config.x = old_cfg.x;
    new_config.y = old_cfg.y;
    new_config.last_mode = old_cfg.last_mode.clone();
    new_config.sparkline_window = old_cfg.sparkline_window.clone();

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
                set_window_topmost(&w_clone, top);
            });
        }
    }

    let cur_mode = state
        .mode
        .lock()
        .map(|m| m.clone())
        .unwrap_or_else(|_| "full".to_string());
    if new_count != old_count {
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
        let is_shaped_main = shaped_for_mode(&mat, &cur_mode);
        let _ = app.run_on_main_thread(move || {
            #[cfg(target_os = "windows")]
            {
                if let Some(wm) = app_m.get_webview_window("main") {
                    apply_window_material(&wm, &mat_m, is_shaped_main, &scheme_m);
                }
                if let Some(ws) = app_m.get_webview_window("settings") {
                    apply_window_material(&ws, &mat_m, false, &scheme_m);
                }
                if let Some(wd) = app_m.get_webview_window("detail") {
                    apply_window_material(&wd, &mat_m, false, &scheme_m);
                }
                if let Some(wi) = app_m.get_webview_window("insights") {
                    apply_window_material(&wi, &mat_m, false, &scheme_m);
                }
                for (plbl, pmode) in DEBUG_PREVIEW_TARGETS {
                    if let Some(wp) = app_m.get_webview_window(plbl) {
                        apply_window_material(&wp, &mat_m, shaped_for_mode(&mat_m, pmode), &scheme_m);
                    }
                }
                if let Some(wt) = app_m.get_webview_window("toast") {
                    if mat_changed {
                        clear_toast_backdrop(&wt);
                        show_window_noactivate(&wt, false);
                    } else if wt.is_visible().unwrap_or(false) {
                        apply_window_material(&wt, &mat_m, mat_m == "liquid_glass", &scheme_m);
                    }
                }
                if let Some(wmenu) = app_m.get_webview_window("menu") {
                    if wmenu.is_visible().unwrap_or(false) {
                        apply_window_material(&wmenu, &mat_m, false, &scheme_m);
                    }
                }
            }
            #[cfg(not(target_os = "windows"))]
            let _ = is_shaped_main;
            if mat_changed && matches!(cur_mode_m.as_str(), "dock-left" | "dock-right") {
                if let Some(wm) = app_m.get_webview_window("main") {
                    resize_dock_or_notch(&wm, &state_m, &cur_mode_m, new_count);
                }
            }
            if !mat_changed && mat_m == "mica" {
                #[cfg(target_os = "windows")]
                let is_light = resolve_is_light_theme(&scheme_m);
                #[cfg(not(target_os = "windows"))]
                let is_light = scheme_m == "light";
                let mica_bg = resolve_mica_bg_css(&state_m, is_light);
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
        let is_shaped_main = shaped_for_mode(&mat, &cur_mode);
        let app_m = app.clone();
        let state_m = Arc::clone(&*state);
        let _ = app.run_on_main_thread(move || {
            if let Some(wm) = app_m.get_webview_window("main") {
                apply_window_material(&wm, &mat, is_shaped_main, &scheme);
            }
            if let Some(ws) = app_m.get_webview_window("settings") {
                apply_window_material(&ws, &mat, false, &scheme);
            }
            if let Some(wd) = app_m.get_webview_window("detail") {
                apply_window_material(&wd, &mat, false, &scheme);
            }
            if let Some(wi) = app_m.get_webview_window("insights") {
                apply_window_material(&wi, &mat, false, &scheme);
            }
            for (plbl, pmode) in DEBUG_PREVIEW_TARGETS {
                if let Some(wp) = app_m.get_webview_window(plbl) {
                    apply_window_material(&wp, &mat, shaped_for_mode(&mat, pmode), &scheme);
                }
            }
            if let Some(wt) = app_m.get_webview_window("toast") {
                if wt.is_visible().unwrap_or(false) {
                    apply_window_material(&wt, &mat, mat == "liquid_glass", &scheme);
                    if mat == "mica" {
                        let mica_bg =
                            resolve_mica_bg_css(&state_m, resolve_is_light_theme(&scheme));
                        let _ = app_m.emit_to("toast", "mica-tint", &mica_bg);
                    }
                }
            }
            if let Some(wmenu) = app_m.get_webview_window("menu") {
                if wmenu.is_visible().unwrap_or(false) {
                    apply_window_material(&wmenu, &mat, false, &scheme);
                }
            }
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

        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
            };
            let px = (tx * scale).round() as i32;
            let py = (ty * scale).round() as i32;
            let pw = (tw * scale).round().max(1.0) as i32;
            let ph = (th * scale).round().max(1.0) as i32;
            if let Ok(hwnd) = win.hwnd() {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd.0 as *mut core::ffi::c_void,
                        core::ptr::null_mut(),
                        px,
                        py,
                        pw,
                        ph,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            use tauri::{LogicalPosition, Position};
            let _ = win.set_size(Size::Logical(LogicalSize::new(tw, th)));
            let _ = win.set_position(Position::Logical(LogicalPosition::new(tx, ty)));
        }
    }

    set_window_topmost(win, cfg.always_on_top);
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
        wb_login_watching: AtomicBool::new(false),
        last_pricing_try_secs: AtomicU64::new(0),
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
                set_toast_noactivate(&toast_win);
                show_window_noactivate(&toast_win, false);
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
                                set_window_topmost(&w, new_cfg.always_on_top);
                            }
                            let _ = app.emit("config-updated", &new_cfg);
                        }
                    }
                    "tray_insights" => {
                        let _ = open_insights_window_inner(app);
                    }
                    "tray_settings" => {
                        let _ = open_settings_window_inner(app);
                    }
                    "tray_exit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;

            // 3. 后台启动清理 & 定时刷新任务
            let app_bg = app.handle().clone();
            let state_bg = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                let init_dir = state_bg.data_dir.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    cdp::cleanup_orphan_headless(&init_dir);
                    cdp::prune_browser_profile(&init_dir);
                })
                .await;
                tokio::time::sleep(Duration::from_millis(800)).await;
                if !state_bg.debug_mock_active.load(Ordering::SeqCst)
                    && !state_bg.login_watching.load(Ordering::SeqCst)
                {
                    let start_mask = state_bg
                        .config
                        .lock()
                        .map(|c| enabled_refresh_mask(&c))
                        .unwrap_or(0);
                    let _ = run_refresh_inner(&app_bg, &state_bg, start_mask, false).await;
                }

                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    if state_bg.debug_mock_active.load(Ordering::SeqCst)
                        || state_bg.login_watching.load(Ordering::SeqCst)
                        || state_bg.refreshing.load(Ordering::SeqCst)
                    {
                        continue;
                    }

                    let now = api_client::now_unix_secs();
                    let (cfg_g, cache_g) = {
                        let cfg_g = state_bg
                            .config
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        let cache_g = state_bg
                            .cache
                            .lock()
                            .map(|g| g.clone())
                            .unwrap_or_default();
                        (cfg_g, cache_g)
                    };
                    let enabled_mask = enabled_refresh_mask(&cfg_g);
                    let reset_candidates = collect_enabled_reset_ts(&cfg_g, &cache_g);

                    let due_mask = {
                        let mut sched = match state_bg.refresh_sched.lock() {
                            Ok(g) => g,
                            Err(_) => continue,
                        };
                        let mut reset_due = false;
                        for rts in reset_candidates {
                            if rts > 0.0 {
                                let past = now - rts;
                                if (3.0..=60.0).contains(&past) {
                                    let key = rts.round() as i64;
                                    if sched.triggered_reset_ts.insert(key) {
                                        reset_due = true;
                                    }
                                }
                            }
                        }
                        let idle_secs = get_user_idle_secs();
                        // 仅智能自适应模式采样前台窗口；固定间隔与仅手动不套用前台规则
                        let fg_mask = if cfg_g.refresh_seconds < 0 {
                            foreground::current_match_mask() & enabled_mask
                        } else {
                            0
                        };
                        sched.note_foreground(now, fg_mask);
                        compute_due_mask(
                            &mut sched,
                            now,
                            enabled_mask,
                            cfg_g.refresh_seconds,
                            reset_due,
                            idle_secs,
                            fg_mask,
                        )
                    };

                    if due_mask != 0 {
                        let _ = run_refresh_inner(&app_bg, &state_bg, due_mask, false).await;
                    }
                }
            });

            // 3b. 事件驱动本机 Token 增量监听 & Antigravity 定向刷新
            let app_tel = app.handle().clone();
            let state_tel = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                let mut pending_agy_refresh_at: Option<f64> = None;
                let mut last_work_key: Option<(
                    u32,
                    u32,
                    u32,
                    u32,
                    String,
                    String,
                    String,
                    u64,
                    Vec<(String, String, u32, u32, u32, u32, String, String, u64)>,
                )> = None;
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    let scan_res = state_tel.telemetry.lock().ok().map(|mut tel| {
                        let delta = tel.scan_incremental();
                        let badges = if delta.new_turns > 0 {
                            Some(tel.build_pool_badges())
                        } else {
                            None
                        };
                        let summary = tel.live_work_summary();
                        (delta, badges, summary)
                    });
                    if let Some((delta, badges_opt, summary)) = scan_res {
                        if delta.new_turns > 0 {
                            if let Some(badges) = badges_opt {
                                let _ = app_tel.emit("telemetry-updated", &badges);
                            }
                            pending_agy_refresh_at =
                                Some(api_client::now_unix_secs() + 2.5);
                        }
                        let mut per_pool_key: Vec<(
                            String,
                            String,
                            u32,
                            u32,
                            u32,
                            u32,
                            String,
                            String,
                            u64,
                        )> = summary
                            .by_source
                            .iter()
                            .map(|(k, v)| {
                                (
                                    k.clone(),
                                    v.top_state.clone(),
                                    v.running_count,
                                    v.waiting_count,
                                    v.stalled_count,
                                    v.just_done_count,
                                    v.top_action.clone(),
                                    v.active_model.clone(),
                                    v.burn_rate_tpm.round() as u64,
                                )
                            })
                            .collect();
                        per_pool_key.sort();
                        let work_key = (
                            summary.running_count,
                            summary.attention_count,
                            summary.just_done_count,
                            summary.error_streak_count,
                            summary.top_state.clone(),
                            summary.top_action.clone(),
                            summary.top_title.clone(),
                            summary.total_burn_rate_tpm.round() as u64,
                            per_pool_key,
                        );
                        let has_work_override = state_tel
                            .debug_work_override
                            .lock()
                            .map(|g| g.is_some())
                            .unwrap_or(false);
                        if !has_work_override
                            && (delta.runtime_changed
                                || delta.new_turns > 0
                                || last_work_key.as_ref() != Some(&work_key))
                        {
                            last_work_key = Some(work_key);
                            let _ = app_tel.emit("work-status-updated", &summary);
                        }
                    }

                    let Some(due_at) = pending_agy_refresh_at else {
                        continue;
                    };
                    let now = api_client::now_unix_secs();
                    if now < due_at {
                        continue;
                    }

                    if state_tel.debug_mock_active.load(Ordering::SeqCst)
                        || state_tel.login_watching.load(Ordering::SeqCst)
                    {
                        pending_agy_refresh_at = None;
                        continue;
                    }

                    let (want_agy, is_manual_only) = state_tel
                        .config
                        .lock()
                        .map(|c| (c.show_ag_gemini || c.show_ag_cg, c.refresh_seconds == 0))
                        .unwrap_or((false, false));
                    if !want_agy || is_manual_only {
                        pending_agy_refresh_at = None;
                        continue;
                    }

                    if state_tel.refreshing.load(Ordering::SeqCst) {
                        continue;
                    }

                    let sched_state = state_tel
                        .refresh_sched
                        .lock()
                        .map(|s| (s.backoff_until_ts, s.agy.last_refresh_ts))
                        .unwrap_or((0.0, 0.0));
                    if now < sched_state.0 {
                        pending_agy_refresh_at = None;
                        continue;
                    }
                    if sched_state.1 > 0.0 && (now - sched_state.1) < 10.0 {
                        continue;
                    }

                    pending_agy_refresh_at = None;
                    let _ = run_agy_targeted_refresh(&app_tel, &state_tel).await;
                }
            });

            // 3b2. WorkBuddy 本机只读遥测（3s 轻量增量）
            let app_wb = app.handle().clone();
            let state_wb = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                let mut last_sig = String::new();
                loop {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let enabled = state_wb
                        .config
                        .lock()
                        .map(|c| c.show_workbuddy)
                        .unwrap_or(false);
                    if !enabled {
                        continue;
                    }
                    let (sig, maybe_summary) = match state_wb.workbuddy.lock() {
                        Ok(mut wb) => {
                            wb.scan();
                            let sig = wb.signature();
                            if sig != last_sig {
                                (sig, Some(wb.summary()))
                            } else {
                                (sig, None)
                            }
                        }
                        Err(_) => continue,
                    };
                    if let Some(mut summary) = maybe_summary {
                        let pricing = state_wb
                            .telemetry
                            .lock()
                            .map(|t| t.get_pricing_info())
                            .unwrap_or_default();
                        workbuddy_telemetry::apply_pricing(&mut summary, &pricing);
                        last_sig = sig;
                        let _ = app_wb.emit("workbuddy-updated", &summary);
                    }
                }
            });

            // 3c. LiteLLM 费率：启动静默同步 + 运行期每 10 分钟检查 24h 续期（失败 30 分钟退避）
            let app_price = app.handle().clone();
            let state_price = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _ = try_sync_pricing(&app_price, &state_price).await;
                loop {
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    let need = state_price
                        .telemetry
                        .lock()
                        .map(|t| t.pricing_needs_sync())
                        .unwrap_or(false);
                    if need {
                        let _ = try_sync_pricing(&app_price, &state_price).await;
                    }
                }
            });

            // 3d. WorkBuddy 云端账单：启动同步一次 + 运行期每 30 分钟刷新（仅已登录会话）
            let app_wbb = app.handle().clone();
            let state_wbb = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(6)).await;
                loop {
                    let enabled = state_wbb
                        .config
                        .lock()
                        .map(|c| c.show_workbuddy)
                        .unwrap_or(false);
                    if !state_wbb.wb_login_watching.load(Ordering::SeqCst)
                        && enabled
                        && workbuddy_billing::has_saved_session(&state_wbb.data_dir)
                    {
                        match workbuddy_billing::fetch_billing(&state_wbb.http_client, &state_wbb.data_dir).await {
                            Ok(b) => {
                                if let Ok(mut g) = state_wbb.wb_billing.lock() {
                                    *g = b.clone();
                                }
                                let _ = app_wbb.emit("wb-billing-updated", &b);
                            }
                            Err(e) => {
                                let prev = state_wbb
                                    .wb_billing
                                    .lock()
                                    .map(|g| g.clone())
                                    .unwrap_or_default();
                                let next = workbuddy_billing::save_error_billing(
                                    &state_wbb.data_dir,
                                    &prev,
                                    &e,
                                );
                                if let Ok(mut g) = state_wbb.wb_billing.lock() {
                                    *g = next.clone();
                                }
                                let _ = app_wbb.emit("wb-billing-updated", &next);
                            }
                        }
                    }
                    tokio::time::sleep(Duration::from_secs(1800)).await;
                }
            });

            // 4. 空闲陪伴 60s 巡检任务
            let app_idle = app.handle().clone();
            let state_idle = Arc::clone(&state_for_setup);
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let cfg = state_idle
                        .config
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let payload = state_idle
                        .bubble_engine
                        .lock()
                        .ok()
                        .and_then(|mut eng| eng.on_idle_tick(&state_idle.data_dir, &cfg));
                    if let Some(p) = payload {
                        enqueue_toast(&app_idle, &state_idle, p, false);
                    }
                }
            });

            // 5. 主窗口恢复位置/形态 + 壳层效果 + 3 秒置顶/全屏避让守护 + 25ms 背景刷新探测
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
                    apply_window_material(&win, &init_mat, is_shaped_init, &init_scheme);

                    // 3 秒置顶守护 + 全屏自动避让线程
                    let app_top = app.handle().clone();
                    let state_top = Arc::clone(&state_for_setup);
                    std::thread::spawn(move || loop {
                        std::thread::sleep(Duration::from_secs(3));
                        let Some(w_main) = app_top.get_webview_window("main") else {
                            break;
                        };
                        let want_top = state_top
                            .config
                            .lock()
                            .map(|c| c.always_on_top)
                            .unwrap_or(true);
                        if !want_top || !w_main.is_visible().unwrap_or(false) {
                            continue;
                        }
                        let fs = is_foreground_fullscreen(&app_top);
                        state_top.temp_unpinned.store(fs, Ordering::Relaxed);
                        let h_apply = app_top.clone();
                        let _ = app_top.run_on_main_thread(move || {
                            if let Some(wm) = h_apply.get_webview_window("main") {
                                set_window_topmost(&wm, !fs);
                            }
                            if let Some(wt) = h_apply.get_webview_window("toast") {
                                if wt.is_visible().unwrap_or(false) {
                                    set_window_topmost(&wt, !fs);
                                }
                            }
                            if let Some(wd) = h_apply.get_webview_window("detail") {
                                if wd.is_visible().unwrap_or(false) {
                                    set_window_topmost(&wd, !fs);
                                }
                            }
                            if let Some(wi) = h_apply.get_webview_window("insights") {
                                if wi.is_visible().unwrap_or(false) {
                                    set_window_topmost(&wi, !fs);
                                }
                            }
                        });
                    });

                    // DXGI 事件驱动液态玻璃背景脏区探测（静止 0% CPU，不可用时回退 250ms 前台窗口探测）
                    let app_glass = app.handle().clone();
                    let state_glass = Arc::clone(&state_for_setup);
                    std::thread::spawn(move || {
                        use windows_sys::Win32::Foundation::RECT;
                        use windows_sys::Win32::UI::WindowsAndMessaging::{
                            GetForegroundWindow, GetWindowRect,
                        };
                        let mut last_fg_state: Option<(isize, i32, i32, i32, i32)> = None;
                        let mut last_emit_inst: Option<std::time::Instant> = None;
                        loop {
                            if app_glass.get_webview_window("main").is_none() {
                                break;
                            }
                            let is_liquid_glass = state_glass
                                .config
                                .lock()
                                .map(|c| c.window_material == "liquid_glass")
                                .unwrap_or(false);
                            if !is_liquid_glass
                                || state_glass.taking_screenshot.load(Ordering::SeqCst)
                            {
                                last_fg_state = None;
                                std::thread::sleep(Duration::from_millis(250));
                                continue;
                            }
                            let all_wins = app_glass.webview_windows();
                            let mut visible_wins: Vec<(String, WebviewWindow)> = Vec::new();
                            let mut win_rects: Vec<(i32, i32, i32, i32)> = Vec::new();
                            for (lbl, w) in &all_wins {
                                if w.is_visible().unwrap_or(false) {
                                    if let (Ok(pos), Ok(sz)) = (w.outer_position(), w.outer_size())
                                    {
                                        if sz.width > 0 && sz.height > 0 {
                                            win_rects.push((
                                                pos.x,
                                                pos.y,
                                                pos.x + sz.width as i32,
                                                pos.y + sz.height as i32,
                                            ));
                                        }
                                    }
                                    visible_wins.push((lbl.clone(), w.clone()));
                                }
                            }
                            if visible_wins.is_empty() || win_rects.is_empty() {
                                last_fg_state = None;
                                std::thread::sleep(Duration::from_millis(250));
                                continue;
                            }

                            match dxgi_capture::wait_desktop_dirty_overlap(400, &win_rects) {
                                Some(true) => {
                                    last_fg_state = None;
                                    let can_emit = last_emit_inst
                                        .map(|t| t.elapsed() >= Duration::from_millis(40))
                                        .unwrap_or(true);
                                    if can_emit {
                                        last_emit_inst = Some(std::time::Instant::now());
                                        for (lbl, w) in &visible_wins {
                                            let _ = w.emit_to(lbl.as_str(), "glass-bg-changed", ());
                                        }
                                    }
                                }
                                Some(false) => {
                                    last_fg_state = None;
                                }
                                None => {
                                    std::thread::sleep(Duration::from_millis(250));
                                    let fg_state = unsafe {
                                        let fg = GetForegroundWindow();
                                        if fg.is_null() {
                                            None
                                        } else {
                                            let fg_id = fg as isize;
                                            let is_own = all_wins.values().any(|w| {
                                                w.hwnd()
                                                    .map(|h| h.0 as isize == fg_id)
                                                    .unwrap_or(false)
                                            });
                                            if is_own {
                                                None
                                            } else {
                                                let mut rect: RECT = core::mem::zeroed();
                                                if GetWindowRect(fg, &mut rect) != 0 {
                                                    Some((
                                                        fg_id,
                                                        rect.left,
                                                        rect.top,
                                                        rect.right,
                                                        rect.bottom,
                                                    ))
                                                } else {
                                                    Some((fg_id, 0, 0, 0, 0))
                                                }
                                            }
                                        }
                                    };
                                    let Some(cur) = fg_state else {
                                        continue;
                                    };
                                    if let Some(prev) = last_fg_state {
                                        if prev != cur {
                                            last_fg_state = Some(cur);
                                            let can_emit = last_emit_inst
                                                .map(|t| t.elapsed() >= Duration::from_millis(40))
                                                .unwrap_or(true);
                                            if can_emit {
                                                last_emit_inst = Some(std::time::Instant::now());
                                                for (lbl, w) in &visible_wins {
                                                    let _ = w.emit_to(
                                                        lbl.as_str(),
                                                        "glass-bg-changed",
                                                        (),
                                                    );
                                                }
                                            }
                                        }
                                    } else {
                                        last_fg_state = Some(cur);
                                    }
                                }
                            }
                        }
                    });

                    if let Ok(hwnd) = win.hwnd() {
                        let self_hwnd = hwnd.0 as isize;
                        let app_handle = app.handle().clone();
                        let state_fg = Arc::clone(&state_for_setup);
                        let fg_gen = Arc::new(AtomicU64::new(0));
                        std::thread::spawn(move || {
                            use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
                            let mut last_fg: isize = 0;
                            let mut self_fg_ticks: u8 = 0;
                            loop {
                                std::thread::sleep(Duration::from_millis(25));
                                let Some(w_now) = app_handle.get_webview_window("main") else {
                                    break;
                                };
                                let fg = unsafe { GetForegroundWindow() } as isize;
                                if fg == self_hwnd {
                                    if last_fg != self_hwnd {
                                        last_fg = self_hwnd;
                                        self_fg_ticks = 1;
                                    } else if self_fg_ticks > 0 && self_fg_ticks < 4 {
                                        self_fg_ticks += 1;
                                        if self_fg_ticks == 4 {
                                            self_fg_ticks = 0;
                                            let (mat, scheme) = state_fg
                                                .config
                                                .lock()
                                                .map(|c| {
                                                    (c.window_material.clone(), c.color_scheme.clone())
                                                })
                                                .unwrap_or_else(|_| {
                                                    ("liquid_glass".into(), "system".into())
                                                });
                                            if mat == "mica" {
                                                let is_light = resolve_is_light_theme(&scheme);
                                                sample_active_mica_rgb(&w_now, &state_fg, is_light);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                self_fg_ticks = 0;
                                if fg != 0 && fg != last_fg {
                                    last_fg = fg;
                                    let gen = fg_gen.fetch_add(1, Ordering::SeqCst) + 1;
                                    let _ = w_now.emit_to("main", "backdrop-dirty", ());
                                    let h_pulse = app_handle.clone();
                                    let gen_ref = Arc::clone(&fg_gen);
                                    std::thread::spawn(move || {
                                        for wait_ms in [80u64, 90u64, 110u64] {
                                            std::thread::sleep(Duration::from_millis(wait_ms));
                                            if gen_ref.load(Ordering::SeqCst) != gen {
                                                return;
                                            }
                                            let Some(w) = h_pulse.get_webview_window("main") else {
                                                return;
                                            };
                                            let _ = w.emit_to("main", "backdrop-dirty", ());
                                        }
                                    });
                                }
                            }
                        });
                    }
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
                        close_debug_preview_windows(window.app_handle());
                    } else if label == "detail" {
                        if let Ok(mut g) = state_for_events.active_detail_source.lock() {
                            *g = None;
                        }
                    }
                    return;
                }
            }
            if label == "settings" && matches!(event, WindowEvent::Destroyed) {
                close_debug_preview_windows(window.app_handle());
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
            capture_backdrop,
            capture_monitor_snapshot,
            take_screenshot,
            set_view_mode,
            set_notch_width,
            set_full_height,
            open_settings_window,
            reveal_settings_window,
            open_insights_window,
            reveal_insights_window,
            open_external_url,
            get_source_detail,
            toggle_source_detail,
            reveal_detail_window,
            hide_popup_window,
            close_detail_window,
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
