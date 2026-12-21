#[cfg(target_os = "windows")]
use crate::dxgi_capture;
#[cfg(target_os = "windows")]
use crate::shaped_for_mode;
use crate::AppState;
#[cfg(target_os = "windows")]
use std::sync::atomic::Ordering;
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::time::Duration;
#[cfg(target_os = "windows")]
use tauri::AppHandle;
#[cfg(target_os = "windows")]
use tauri::Manager;
use tauri::{ipc::Response, WebviewWindow};

#[cfg(target_os = "windows")]
struct TakingShotGuard(Arc<AppState>);

#[cfg(target_os = "windows")]
impl Drop for TakingShotGuard {
    fn drop(&mut self) {
        self.0.taking_screenshot.store(false, Ordering::SeqCst);
    }
}

#[cfg(target_os = "windows")]
pub(crate) fn sample_active_mica_rgb(
    window: &WebviewWindow,
    state: &Arc<AppState>,
    is_light: bool,
) {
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
pub(crate) async fn capture_backdrop(window: WebviewWindow, force: Option<bool>) -> Response {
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
pub(crate) async fn capture_monitor_snapshot(window: WebviewWindow) -> Response {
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
pub(crate) async fn take_screenshot(
    app: tauri::AppHandle,
    window: WebviewWindow,
) -> Result<String, String> {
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
