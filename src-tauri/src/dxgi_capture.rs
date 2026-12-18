use std::sync::{Mutex, OnceLock};
use windows::core::{Interface, HRESULT};
use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_HUNG,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL,
    DXGI_ERROR_MODE_CHANGE_IN_PROGRESS, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
};

struct FrameGuard<'a> {
    dupl: &'a IDXGIOutputDuplication,
}

impl Drop for FrameGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = self.dupl.ReleaseFrame();
        }
    }
}

struct MappedGuard<'a> {
    context: &'a ID3D11DeviceContext,
    resource: &'a ID3D11Resource,
}

impl Drop for MappedGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            self.context.Unmap(self.resource, 0);
        }
    }
}

#[derive(Default)]
struct DxgiCapturer {
    device: Option<ID3D11Device>,
    context: Option<ID3D11DeviceContext>,
    duplication: Option<IDXGIOutputDuplication>,
    last_frame_tex: Option<ID3D11Texture2D>,
    last_frame_w: u32,
    last_frame_h: u32,
    last_frame_fmt: DXGI_FORMAT,
    staging_tex: Option<ID3D11Texture2D>,
    staging_w: u32,
    staging_h: u32,
    staging_fmt: DXGI_FORMAT,
    monitor_rect: RECT,
}

impl DxgiCapturer {
    fn reset(&mut self) {
        self.staging_tex = None;
        self.staging_w = 0;
        self.staging_h = 0;
        self.staging_fmt = DXGI_FORMAT::default();
        self.last_frame_tex = None;
        self.last_frame_w = 0;
        self.last_frame_h = 0;
        self.last_frame_fmt = DXGI_FORMAT::default();
        self.duplication = None;
        self.context = None;
        self.device = None;
        self.monitor_rect = RECT::default();
    }

    fn reset_duplication_only(&mut self) {
        self.staging_tex = None;
        self.staging_w = 0;
        self.staging_h = 0;
        self.staging_fmt = DXGI_FORMAT::default();
        self.last_frame_tex = None;
        self.last_frame_w = 0;
        self.last_frame_h = 0;
        self.last_frame_fmt = DXGI_FORMAT::default();
        self.duplication = None;
    }

    fn rect_contains(&self, sx: i32, sy: i32, sw: i32, sh: i32) -> bool {
        if self.duplication.is_none() {
            return false;
        }
        let r = self.monitor_rect;
        sx >= r.left && sy >= r.top && sx + sw <= r.right && sy + sh <= r.bottom
    }

    fn ensure_duplication_for(&mut self, sx: i32, sy: i32, sw: i32, sh: i32) -> bool {
        if self.rect_contains(sx, sy, sw, sh) {
            return true;
        }

        let Some((adapter, output1, mon_rect)) = find_matching_output(sx, sy, sw, sh) else {
            return false;
        };

        // 如果命中了同一显示器且已有 duplication，则无需重建
        if self.duplication.is_some()
            && self.monitor_rect.left == mon_rect.left
            && self.monitor_rect.top == mon_rect.top
            && self.monitor_rect.right == mon_rect.right
            && self.monitor_rect.bottom == mon_rect.bottom
        {
            return true;
        }

        self.reset();

        unsafe {
            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let dxgi_adapter: IDXGIAdapter = match adapter.cast() {
                Ok(a) => a,
                Err(_) => return false,
            };
            let mut device = None;
            let mut context = None;
            if D3D11CreateDevice(
                &dxgi_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .is_err()
            {
                return false;
            }
            let (Some(device), Some(context)) = (device, context) else {
                return false;
            };

            let Ok(dupl) = output1.DuplicateOutput(&device) else {
                return false;
            };

            self.device = Some(device);
            self.context = Some(context);
            self.duplication = Some(dupl);
            self.monitor_rect = mon_rect;
            true
        }
    }

    fn ensure_last_frame_tex(&mut self, desc: &D3D11_TEXTURE2D_DESC) -> Option<ID3D11Texture2D> {
        if let Some(ref tex) = self.last_frame_tex {
            if self.last_frame_w == desc.Width
                && self.last_frame_h == desc.Height
                && self.last_frame_fmt == desc.Format
            {
                return Some(tex.clone());
            }
        }
        let device = self.device.as_ref()?;
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut new_tex = None;
        unsafe {
            if device
                .CreateTexture2D(&tex_desc, None, Some(&mut new_tex))
                .is_err()
            {
                return None;
            }
        }
        if let Some(ref tex) = new_tex {
            self.last_frame_w = desc.Width;
            self.last_frame_h = desc.Height;
            self.last_frame_fmt = desc.Format;
            self.last_frame_tex = Some(tex.clone());
        }
        new_tex
    }

    fn ensure_staging_tex(
        &mut self,
        w: u32,
        h: u32,
        fmt: DXGI_FORMAT,
    ) -> Option<ID3D11Texture2D> {
        if let Some(ref tex) = self.staging_tex {
            if self.staging_w == w && self.staging_h == h && self.staging_fmt == fmt {
                return Some(tex.clone());
            }
        }
        let device = self.device.as_ref()?;
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut new_tex = None;
        unsafe {
            if device
                .CreateTexture2D(&tex_desc, None, Some(&mut new_tex))
                .is_err()
            {
                return None;
            }
        }
        if let Some(ref tex) = new_tex {
            self.staging_w = w;
            self.staging_h = h;
            self.staging_fmt = fmt;
            self.staging_tex = Some(tex.clone());
        }
        new_tex
    }

    fn handle_acquire_error(&mut self, code: HRESULT) {
        if code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == DXGI_ERROR_DEVICE_HUNG
        {
            self.reset();
        } else if code == DXGI_ERROR_ACCESS_LOST
            || code == E_ACCESSDENIED
            || code == DXGI_ERROR_SESSION_DISCONNECTED
            || code == DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
            || code == DXGI_ERROR_INVALID_CALL
        {
            self.reset_duplication_only();
        } else {
            self.reset_duplication_only();
        }
    }

    fn capture_region_rgba(
        &mut self,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        dw: i32,
        dh: i32,
        halftone: bool,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if sw <= 4 || sh <= 4 {
            return None;
        }
        let dw_u = dw.max(8) as u32;
        let dh_u = dh.max(8) as u32;

        if !self.ensure_duplication_for(sx, sy, sw, sh) {
            return None;
        }

        let dupl = self.duplication.clone()?;
        let context = self.context.clone()?;

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_res = None;
        let acq_res = unsafe { dupl.AcquireNextFrame(0, &mut frame_info, &mut desktop_res) };

        match acq_res {
            Ok(()) => {
                let _guard = FrameGuard { dupl: &dupl };
                if !self.copy_desktop_resource_to_cache(&context, desktop_res) {
                    return None;
                }
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                if self.last_frame_tex.is_none() {
                    let mut first_res = None;
                    let retry = unsafe { dupl.AcquireNextFrame(16, &mut frame_info, &mut first_res) };
                    match retry {
                        Ok(()) => {
                            let _guard = FrameGuard { dupl: &dupl };
                            if !self.copy_desktop_resource_to_cache(&context, first_res) {
                                return None;
                            }
                        }
                        Err(re) => {
                            if re.code() != DXGI_ERROR_WAIT_TIMEOUT {
                                self.handle_acquire_error(re.code());
                            }
                            return None;
                        }
                    }
                }
            }
            Err(e) => {
                self.handle_acquire_error(e.code());
                return None;
            }
        }

        let last_tex = self.last_frame_tex.clone()?;
        let tex_w = self.last_frame_w;
        let tex_h = self.last_frame_h;
        let tex_fmt = self.last_frame_fmt;
        if tex_fmt != DXGI_FORMAT_B8G8R8A8_UNORM || tex_w == 0 || tex_h == 0 {
            return None;
        }

        let mon = self.monitor_rect;
        let clip_x0 = sx.max(mon.left);
        let clip_y0 = sy.max(mon.top);
        let clip_x1 = (sx + sw).min(mon.right);
        let clip_y1 = (sy + sh).min(mon.bottom);
        if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
            return None;
        }

        let local_x = (clip_x0 - mon.left) as u32;
        let local_y = (clip_y0 - mon.top) as u32;
        if local_x >= tex_w || local_y >= tex_h {
            return None;
        }
        let copy_w = ((clip_x1 - clip_x0) as u32).min(tex_w - local_x);
        let copy_h = ((clip_y1 - clip_y0) as u32).min(tex_h - local_y);
        if copy_w <= 4 || copy_h <= 4 {
            return None;
        }

        let staging = self.ensure_staging_tex(copy_w, copy_h, tex_fmt)?;
        let src_box = D3D11_BOX {
            left: local_x,
            top: local_y,
            front: 0,
            right: local_x + copy_w,
            bottom: local_y + copy_h,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, &last_tex, 0, Some(&src_box));
        }

        let staging_res: ID3D11Resource = staging.cast().ok()?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            if context
                .Map(&staging_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
        }
        let _map_guard = MappedGuard {
            context: &context,
            resource: &staging_res,
        };

        if mapped.pData.is_null() || (mapped.RowPitch as usize) < (copy_w as usize) * 4 {
            return None;
        }

        let rgba = convert_bgra_to_rgba_scaled(
            mapped.pData as *const u8,
            mapped.RowPitch as usize,
            copy_w,
            copy_h,
            dw_u,
            dh_u,
            halftone,
        );
        Some((dw_u, dh_u, rgba))
    }

    fn copy_desktop_resource_to_cache(
        &mut self,
        context: &ID3D11DeviceContext,
        desktop_res: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
    ) -> bool {
        let Some(res) = desktop_res else {
            return false;
        };
        let Ok(frame_tex) = res.cast::<ID3D11Texture2D>() else {
            return false;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            frame_tex.GetDesc(&mut desc);
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width == 0 || desc.Height == 0 {
            return false;
        }
        let Some(cache_tex) = self.ensure_last_frame_tex(&desc) else {
            return false;
        };
        unsafe {
            context.CopyResource(&cache_tex, &frame_tex);
        }
        true
    }
}

fn find_matching_output(
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
) -> Option<(IDXGIAdapter1, IDXGIOutput1, RECT)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let req_r = sx + sw;
        let req_b = sy + sh;
        let mut best: Option<(i64, IDXGIAdapter1, IDXGIOutput1, RECT)> = None;

        let mut adapter_idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            adapter_idx += 1;
            let mut output_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                output_idx += 1;
                let Ok(desc) = output.GetDesc() else {
                    continue;
                };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY
                    && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED
                {
                    continue;
                }
                let mon = desc.DesktopCoordinates;
                let ix0 = sx.max(mon.left);
                let iy0 = sy.max(mon.top);
                let ix1 = req_r.min(mon.right);
                let iy1 = req_b.min(mon.bottom);
                if ix1 <= ix0 || iy1 <= iy0 {
                    continue;
                }
                let area = (ix1 - ix0) as i64 * (iy1 - iy0) as i64;
                let replace = match best {
                    Some((cur_area, _, _, _)) => area > cur_area,
                    None => true,
                };
                if replace {
                    if let Ok(output1) = output.cast::<IDXGIOutput1>() {
                        best = Some((area, adapter.clone(), output1, mon));
                    }
                }
            }
        }
        best.map(|(_, a, o, r)| (a, o, r))
    }
}

fn convert_bgra_to_rgba_scaled(
    src_ptr: *const u8,
    row_pitch: usize,
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    halftone: bool,
) -> Vec<u8> {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = vec![0u8; dw * dh * 4];
    let total_src_bytes = row_pitch * sh;
    let src = unsafe { core::slice::from_raw_parts(src_ptr, total_src_bytes) };

    if dw == sw && dh == sh {
        for y in 0..dh {
            let s_row = &src[y * row_pitch..y * row_pitch + sw * 4];
            let d_row = &mut out[y * dw * 4..(y + 1) * dw * 4];
            for (sp, dp) in s_row.chunks_exact(4).zip(d_row.chunks_exact_mut(4)) {
                dp[0] = sp[2];
                dp[1] = sp[1];
                dp[2] = sp[0];
                dp[3] = 255;
            }
        }
        return out;
    }

    if !halftone {
        let mut x_map = Vec::with_capacity(dw);
        for dx in 0..dw {
            let sx = ((dx * sw) / dw).min(sw - 1) * 4;
            x_map.push(sx);
        }
        for dy in 0..dh {
            let sy = ((dy * sh) / dh).min(sh - 1);
            let s_row = &src[sy * row_pitch..];
            let d_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
            for (dx, &sx_off) in x_map.iter().enumerate() {
                let d_off = dx * 4;
                d_row[d_off] = s_row[sx_off + 2];
                d_row[d_off + 1] = s_row[sx_off + 1];
                d_row[d_off + 2] = s_row[sx_off];
                d_row[d_off + 3] = 255;
            }
        }
        return out;
    }

    // 双线性采样降屏（用于 capture_backdrop 高质量缩屏）
    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;
    let mut x_samples = Vec::with_capacity(dw);
    for dx in 0..dw {
        let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (sw - 1) as f32);
        let x0 = fx.floor() as usize;
        let x1 = (x0 + 1).min(sw - 1);
        let tx = fx - x0 as f32;
        x_samples.push((x0 * 4, x1 * 4, tx));
    }

    for dy in 0..dh {
        let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        let row0 = &src[y0 * row_pitch..];
        let row1 = &src[y1 * row_pitch..];
        let d_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        let wy0 = 1.0 - ty;
        let wy1 = ty;

        for (dx, &(x0, x1, tx)) in x_samples.iter().enumerate() {
            let wx0 = 1.0 - tx;
            let wx1 = tx;
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let r = row0[x0 + 2] as f32 * w00
                + row0[x1 + 2] as f32 * w10
                + row1[x0 + 2] as f32 * w01
                + row1[x1 + 2] as f32 * w11;
            let g = row0[x0 + 1] as f32 * w00
                + row0[x1 + 1] as f32 * w10
                + row1[x0 + 1] as f32 * w01
                + row1[x1 + 1] as f32 * w11;
            let b = row0[x0] as f32 * w00
                + row0[x1] as f32 * w10
                + row1[x0] as f32 * w01
                + row1[x1] as f32 * w11;

            let d_off = dx * 4;
            d_row[d_off] = r.round().clamp(0.0, 255.0) as u8;
            d_row[d_off + 1] = g.round().clamp(0.0, 255.0) as u8;
            d_row[d_off + 2] = b.round().clamp(0.0, 255.0) as u8;
            d_row[d_off + 3] = 255;
        }
    }
    out
}

static DXGI_CAPTURER: OnceLock<Mutex<DxgiCapturer>> = OnceLock::new();

pub fn capture_region_rgba(
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    dw: i32,
    dh: i32,
    halftone: bool,
    skip_if_cursor_inside: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    if skip_if_cursor_inside {
        use windows_sys::Win32::Foundation::POINT;
        use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

        let mut pt = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut pt) } != 0 {
            if pt.x >= sx - 32 && pt.x <= sx + sw + 32 && pt.y >= sy - 32 && pt.y <= sy + sh + 32
            {
                return None;
            }
        }
    }

    let lock = DXGI_CAPTURER.get_or_init(|| Mutex::new(DxgiCapturer::default()));
    let mut guard = lock.lock().ok()?;
    guard.capture_region_rgba(sx, sy, sw, sh, dw, dh, halftone)
}

#[derive(Default)]
struct DxgiDirtyWatcher {
    device: Option<ID3D11Device>,
    duplication: Option<IDXGIOutputDuplication>,
    monitor_rect: RECT,
    has_seen_frame: bool,
    move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    dirty_buf: Vec<RECT>,
}

impl DxgiDirtyWatcher {
    fn reset(&mut self) {
        self.duplication = None;
        self.device = None;
        self.monitor_rect = RECT::default();
        self.has_seen_frame = false;
    }

    fn reset_duplication_only(&mut self) {
        self.duplication = None;
        self.has_seen_frame = false;
    }

    fn ensure_duplication_for(&mut self, sx: i32, sy: i32, sw: i32, sh: i32) -> bool {
        let Some((adapter, output1, mon_rect)) = find_matching_output(sx, sy, sw, sh) else {
            return false;
        };
        if self.duplication.is_some()
            && self.monitor_rect.left == mon_rect.left
            && self.monitor_rect.top == mon_rect.top
            && self.monitor_rect.right == mon_rect.right
            && self.monitor_rect.bottom == mon_rect.bottom
        {
            return true;
        }
        self.reset();

        unsafe {
            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];
            let dxgi_adapter: IDXGIAdapter = match adapter.cast() {
                Ok(a) => a,
                Err(_) => return false,
            };
            let mut device = None;
            if D3D11CreateDevice(
                &dxgi_adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .is_err()
            {
                return false;
            }
            let Some(device) = device else {
                return false;
            };
            let Ok(dupl) = output1.DuplicateOutput(&device) else {
                return false;
            };
            self.device = Some(device);
            self.duplication = Some(dupl);
            self.monitor_rect = mon_rect;
            self.has_seen_frame = false;
            true
        }
    }

    fn rect_overlaps_any(r: &RECT, local_rects: &[(i32, i32, i32, i32)]) -> bool {
        local_rects
            .iter()
            .any(|&(wl, wt, wr, wb)| r.left < wr && r.right > wl && r.top < wb && r.bottom > wt)
    }

    fn wait_overlap(
        &mut self,
        timeout_ms: u32,
        win_rects: &[(i32, i32, i32, i32)],
    ) -> Option<bool> {
        if win_rects.is_empty() {
            return Some(false);
        }
        let mut ux0 = i32::MAX;
        let mut uy0 = i32::MAX;
        let mut ux1 = i32::MIN;
        let mut uy1 = i32::MIN;
        for &(l, t, r, b) in win_rects {
            ux0 = ux0.min(l);
            uy0 = uy0.min(t);
            ux1 = ux1.max(r);
            uy1 = uy1.max(b);
        }
        let uw = (ux1 - ux0).max(1);
        let uh = (uy1 - uy0).max(1);
        if !self.ensure_duplication_for(ux0, uy0, uw, uh) {
            return None;
        }

        let dupl = self.duplication.clone()?;
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_res = None;
        let acq_res =
            unsafe { dupl.AcquireNextFrame(timeout_ms, &mut frame_info, &mut desktop_res) };
        drop(desktop_res);

        match acq_res {
            Ok(()) => {
                let _guard = FrameGuard { dupl: &dupl };
                if frame_info.LastPresentTime == 0 && frame_info.AccumulatedFrames == 0 {
                    return Some(false);
                }

                let meta_bytes = frame_info.TotalMetadataBufferSize as usize;
                if meta_bytes == 0 {
                    if !self.has_seen_frame {
                        self.has_seen_frame = true;
                        return Some(false);
                    }
                    return Some(true);
                }
                self.has_seen_frame = true;

                let mon = self.monitor_rect;
                const REFRACT_PAD: i32 = 24;
                let local_rects: Vec<(i32, i32, i32, i32)> = win_rects
                    .iter()
                    .map(|&(l, t, r, b)| {
                        (
                            l - mon.left - REFRACT_PAD,
                            t - mon.top - REFRACT_PAD,
                            r - mon.left + REFRACT_PAD,
                            b - mon.top + REFRACT_PAD,
                        )
                    })
                    .collect();

                let move_elem_sz = core::mem::size_of::<DXGI_OUTDUPL_MOVE_RECT>().max(1);
                let move_cap = (meta_bytes / move_elem_sz).saturating_add(4);
                if self.move_buf.len() < move_cap {
                    self.move_buf.resize(
                        move_cap,
                        DXGI_OUTDUPL_MOVE_RECT {
                            SourcePoint: windows::Win32::Foundation::POINT { x: 0, y: 0 },
                            DestinationRect: RECT::default(),
                        },
                    );
                }
                let mut move_req_bytes: u32 = 0;
                let move_buf_bytes = (self.move_buf.len() * move_elem_sz) as u32;
                let move_ok = unsafe {
                    dupl.GetFrameMoveRects(
                        move_buf_bytes,
                        self.move_buf.as_mut_ptr(),
                        &mut move_req_bytes,
                    )
                };
                if move_ok.is_ok() && move_req_bytes > 0 {
                    let count = (move_req_bytes as usize / move_elem_sz).min(self.move_buf.len());
                    for mv in &self.move_buf[..count] {
                        if Self::rect_overlaps_any(&mv.DestinationRect, &local_rects) {
                            return Some(true);
                        }
                    }
                }

                let dirty_elem_sz = core::mem::size_of::<RECT>().max(1);
                let dirty_cap = (meta_bytes / dirty_elem_sz).saturating_add(4);
                if self.dirty_buf.len() < dirty_cap {
                    self.dirty_buf.resize(dirty_cap, RECT::default());
                }
                let mut dirty_req_bytes: u32 = 0;
                let dirty_buf_bytes = (self.dirty_buf.len() * dirty_elem_sz) as u32;
                let dirty_ok = unsafe {
                    dupl.GetFrameDirtyRects(
                        dirty_buf_bytes,
                        self.dirty_buf.as_mut_ptr(),
                        &mut dirty_req_bytes,
                    )
                };
                if dirty_ok.is_ok() && dirty_req_bytes > 0 {
                    let count = (dirty_req_bytes as usize / dirty_elem_sz).min(self.dirty_buf.len());
                    for r in &self.dirty_buf[..count] {
                        if Self::rect_overlaps_any(r, &local_rects) {
                            return Some(true);
                        }
                    }
                    return Some(false);
                }

                Some(move_req_bytes == 0)
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Some(false),
            Err(e) => {
                let code = e.code();
                if code == DXGI_ERROR_DEVICE_REMOVED
                    || code == DXGI_ERROR_DEVICE_RESET
                    || code == DXGI_ERROR_DEVICE_HUNG
                {
                    self.reset();
                } else {
                    self.reset_duplication_only();
                }
                Some(true)
            }
        }
    }
}

static DXGI_DIRTY_WATCHER: OnceLock<Mutex<DxgiDirtyWatcher>> = OnceLock::new();

pub fn wait_desktop_dirty_overlap(
    timeout_ms: u32,
    win_rects: &[(i32, i32, i32, i32)],
) -> Option<bool> {
    let lock = DXGI_DIRTY_WATCHER.get_or_init(|| Mutex::new(DxgiDirtyWatcher::default()));
    let mut guard = lock.lock().ok()?;
    guard.wait_overlap(timeout_ms, win_rects)
}
