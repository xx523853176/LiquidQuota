use crate::{shaped_for_mode, AppState};
use std::sync::atomic::Ordering;
use std::sync::Arc;
#[cfg(target_os = "windows")]
use tauri::window::{Effect, EffectsBuilder};
#[cfg(not(target_os = "windows"))]
use tauri::{LogicalSize, Size};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

pub(crate) const DEBUG_PREVIEW_TARGETS: [(&str, &str); 3] = [
    ("debug_preview_full", "full"),
    ("debug_preview_dock", "dock-right"),
    ("debug_preview_notch", "notch"),
];

pub(crate) fn close_debug_preview_windows(app: &AppHandle) {
    for (lbl, _) in DEBUG_PREVIEW_TARGETS {
        if let Some(w) = app.get_webview_window(lbl) {
            let _ = w.destroy();
        }
    }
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
pub(crate) unsafe fn set_swca_accent(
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
pub(crate) fn is_windows_light_theme() -> bool {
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
pub(crate) fn resolve_is_light_theme(scheme: &str) -> bool {
    match scheme {
        "dark" => false,
        "light" => true,
        _ => is_windows_light_theme(),
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn resolve_is_light_theme(scheme: &str) -> bool {
    scheme == "light"
}

#[cfg(target_os = "windows")]
pub(crate) fn apply_window_material(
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
        let is_native = !is_shaped_mode && crate::is_native_material(material);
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
                            let _ = window
                                .set_effects(EffectsBuilder::new().effect(Effect::Mica).build());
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

pub(crate) fn resolve_mica_bg_css(state: &Arc<AppState>, is_light: bool) -> String {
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

/// 批量同步所有**当前可见**窗口的材质/主题，避免对隐藏中的窗口调用 `apply_window_material` 触发意外重绘显窗。
#[cfg(target_os = "windows")]
pub(crate) fn refresh_all_windows_material(
    app: &AppHandle,
    state: &Arc<AppState>,
    mat: &str,
    scheme: &str,
    cur_mode: &str,
    mat_changed: bool,
) {
    if let Some(wm) = app.get_webview_window("main") {
        if wm.is_visible().unwrap_or(false) {
            apply_window_material(&wm, mat, shaped_for_mode(mat, cur_mode), scheme);
        }
    }
    for lbl in ["settings", "detail", "insights"] {
        if let Some(w) = app.get_webview_window(lbl) {
            if !w.is_visible().unwrap_or(false) {
                continue;
            }
            apply_window_material(&w, mat, false, scheme);
        }
    }
    for (plbl, pmode) in DEBUG_PREVIEW_TARGETS {
        if let Some(wp) = app.get_webview_window(plbl) {
            if !wp.is_visible().unwrap_or(false) {
                continue;
            }
            apply_window_material(&wp, mat, shaped_for_mode(mat, pmode), scheme);
        }
    }
    if let Some(wt) = app.get_webview_window("toast") {
        if mat_changed {
            crate::clear_toast_backdrop(&wt);
            show_window_noactivate(&wt, false);
        } else if wt.is_visible().unwrap_or(false) {
            apply_window_material(&wt, mat, mat == "liquid_glass", scheme);
            if mat == "mica" {
                let mica_bg = resolve_mica_bg_css(state, resolve_is_light_theme(scheme));
                let _ = app.emit_to("toast", "mica-tint", &mica_bg);
            }
        }
    }
    if let Some(wmenu) = app.get_webview_window("menu") {
        if wmenu.is_visible().unwrap_or(false) {
            apply_window_material(&wmenu, mat, false, scheme);
        }
    }
}

pub(crate) fn set_window_rect_px(window: &WebviewWindow, px: i32, py: i32, pw: i32, ph: i32) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER,
        };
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
    let _ = (window, px, py, pw, ph);
}

pub(crate) fn set_window_size_px(window: &WebviewWindow, pw: i32, ph: i32) {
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
    let _ = (window, pw, ph);
}

pub(crate) fn set_window_rect_topmost_px(
    window: &WebviewWindow,
    px: i32,
    py: i32,
    pw: i32,
    ph: i32,
    topmost: bool,
) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE,
        };
        if let Ok(hwnd) = window.hwnd() {
            let z = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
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
    let _ = (window, px, py, pw, ph, topmost);
}

pub(crate) fn set_window_rect_logical(
    window: &WebviewWindow,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    scale: f64,
) {
    #[cfg(target_os = "windows")]
    {
        let px = (x * scale).round() as i32;
        let py = (y * scale).round() as i32;
        let pw = (w * scale).round().max(1.0) as i32;
        let ph = (h * scale).round().max(1.0) as i32;
        set_window_rect_px(window, px, py, pw, ph);
    }
    #[cfg(not(target_os = "windows"))]
    {
        use tauri::{LogicalPosition, Position};
        let _ = scale;
        let _ = window.set_size(Size::Logical(LogicalSize::new(w, h)));
        let _ = window.set_position(Position::Logical(LogicalPosition::new(x, y)));
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn set_window_topmost(window: &WebviewWindow, topmost: bool) {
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
pub(crate) fn set_window_topmost(window: &WebviewWindow, topmost: bool) {
    let _ = window.set_always_on_top(topmost);
}

#[cfg(target_os = "windows")]
pub(crate) fn set_toast_noactivate(window: &WebviewWindow) {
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
pub(crate) fn show_window_noactivate(window: &WebviewWindow, show: bool) {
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
pub(crate) fn show_window_noactivate(window: &WebviewWindow, show: bool) {
    if show {
        let _ = window.show();
    } else {
        let _ = window.hide();
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn is_foreground_fullscreen(app: &AppHandle) -> bool {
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
pub(crate) fn is_foreground_fullscreen(_app: &AppHandle) -> bool {
    false
}

pub(crate) fn compute_adjacent_window_pos(app: &AppHandle, sw: f64, sh: f64) -> Option<(f64, f64)> {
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

pub(crate) fn reveal_popup_window(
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
            let pw = (sw * scale).round().max(1.0) as i32;
            let ph = (target_h * scale).round().max(1.0) as i32;
            if let (Some(tx), Some(ty)) = (tx_opt, ty_opt) {
                let px = (tx * scale).round() as i32;
                let py = (ty * scale).round() as i32;
                set_window_rect_px(&win_clone, px, py, pw, ph);
            } else {
                set_window_size_px(&win_clone, pw, ph);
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

pub(crate) fn read_popup_style(app: &AppHandle) -> (String, String, bool) {
    let st = app.state::<Arc<AppState>>();
    let (mat, scheme) = st
        .config
        .lock()
        .map(|c| (c.window_material.clone(), c.color_scheme.clone()))
        .unwrap_or_else(|_| ("liquid_glass".to_string(), "system".to_string()));
    let topmost = !st.temp_unpinned.load(Ordering::Relaxed);
    (mat, scheme, topmost)
}

pub(crate) fn refresh_popup_window_geometry_and_style(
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

pub(crate) fn build_settings_window(app: &AppHandle, preview: bool) -> Result<WebviewWindow, String> {
    let sw = 468.0_f64;
    let sh = 468.0_f64;
    let pos_opt = if preview { None } else { compute_adjacent_window_pos(app, sw, sh) };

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

pub(crate) fn open_settings_window_inner(app: &AppHandle) -> Result<(), String> {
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

    build_settings_window(app, false)?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_settings_window(app: AppHandle) -> Result<(), String> {
    open_settings_window_inner(&app)
}

#[tauri::command]
pub(crate) fn reveal_settings_window(app: AppHandle, height: f64) -> Result<(), String> {
    let _ = height;
    reveal_popup_window(&app, "settings", 468.0, 468.0, 468.0, 468.0, true)
}

pub(crate) fn compute_centered_window_pos(app: &AppHandle, sw: f64, sh: f64) -> Option<(f64, f64)> {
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

pub(crate) fn compute_insights_size(app: &AppHandle) -> (f64, f64) {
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
        let max_w = (wa.size.width as f64 / scale * 0.94).max(1.0);
        let max_h = (wa.size.height as f64 / scale * 0.94).max(1.0);
        iw = iw.min(max_w);
        ih = ih.min(max_h);
    }
    (iw, ih)
}

fn build_insights_window(app: &AppHandle, pool: Option<&str>) -> Result<WebviewWindow, String> {
    let (iw, ih) = compute_insights_size(app);
    let pos_opt = compute_centered_window_pos(app, iw, ih);

    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        "insights",
        tauri::WebviewUrl::App("insights.html".into()),
    )
    .title("LiquidQuota · 用量洞察")
    .inner_size(iw, ih)
    .min_inner_size(iw.min(900.0), ih.min(680.0))
    .resizable(true)
    .decorations(false)
    .transparent(true)
    .always_on_top(true)
    .skip_taskbar(true)
    .shadow(false)
    .visible(false);

    // First load has no event listener yet. Only pass a validated pool key.
    if let Some(pool) = pool {
        builder = builder.initialization_script(format!(
            "window.__LQ_INITIAL_POOL__ = {};", serde_json::json!(pool)
        ));
    }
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

pub(crate) fn open_insights_window_inner(app: &AppHandle) -> Result<(), String> {
    show_insights(app, None)
}

fn show_insights(app: &AppHandle, pool: Option<&str>) -> Result<(), String> {
    if let Some(win) = app.get_webview_window("insights") {
        let is_vis = win.is_visible().unwrap_or(false);
        if !is_vis {
            let (iw, ih) = compute_insights_size(app);
            refresh_popup_window_geometry_and_style(app, &win, iw, ih, true);
            let _ = app.emit_to("insights", "window-reopen", ());
        } else {
            let _ = win.unminimize();
            let _ = win.show();
            let _ = win.set_focus();
        }
        if let Some(pool) = pool {
            let _ = app.emit_to("insights", "insights-select-pool", pool);
        }
        return Ok(());
    }

    build_insights_window(app, pool)?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_insights_window(app: AppHandle, pool: Option<String>) -> Result<(), String> {
    // 保持字面量以兼容 tests/ui-theme-and-detail.test.cjs 静态守卫（与 registry::is_valid_insights_pool 一致）
    let pool = pool.as_deref().filter(|id| {
        matches!(*id, "ag_gem" | "ag_cg" | "wb" | "codex" | "gem")
            && crate::providers::registry::is_valid_insights_pool(id)
    });
    show_insights(&app, pool)
}

#[tauri::command]
pub(crate) fn reveal_insights_window(app: AppHandle, height: Option<f64>) -> Result<(), String> {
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

#[cfg(all(test, target_os = "windows"))]
#[test]
#[ignore = "requires a Windows desktop and WebView2"]
fn detail_native_visibility_round_trip() {
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    let app = tauri::Builder::default().any_thread().build(context).unwrap();
    let code = app.run_return(|app, event| {
        if !matches!(event, tauri::RunEvent::Ready) {
            return;
        }
        let profile = std::env::temp_dir().join(format!("lq-test-webview-{}", std::process::id()));
        let win = tauri::WebviewWindowBuilder::new(
            app,
            "detail",
            tauri::WebviewUrl::App("detail.html".into()),
        )
        .data_directory(profile)
        .position(-16000.0, -16000.0)
        .inner_size(386.0, 320.0)
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .build()
        .unwrap();
        show_window_noactivate(&win, true);
        win.hide().unwrap();
        println!("Still visible after framework hide: {}", win.is_visible().unwrap());
        for _ in 0..10 {
            show_window_noactivate(&win, true);
            if !win.is_visible().unwrap() {
                app.exit(1);
                return;
            }
            hide_detail_popup(app).unwrap();
            if win.is_visible().unwrap() {
                app.exit(2);
                return;
            }
        }
        app.exit(0);
    });
    assert_eq!(code, 0, "native detail popup visibility did not switch");
}

// The detail popup uses SW_SHOWNOACTIVATE. Tao can still cache it as hidden,
// so WebviewWindow::hide alone may skip SW_HIDE. Pair the native calls on
// the GUI thread for every dismissal, including same-source toggles.
pub(crate) fn hide_detail_popup(app: &AppHandle) -> Result<(), String> {
    let Some(win) = app.get_webview_window("detail") else {
        return Ok(());
    };
    app.run_on_main_thread(move || {
        show_window_noactivate(&win, false);
        let _ = win.emit_to("detail", "window-hidden", ());
    })
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) fn hide_popup_window(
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
        return hide_detail_popup(&app);
    }
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.hide();
        let _ = app.emit_to(&label, "window-hidden", ());
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn open_external_url(url: String) -> Result<(), String> {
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
