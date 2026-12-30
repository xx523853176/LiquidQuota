//! 软件内更新检测与便携版原地自更新（仅替换程序本体，绝不触碰配置与历史数据）。
use crate::config;
use crate::util::now_unix_secs;
use crate::window_ops;
use crate::AppState;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

pub(crate) const REPO_SLUG: &str = "xx523853176/LiquidQuota";
const API_LATEST_URL: &str = "https://api.github.com/repos/xx523853176/LiquidQuota/releases/latest";
const WEB_LATEST_URL: &str = "https://github.com/xx523853176/LiquidQuota/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/xx523853176/LiquidQuota/releases/download/";
const MIN_EXE_BYTES: u64 = 1_000_000;
const MAX_EXE_BYTES: u64 = 150_000_000;
const MAX_NOTES_CHARS: usize = 600;

#[derive(Debug, Clone, Default)]
pub(crate) struct StartupUpdateFlags {
    pub post_update: bool,
    pub wait_pid: Option<u32>,
    pub reopen_insights: bool,
    pub reopen_settings: bool,
    pub start_hidden: bool,
}

impl StartupUpdateFlags {
    pub(crate) fn from_args(args: impl IntoIterator<Item = String>) -> Self {
        let mut flags = Self::default();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                "--post-update" => flags.post_update = true,
                "--reopen-insights" => flags.reopen_insights = true,
                "--reopen-settings" => flags.reopen_settings = true,
                "--start-hidden" => flags.start_hidden = true,
                "--wait-pid" => {
                    if let Some(val) = it.next() {
                        flags.wait_pid = val.trim().parse::<u32>().ok().filter(|&p| p > 0);
                    }
                }
                _ => {
                    if let Some(rest) = arg.strip_prefix("--wait-pid=") {
                        flags.wait_pid = rest.trim().parse::<u32>().ok().filter(|&p| p > 0);
                    }
                }
            }
        }
        flags
    }
}

pub(crate) fn handle_startup_housekeeping(flags: &StartupUpdateFlags) {
    #[cfg(windows)]
    if let Some(pid) = flags.wait_pid {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if !h.is_null() {
                let _ = WaitForSingleObject(h, 8000);
                let _ = CloseHandle(h);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    #[cfg(not(windows))]
    let _ = flags;

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let _ = fs::remove_file(dir.join("LiquidQuota.exe.old"));
            let _ = fs::remove_file(dir.join(".update_write_test.tmp"));
            let _ = fs::remove_dir_all(dir.join(".update_tmp"));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Semver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: bool,
}

pub(crate) fn parse_semver(raw: &str) -> Option<Semver> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if stripped.is_empty() {
        return None;
    }
    let no_build = stripped.split('+').next().unwrap_or(stripped);
    let (core, prerelease) = match no_build.split_once('-') {
        Some((c, pre)) if !pre.is_empty() => (c, true),
        Some((c, _)) => (c, false),
        None => (no_build, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Semver {
        major,
        minor,
        patch,
        prerelease,
    })
}

/// 严格判断候选版本是否为比当前版本更新的正式版（拒绝向正式版推送预发布版）。
pub(crate) fn is_newer_stable_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_semver(current), parse_semver(candidate)) else {
        return false;
    };
    if cand.prerelease {
        return false;
    }
    let cur_t = (cur.major, cur.minor, cur.patch);
    let cand_t = (cand.major, cand.minor, cand.patch);
    if cand_t > cur_t {
        true
    } else if cand_t == cur_t {
        cur.prerelease
    } else {
        false
    }
}

pub(crate) fn is_allowed_download_url(url: &str) -> bool {
    let trimmed = url.trim();
    if !trimmed.starts_with(DOWNLOAD_PREFIX) {
        return false;
    }
    if trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    trimmed.len() > DOWNLOAD_PREFIX.len()
}

pub(crate) fn parse_sha256_text(text: &str) -> Option<String> {
    for tok in text.split_whitespace() {
        let clean = tok.trim();
        if clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(clean.to_ascii_lowercase());
        }
    }
    None
}

pub(crate) fn is_dev_build_path(exe_path: &Path) -> bool {
    if cfg!(debug_assertions) {
        return true;
    }
    let norm = exe_path
        .to_string_lossy()
        .replace('/', "\\")
        .to_ascii_lowercase();
    norm.contains("\\target\\debug\\") || norm.contains("\\target\\release\\")
}

pub(crate) fn extract_exe_from_zip(zip_path: &Path, dest: &Path) -> Result<u64, String> {
    let file = File::open(zip_path).map_err(|e| format!("无法打开安装包: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("安装包已损坏或格式无效: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("读取安装包条目失败: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        if name.contains("..") || name.starts_with('/') {
            return Err("安装包包含非法路径".to_string());
        }
        let last_seg = name.rsplit('/').next().unwrap_or("");
        if !last_seg.eq_ignore_ascii_case("LiquidQuota.exe") {
            continue;
        }
        if entry.size() < MIN_EXE_BYTES || entry.size() > MAX_EXE_BYTES {
            return Err(format!("程序体积异常 ({} 字节)", entry.size()));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建临时目录失败: {e}"))?;
        }
        let mut out = File::create(dest).map_err(|e| format!("创建新程序文件失败: {e}"))?;
        let written = std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("解压新程序失败: {e}"))?;
        drop(out);
        if written < MIN_EXE_BYTES || written > MAX_EXE_BYTES {
            let _ = fs::remove_file(dest);
            return Err(format!("解压后程序体积异常 ({written} 字节)"));
        }
        let mut head = [0u8; 2];
        let mut check = File::open(dest).map_err(|e| format!("校验新程序失败: {e}"))?;
        check
            .read_exact(&mut head)
            .map_err(|e| format!("读取新程序头失败: {e}"))?;
        if &head != b"MZ" {
            let _ = fs::remove_file(dest);
            return Err("新程序头校验失败（非有效 Windows 可执行文件）".to_string());
        }
        return Ok(written);
    }

    Err("安装包中未找到 LiquidQuota.exe".to_string())
}

fn truncate_notes(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= MAX_NOTES_CHARS {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_NOTES_CHARS).collect();
        out.push('…');
        out
    }
}

#[derive(Debug, Clone, Serialize, Default)]
pub(crate) struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub effective_notify: bool,
    pub ignored: bool,
    pub snoozed: bool,
    pub can_auto_update: bool,
    pub cannot_update_reason: String,
    pub release_url: String,
    pub release_notes: String,
    pub published_at: String,
    pub zip_url: String,
    pub sha256_url: String,
    pub checked_at: f64,
    pub post_updated: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct UpdateProgressEvent {
    pub stage: String,
    pub percent: f64,
    pub downloaded: u64,
    pub total: u64,
    pub message: String,
}

pub(crate) struct UpdateState {
    pub last_check: Mutex<Option<UpdateCheckResult>>,
    pub etag: Mutex<Option<String>>,
    pub snoozed_version: Mutex<Option<String>>,
    pub downloading: AtomicBool,
    pub cancel_flag: Arc<AtomicBool>,
    pub post_updated: bool,
}

impl UpdateState {
    pub(crate) fn new(post_updated: bool) -> Self {
        Self {
            last_check: Mutex::new(None),
            etag: Mutex::new(None),
            snoozed_version: Mutex::new(None),
            downloading: AtomicBool::new(false),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            post_updated,
        }
    }
}

fn current_can_auto_update() -> (bool, String) {
    if !cfg!(windows) {
        return (false, "当前平台暂不支持一键原地更新，请前往发布页手动下载".to_string());
    }
    let Ok(exe) = std::env::current_exe() else {
        return (false, "无法定位当前程序路径".to_string());
    };
    if is_dev_build_path(&exe) {
        return (false, "当前为开发构建路径，请前往发布页手动下载".to_string());
    }
    (true, String::new())
}

fn norm_ver(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix('v')
        .or_else(|| t.strip_prefix('V'))
        .unwrap_or(t)
        .to_string()
}

fn build_result_with_prefs(
    mut res: UpdateCheckResult,
    ignored_ver: Option<&str>,
    snoozed_ver: Option<&str>,
    post_updated: bool,
) -> UpdateCheckResult {
    let latest_norm = res.latest_version.as_deref().map(norm_ver);
    let ignored = match (&latest_norm, ignored_ver) {
        (Some(l), Some(ig)) => !ig.trim().is_empty() && norm_ver(ig) == *l,
        _ => false,
    };
    let snoozed = match (&latest_norm, snoozed_ver) {
        (Some(l), Some(sn)) => !sn.trim().is_empty() && norm_ver(sn) == *l,
        _ => false,
    };
    let (can_auto, reason) = current_can_auto_update();
    res.current_version = env!("CARGO_PKG_VERSION").to_string();
    res.ignored = ignored;
    res.snoozed = snoozed;
    res.effective_notify = res.has_update && !ignored && !snoozed;
    res.can_auto_update = can_auto;
    res.cannot_update_reason = reason;
    res.post_updated = post_updated;
    res
}

fn sync_tray_update_item(app: &AppHandle, state: &Arc<AppState>, res: &UpdateCheckResult) {
    if let Ok(guard) = state.tray_update.lock() {
        if let Some(ref item) = *guard {
            let text = if res.effective_notify {
                if let Some(ref v) = res.latest_version {
                    format!("发现新版本 v{}", norm_ver(v))
                } else {
                    "检查更新...".to_string()
                }
            } else {
                "检查更新...".to_string()
            };
            let _ = item.set_text(text);
        }
    }
    let _ = app.emit("update-status-changed", res);
}

fn build_check_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("初始化网络客户端失败: {e}"))
}

fn build_download_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .use_rustls_tls()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("初始化下载客户端失败: {e}"))
}

async fn check_via_web_redirect() -> Result<UpdateCheckResult, String> {
    let client = reqwest::Client::builder()
        .use_rustls_tls()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("初始化降级客户端失败: {e}"))?;
    let resp = client
        .get(WEB_LATEST_URL)
        .header("User-Agent", format!("LiquidQuota/{}", env!("CARGO_PKG_VERSION")))
        .send()
        .await
        .map_err(|e| format!("访问发布页失败: {e}"))?;
    let loc = resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| format!("未获取到最新版本重定向 (HTTP {})", resp.status().as_u16()))?;
    let tag = loc
        .rsplit("/releases/tag/")
        .next()
        .map(|s| s.split(['?', '#']).next().unwrap_or(s).trim())
        .filter(|s| !s.is_empty() && !s.contains('/'))
        .ok_or_else(|| "无法从重定向地址解析版本号".to_string())?;
    let latest_norm = norm_ver(tag);
    let zip_url = format!("{DOWNLOAD_PREFIX}{tag}/LiquidQuota-{tag}-win64.zip");
    let sha256_url = format!("{zip_url}.sha256");
    let release_url = format!("https://github.com/{REPO_SLUG}/releases/tag/{tag}");
    let has_update = is_newer_stable_version(env!("CARGO_PKG_VERSION"), &latest_norm);

    Ok(UpdateCheckResult {
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        latest_version: Some(latest_norm),
        has_update,
        release_url,
        release_notes: String::new(),
        published_at: String::new(),
        zip_url,
        sha256_url,
        checked_at: now_unix_secs(),
        ..Default::default()
    })
}

pub(crate) async fn run_check_update(
    app: &AppHandle,
    state: &Arc<AppState>,
    manual: bool,
) -> UpdateCheckResult {
    let cur_ver = env!("CARGO_PKG_VERSION").to_string();
    let (ignored_ver, snoozed_ver, prev_res, prev_etag) = {
        let ig = state
            .config
            .lock()
            .ok()
            .and_then(|c| c.ignored_update_version.clone());
        let sn = state.update.snoozed_version.lock().ok().and_then(|g| g.clone());
        let pr = state.update.last_check.lock().ok().and_then(|g| g.clone());
        let et = state.update.etag.lock().ok().and_then(|g| g.clone());
        (ig, sn, pr, et)
    };

    let client = match build_check_client() {
        Ok(c) => c,
        Err(e) => {
            let mut r = prev_res.unwrap_or_default();
            r.error = if manual { Some(e) } else { None };
            r.checked_at = now_unix_secs();
            let out = build_result_with_prefs(r, ignored_ver.as_deref(), snoozed_ver.as_deref(), state.update.post_updated);
            return out;
        }
    };

    let mut req = client
        .get(API_LATEST_URL)
        .header("User-Agent", format!("LiquidQuota/{cur_ver}"))
        .header("Accept", "application/vnd.github+json");
    if let Some(ref etag) = prev_etag {
        if !etag.is_empty() && !manual {
            req = req.header("If-None-Match", etag);
        }
    }

    let api_outcome = match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            if status == 304 {
                if let Some(mut cached) = prev_res.clone() {
                    cached.checked_at = now_unix_secs();
                    cached.error = None;
                    let out = build_result_with_prefs(
                        cached,
                        ignored_ver.as_deref(),
                        snoozed_ver.as_deref(),
                        state.update.post_updated,
                    );
                    if let Ok(mut g) = state.update.last_check.lock() {
                        *g = Some(out.clone());
                    }
                    sync_tray_update_item(app, state, &out);
                    return out;
                }
                Err("未命中本地更新缓存".to_string())
            } else if status == 403 || status == 429 {
                check_via_web_redirect().await
            } else if status == 200 {
                let new_etag = resp
                    .headers()
                    .get(reqwest::header::ETAG)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                match resp.json::<serde_json::Value>().await {
                    Ok(val) => {
                        let tag = val
                            .get("tag_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let latest_norm = norm_ver(&tag);
                        let release_url = val
                            .get("html_url")
                            .and_then(|v| v.as_str())
                            .unwrap_or(WEB_LATEST_URL)
                            .to_string();
                        let release_notes = truncate_notes(
                            val.get("body").and_then(|v| v.as_str()).unwrap_or(""),
                        );
                        let published_at = val
                            .get("published_at")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();

                        let mut zip_url = String::new();
                        let mut sha256_url = String::new();
                        if let Some(assets) = val.get("assets").and_then(|v| v.as_array()) {
                            for a in assets {
                                let name = a
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_ascii_lowercase();
                                let dl = a
                                    .get("browser_download_url")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                if name.ends_with("-win64.zip") && zip_url.is_empty() {
                                    zip_url = dl;
                                } else if name.ends_with("-win64.zip.sha256")
                                    && sha256_url.is_empty()
                                {
                                    sha256_url = dl;
                                }
                            }
                        }
                        if zip_url.is_empty() && !tag.is_empty() {
                            zip_url = format!("{DOWNLOAD_PREFIX}{tag}/LiquidQuota-{tag}-win64.zip");
                        }
                        if sha256_url.is_empty() && !zip_url.is_empty() {
                            sha256_url = format!("{zip_url}.sha256");
                        }
                        if let Some(et) = new_etag {
                            if let Ok(mut g) = state.update.etag.lock() {
                                *g = Some(et);
                            }
                        }
                        let has_update = is_newer_stable_version(&cur_ver, &latest_norm);
                        Ok(UpdateCheckResult {
                            current_version: cur_ver,
                            latest_version: (!latest_norm.is_empty()).then_some(latest_norm),
                            has_update,
                            release_url,
                            release_notes,
                            published_at,
                            zip_url,
                            sha256_url,
                            checked_at: now_unix_secs(),
                            ..Default::default()
                        })
                    }
                    Err(e) => Err(format!("解析更新响应失败: {e}")),
                }
            } else {
                Err(format!("检查更新失败 (HTTP {status})"))
            }
        }
        Err(e) => Err(format!("检查更新网络异常: {e}")),
    };

    let out = match api_outcome {
        Ok(res) => build_result_with_prefs(
            res,
            ignored_ver.as_deref(),
            snoozed_ver.as_deref(),
            state.update.post_updated,
        ),
        Err(err_msg) => {
            let mut r = prev_res.unwrap_or_default();
            r.checked_at = now_unix_secs();
            r.error = if manual { Some(err_msg) } else { None };
            build_result_with_prefs(
                r,
                ignored_ver.as_deref(),
                snoozed_ver.as_deref(),
                state.update.post_updated,
            )
        }
    };

    if let Ok(mut g) = state.update.last_check.lock() {
        *g = Some(out.clone());
    }
    sync_tray_update_item(app, state, &out);
    out
}

fn emit_progress(app: &AppHandle, stage: &str, percent: f64, downloaded: u64, total: u64, message: &str) {
    let _ = app.emit(
        "update-progress",
        UpdateProgressEvent {
            stage: stage.to_string(),
            percent: percent.clamp(0.0, 100.0),
            downloaded,
            total,
            message: message.to_string(),
        },
    );
}

#[tauri::command]
pub(crate) fn get_update_status(state: tauri::State<'_, Arc<AppState>>) -> UpdateCheckResult {
    let ig = state
        .config
        .lock()
        .ok()
        .and_then(|c| c.ignored_update_version.clone());
    let sn = state.update.snoozed_version.lock().ok().and_then(|g| g.clone());
    let base = state
        .update
        .last_check
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_default();
    build_result_with_prefs(base, ig.as_deref(), sn.as_deref(), state.update.post_updated)
}

#[tauri::command]
pub(crate) async fn check_update(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    manual: Option<bool>,
) -> Result<UpdateCheckResult, String> {
    Ok(run_check_update(&app, &state, manual.unwrap_or(true)).await)
}

#[tauri::command]
pub(crate) fn ignore_update_version(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    version: String,
) -> Result<UpdateCheckResult, String> {
    let norm = norm_ver(&version);
    if norm.is_empty() {
        return Err("版本号不能为空".to_string());
    }
    if let Ok(mut cfg) = state.config.lock() {
        cfg.ignored_update_version = Some(norm);
        config::save_config(&state.data_dir, &cfg)?;
    }
    let res = get_update_status(state.clone());
    sync_tray_update_item(&app, &state, &res);
    Ok(res)
}

#[tauri::command]
pub(crate) fn snooze_update_version(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
    version: String,
) -> Result<UpdateCheckResult, String> {
    let norm = norm_ver(&version);
    if let Ok(mut g) = state.update.snoozed_version.lock() {
        *g = (!norm.is_empty()).then_some(norm);
    }
    let res = get_update_status(state.clone());
    sync_tray_update_item(&app, &state, &res);
    Ok(res)
}

#[tauri::command]
pub(crate) fn cancel_update_download(state: tauri::State<'_, Arc<AppState>>) {
    state.update.cancel_flag.store(true, Ordering::SeqCst);
}

#[tauri::command]
pub(crate) fn open_settings_update(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state
        .pending_settings_focus_update
        .store(true, Ordering::SeqCst);
    window_ops::open_settings_window_inner(&app)?;
    let _ = app.emit_to("settings", "settings-focus-update", ());
    Ok(())
}

#[tauri::command]
pub(crate) fn take_settings_focus_update(state: tauri::State<'_, Arc<AppState>>) -> bool {
    state
        .pending_settings_focus_update
        .swap(false, Ordering::SeqCst)
}

#[tauri::command]
pub(crate) async fn download_and_apply_update(
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if state
        .update
        .downloading
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err("正在下载更新，请稍候".to_string());
    }
    state.update.cancel_flag.store(false, Ordering::SeqCst);

    struct DownloadGuard(Arc<AppState>);
    impl Drop for DownloadGuard {
        fn drop(&mut self) {
            self.0.update.downloading.store(false, Ordering::SeqCst);
        }
    }
    let _guard = DownloadGuard(Arc::clone(&state));

    let (can_auto, reason) = current_can_auto_update();
    if !can_auto {
        return Err(reason);
    }

    let status = get_update_status(state.clone());
    if !status.has_update {
        return Err("当前已是最新版本".to_string());
    }
    if !is_allowed_download_url(&status.zip_url) || !is_allowed_download_url(&status.sha256_url) {
        return Err("下载地址未通过安全白名单校验".to_string());
    }

    let exe_path = std::env::current_exe().map_err(|e| format!("无法获取程序路径: {e}"))?;
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| "无法获取程序所在目录".to_string())?
        .to_path_buf();

    // 可写性预检
    let write_test = exe_dir.join(".update_write_test.tmp");
    fs::write(&write_test, b"ok")
        .map_err(|_| "当前目录不可写，请将程序移至用户目录或手动更新".to_string())?;
    let _ = fs::remove_file(&write_test);

    let tmp_dir = exe_dir.join(".update_tmp");
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let cleanup = || {
        let _ = fs::remove_dir_all(&tmp_dir);
    };

    emit_progress(&app, "prepare", 0.0, 0, 0, "正在校验文件签名信息…");
    let client = match build_download_client() {
        Ok(c) => c,
        Err(e) => {
            cleanup();
            return Err(e);
        }
    };

    let sha_resp = match client
        .get(&status.sha256_url)
        .header("User-Agent", format!("LiquidQuota/{}", env!("CARGO_PKG_VERSION")))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            cleanup();
            return Err(format!("获取校验文件失败 (HTTP {})", r.status().as_u16()));
        }
        Err(e) => {
            cleanup();
            return Err(format!("下载校验文件失败: {e}"));
        }
    };
    let sha_text = sha_resp.text().await.unwrap_or_default();
    let Some(expected_sha) = parse_sha256_text(&sha_text) else {
        cleanup();
        return Err("校验文件格式无效，已中止更新".to_string());
    };

    if state.update.cancel_flag.load(Ordering::SeqCst) {
        cleanup();
        emit_progress(&app, "cancelled", 0.0, 0, 0, "已取消下载");
        return Err("已取消下载".to_string());
    }

    let mut zip_resp = match client
        .get(&status.zip_url)
        .header("User-Agent", format!("LiquidQuota/{}", env!("CARGO_PKG_VERSION")))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            cleanup();
            return Err(format!("下载安装包失败 (HTTP {})", r.status().as_u16()));
        }
        Err(e) => {
            cleanup();
            return Err(format!("下载安装包失败: {e}"));
        }
    };

    let total = zip_resp.content_length().unwrap_or(0);
    let zip_path = tmp_dir.join("update.zip");
    let mut out_file = match File::create(&zip_path) {
        Ok(f) => f,
        Err(e) => {
            cleanup();
            return Err(format!("创建临时安装包失败: {e}"));
        }
    };

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut last_emit_pct: f64 = -1.0;

    emit_progress(&app, "downloading", 0.0, 0, total, "正在下载安装包…");
    loop {
        if state.update.cancel_flag.load(Ordering::SeqCst) {
            drop(out_file);
            cleanup();
            emit_progress(&app, "cancelled", 0.0, downloaded, total, "已取消下载");
            return Err("已取消下载".to_string());
        }
        match zip_resp.chunk().await {
            Ok(Some(chunk)) => {
                if let Err(e) = out_file.write_all(&chunk) {
                    drop(out_file);
                    cleanup();
                    return Err(format!("写入安装包失败: {e}"));
                }
                hasher.update(&chunk);
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                let pct = if total > 0 {
                    (downloaded as f64 / total as f64) * 100.0
                } else {
                    0.0
                };
                if total == 0 || pct - last_emit_pct >= 1.0 || downloaded == total {
                    last_emit_pct = pct;
                    emit_progress(&app, "downloading", pct, downloaded, total, "正在下载安装包…");
                }
            }
            Ok(None) => break,
            Err(e) => {
                drop(out_file);
                cleanup();
                return Err(format!("下载中断: {e}"));
            }
        }
    }
    let _ = out_file.flush();
    drop(out_file);

    emit_progress(&app, "verifying", 100.0, downloaded, total, "正在校验 SHA-256…");
    let digest = hasher.finalize();
    let actual_sha = format!("{digest:x}");
    if actual_sha != expected_sha {
        cleanup();
        return Err("安装包 SHA-256 校验不匹配，已删除损坏文件".to_string());
    }

    emit_progress(&app, "extracting", 100.0, downloaded, total, "正在解压新版本…");
    let new_exe = tmp_dir.join("LiquidQuota.exe.new");
    let new_exe_clone = new_exe.clone();
    let zip_path_clone = zip_path.clone();
    if let Err(e) =
        tauri::async_runtime::spawn_blocking(move || extract_exe_from_zip(&zip_path_clone, &new_exe_clone))
            .await
            .map_err(|e| format!("解压任务异常: {e}"))
            .and_then(|r| r)
    {
        cleanup();
        return Err(e);
    }

    emit_progress(&app, "applying", 100.0, downloaded, total, "正在替换并重启…");
    let old_exe = exe_dir.join("LiquidQuota.exe.old");
    let _ = fs::remove_file(&old_exe);
    if let Err(e) = fs::rename(&exe_path, &old_exe) {
        cleanup();
        return Err(format!("备份旧程序失败: {e}"));
    }
    if let Err(e) = fs::rename(&new_exe, &exe_path) {
        let _ = fs::rename(&old_exe, &exe_path);
        cleanup();
        return Err(format!("替换新程序失败，已回滚: {e}"));
    }

    let mut args = vec![
        "--post-update".to_string(),
        "--wait-pid".to_string(),
        std::process::id().to_string(),
    ];
    if state.hidden_in_tray.load(Ordering::SeqCst) {
        args.push("--start-hidden".to_string());
    }
    if app
        .get_webview_window("insights")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
    {
        args.push("--reopen-insights".to_string());
    }
    if app
        .get_webview_window("settings")
        .and_then(|w| w.is_visible().ok())
        .unwrap_or(false)
    {
        args.push("--reopen-settings".to_string());
    }

    let mut cmd = std::process::Command::new(&exe_path);
    cmd.args(&args).current_dir(&exe_dir);
    if let Err(e) = cmd.spawn() {
        let _ = fs::remove_file(&exe_path);
        let _ = fs::rename(&old_exe, &exe_path);
        cleanup();
        return Err(format!("启动新版本失败，已回滚: {e}"));
    }

    app.exit(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_prerelease_rules() {
        assert_eq!(
            parse_semver("v2.5.5"),
            Some(Semver {
                major: 2,
                minor: 5,
                patch: 5,
                prerelease: false
            })
        );
        assert!(parse_semver("2.6.0-beta.1").unwrap().prerelease);
        assert!(is_newer_stable_version("2.5.5", "v2.6.0"));
        assert!(is_newer_stable_version("2.5.5", "2.5.6"));
        assert!(!is_newer_stable_version("2.5.5", "2.5.5"));
        assert!(!is_newer_stable_version("2.5.5", "2.5.4"));
        assert!(!is_newer_stable_version("2.5.5", "2.6.0-beta.1"));
        assert!(is_newer_stable_version("2.6.0-beta.1", "2.6.0"));
    }

    #[test]
    fn download_url_allowlist_and_sha256_parser() {
        assert!(is_allowed_download_url(
            "https://github.com/xx523853176/LiquidQuota/releases/download/v2.6.0/LiquidQuota-v2.6.0-win64.zip"
        ));
        assert!(!is_allowed_download_url("https://evil.example/LiquidQuota.zip"));
        assert!(!is_allowed_download_url(
            "https://github.com/xx523853176/LiquidQuota/releases/download/../other.zip"
        ));
        let hex = "a".repeat(64);
        assert_eq!(
            parse_sha256_text(&format!("{}  LiquidQuota-v2.6.0-win64.zip\n", hex.to_uppercase())),
            Some(hex)
        );
        assert_eq!(parse_sha256_text("not-a-hash"), None);
    }

    #[test]
    fn extract_exe_validates_traversal_size_and_mz() {
        let dir = std::env::temp_dir().join(format!(
            "lq_updater_zip_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1) Valid zip containing LiquidQuota.exe with MZ header and >= 1MB size
        let good_zip = dir.join("good.zip");
        {
            let f = File::create(&good_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("LiquidQuota/LiquidQuota.exe", opts).unwrap();
            let mut payload = vec![0u8; 1_000_010];
            payload[0] = b'M';
            payload[1] = b'Z';
            zw.write_all(&payload).unwrap();
            zw.finish().unwrap();
        }
        let dest = dir.join("out.exe");
        assert_eq!(extract_exe_from_zip(&good_zip, &dest).unwrap(), 1_000_010);
        assert!(dest.is_file());

        // 2) Zip with path traversal rejected
        let bad_zip = dir.join("bad.zip");
        {
            let f = File::create(&bad_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("../LiquidQuota.exe", opts).unwrap();
            zw.write_all(b"MZ").unwrap();
            zw.finish().unwrap();
        }
        assert!(extract_exe_from_zip(&bad_zip, &dir.join("bad.exe")).is_err());

        // 3) Bad magic rejected
        let no_mz_zip = dir.join("nomz.zip");
        {
            let f = File::create(&no_mz_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("LiquidQuota.exe", opts).unwrap();
            zw.write_all(&vec![b'X'; 1_000_010]).unwrap();
            zw.finish().unwrap();
        }
        assert!(extract_exe_from_zip(&no_mz_zip, &dir.join("nomz.exe")).is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_flags_and_dev_path() {
        let f = StartupUpdateFlags::from_args([
            "LiquidQuota.exe".to_string(),
            "--post-update".to_string(),
            "--wait-pid".to_string(),
            "1234".to_string(),
            "--reopen-insights".to_string(),
            "--reopen-settings".to_string(),
            "--start-hidden".to_string(),
        ]);
        assert!(f.post_update);
        assert_eq!(f.wait_pid, Some(1234));
        assert!(f.reopen_insights);
        assert!(f.reopen_settings);
        assert!(f.start_hidden);

        #[cfg(not(debug_assertions))]
        assert!(is_dev_build_path(Path::new(
            r"D:\repo\src-tauri\target\release\LiquidQuota.exe"
        )));
    }
}
