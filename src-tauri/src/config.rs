use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

/// 解析运行时数据目录：
/// 1. 若 exe 同目录已存在 config.json 或任意 *_session.json，直接使用 exe 目录（便携模式）
/// 2. 否则若 exe 位于 target\debug 或 target\release 下，使用项目根目录下的 data 目录
/// 3. 否则（正式发布版）直接使用 exe 目录
pub fn resolve_data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    if has_existing_user_files(&exe_dir) {
        return exe_dir;
    }

    let normalized = exe_dir.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if normalized.contains("\\target\\debug") || normalized.contains("\\target\\release") {
        let mut cur: Option<&Path> = Some(&exe_dir);
        while let Some(dir) = cur {
            if dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.eq_ignore_ascii_case("target"))
                .unwrap_or(false)
            {
                if let Some(target_parent) = dir.parent() {
                    let project_root = if target_parent
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.eq_ignore_ascii_case("src-tauri"))
                        .unwrap_or(false)
                    {
                        target_parent.parent().unwrap_or(target_parent)
                    } else {
                        target_parent
                    };
                    let data_dir = project_root.join("data");
                    let _ = fs::create_dir_all(&data_dir);
                    return data_dir;
                }
            }
            cur = dir.parent();
        }
    }

    exe_dir
}

fn has_existing_user_files(dir: &Path) -> bool {
    if dir.join("config.json").is_file() {
        return true;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.ends_with("_session.json") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let json = serde_json::to_string_pretty(value).map_err(|e| format!("serialize json failed: {e}"))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data.json");
    let tmp_name = format!(".{file_name}.{}.tmp", std::process::id());
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, json.as_bytes()).map_err(|e| format!("write tmp failed: {e}"))?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("rename tmp failed: {e}"));
    }
    Ok(())
}

pub fn normalize_sparkline_window(w: &str) -> &'static str {
    match w {
        "24h" | "7d" | "weekly" => "weekly",
        _ => "5h",
    }
}

fn default_window_material() -> String {
    "liquid_glass".to_string()
}

fn default_color_scheme() -> String {
    "system".to_string()
}

fn default_currency() -> String {
    "USD".to_string()
}

fn default_currency_mode() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

fn default_qwen_region() -> String {
    "beijing".to_string()
}

pub fn default_source_currencies() -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    m.insert("ag_gem".to_string(), "USD".to_string());
    m.insert("ag_cg".to_string(), "USD".to_string());
    m.insert("gem".to_string(), "USD".to_string());
    m.insert("wb".to_string(), "CNY".to_string());
    m
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub full_height: Option<f64>,
    pub refresh_seconds: i64,
    pub studio_usage_interval_min: u64,
    pub alpha_pct: u32,
    pub theme: String,
    #[serde(default = "default_window_material")]
    pub window_material: String,
    #[serde(default = "default_color_scheme")]
    pub color_scheme: String,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default = "default_currency_mode")]
    pub currency_mode: String,
    #[serde(default = "default_source_currencies")]
    pub source_currencies: std::collections::HashMap<String, String>,
    pub keep_warm: bool,
    pub locked: bool,
    pub always_on_top: bool,
    pub auto_start: bool,
    pub last_mode: String,
    pub show_gemini: bool,
    pub show_ag_gemini: bool,
    pub show_ag_cg: bool,
    pub show_studio: bool,
    pub show_codex: bool,
    pub prefer_agy_cli: bool,
    #[serde(default)]
    pub agy_cli_path: String,
    #[serde(default)]
    pub codex_cli_path: String,
    pub show_workbuddy: bool,
    #[serde(default)]
    pub gemini_sync_enabled: bool,
    #[serde(default)]
    pub gemini_model_aliases: HashMap<String, String>,
    #[serde(default = "default_qwen_region")]
    pub qwen_pricing_region: String,
    pub sparkline_window: String,
    pub bubble_enabled: bool,
    pub bubble_on_change: bool,
    pub bubble_on_warn: bool,
    pub bubble_on_countdown: bool,
    pub bubble_on_reset: bool,
    pub bubble_on_idle: bool,
    pub screenshot_hotkey: String,
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
    #[serde(default)]
    pub ignored_update_version: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            full_height: None,
            refresh_seconds: -1,
            studio_usage_interval_min: 5,
            alpha_pct: 92,
            theme: "charcoal".to_string(),
            window_material: default_window_material(),
            color_scheme: default_color_scheme(),
            currency: default_currency(),
            currency_mode: default_currency_mode(),
            source_currencies: default_source_currencies(),
            keep_warm: true,
            locked: false,
            always_on_top: true,
            auto_start: false,
            last_mode: "full".to_string(),
            show_gemini: true,
            show_ag_gemini: true,
            show_ag_cg: true,
            show_studio: false,
            show_codex: false,
            prefer_agy_cli: false,
            agy_cli_path: String::new(),
            codex_cli_path: String::new(),
            show_workbuddy: false,
            gemini_sync_enabled: false,
            gemini_model_aliases: HashMap::new(),
            qwen_pricing_region: default_qwen_region(),
            sparkline_window: "5h".to_string(),
            bubble_enabled: true,
            bubble_on_change: true,
            bubble_on_warn: true,
            bubble_on_countdown: true,
            bubble_on_reset: true,
            bubble_on_idle: true,
            screenshot_hotkey: "Ctrl+Shift+S".to_string(),
            auto_check_update: true,
            ignored_update_version: None,
            extra: Map::new(),
        }
    }
}

pub fn load_config(data_dir: &Path) -> AppConfig {
    let path = data_dir.join("config.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    let Ok(raw_val) = serde_json::from_str::<Value>(&text) else {
        return AppConfig::default();
    };
    let mut cfg: AppConfig = serde_json::from_value(raw_val.clone()).unwrap_or_default();

    // 兼容旧版 refresh_minutes 配置项
    if raw_val.get("refresh_seconds").is_none() {
        if let Some(old_m) = raw_val.get("refresh_minutes").and_then(|v| v.as_i64()) {
            cfg.refresh_seconds = if old_m <= 0 {
                0
            } else if old_m > 20 {
                1200
            } else {
                old_m * 60
            };
        }
    }
    if cfg.refresh_seconds < 0 {
        cfg.refresh_seconds = -1;
    } else if cfg.refresh_seconds > 0 {
        cfg.refresh_seconds = cfg.refresh_seconds.clamp(60, 3600);
    }
    cfg.alpha_pct = cfg.alpha_pct.clamp(30, 100);
    if let Some(fh) = cfg.full_height {
        cfg.full_height = Some(fh.clamp(220.0, crate::MAX_FULL_H));
    }
    if cfg.theme.is_empty() {
        cfg.theme = "charcoal".to_string();
    }
    if !matches!(
        cfg.window_material.as_str(),
        "liquid_glass" | "acrylic" | "mica" | "blur"
    ) {
        cfg.window_material = default_window_material();
    }
    if !matches!(cfg.color_scheme.as_str(), "system" | "dark" | "light") {
        cfg.color_scheme = default_color_scheme();
    }
    if cfg.screenshot_hotkey.trim().is_empty() {
        cfg.screenshot_hotkey = "Ctrl+Shift+S".to_string();
    }
    if !matches!(
        cfg.last_mode.as_str(),
        "full" | "notch" | "dock-left" | "dock-right"
    ) {
        cfg.last_mode = "full".to_string();
    }
    cfg.sparkline_window = normalize_sparkline_window(&cfg.sparkline_window).to_string();
    cfg
}

pub fn save_config(data_dir: &Path, cfg: &AppConfig) -> Result<(), String> {
    atomic_write_json(&data_dir.join("config.json"), cfg)
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(target_os = "windows")]
pub fn set_windows_autostart(enabled: bool) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_WRITE, REG_SZ,
    };

    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let val_name = to_wide_null("LiquidQuota");
    let legacy_val_name = to_wide_null("GeminiQuotaMonitor");

    unsafe {
        let mut hkey: HKEY = core::ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey);
        if rc != ERROR_SUCCESS {
            return Err(format!("打开开机自启注册表失败 (win32={rc})"));
        }

        // 清理旧版注册表键，避免与 LiquidQuota 重复自启
        let _ = RegDeleteValueW(hkey, legacy_val_name.as_ptr());

        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取当前程序路径失败: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide_null(&quoted);
            let bytes = core::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * core::mem::size_of::<u16>(),
            );
            let wr = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            );
            if wr == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("写入开机自启注册表失败 (win32={wr})"))
            }
        } else {
            let dr = RegDeleteValueW(hkey, val_name.as_ptr());
            if dr == ERROR_SUCCESS || dr == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("删除开机自启注册表失败 (win32={dr})"))
            }
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_windows_autostart(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "windows")]
fn query_run_key_exists(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegQueryValueExW, REG_SZ};
    let val_name = to_wide_null(name);
    let mut val_type: u32 = 0;
    let mut buf_bytes: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            core::ptr::null_mut(),
            &mut val_type,
            core::ptr::null_mut(),
            &mut buf_bytes,
        )
    };
    rc == ERROR_SUCCESS && val_type == REG_SZ && buf_bytes > 2
}

#[cfg(target_os = "windows")]
pub fn is_windows_autostart_enabled() -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };

    let subkey = to_wide_null("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

    unsafe {
        let mut hkey: HKEY = core::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != ERROR_SUCCESS
        {
            return false;
        }
        let has_new = query_run_key_exists(hkey, "LiquidQuota");
        let has_legacy = query_run_key_exists(hkey, "GeminiQuotaMonitor");
        let _ = RegCloseKey(hkey);
        if has_legacy && !has_new {
            let _ = set_windows_autostart(true);
            return true;
        }
        has_new || has_legacy
    }
}

#[cfg(not(target_os = "windows"))]
pub fn is_windows_autostart_enabled() -> bool {
    false
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AgyCache {
    pub ok: bool,
    #[serde(rename = "gemCurPct")]
    pub gem_cur_pct: Option<f64>,
    #[serde(rename = "gemCurRawPct")]
    pub gem_cur_raw_pct: Option<f64>,
    #[serde(rename = "gemCurRemPct")]
    pub gem_cur_rem_pct: Option<f64>,
    #[serde(rename = "gemCurExhausted")]
    pub gem_cur_exhausted: bool,
    #[serde(rename = "gemCurReset")]
    pub gem_cur_reset: String,
    #[serde(rename = "gemCurResetTs")]
    pub gem_cur_reset_ts: Option<f64>,
    #[serde(rename = "gemWkPct")]
    pub gem_wk_pct: Option<f64>,
    #[serde(rename = "gemWkRawPct")]
    pub gem_wk_raw_pct: Option<f64>,
    #[serde(rename = "gemWkRemPct")]
    pub gem_wk_rem_pct: Option<f64>,
    #[serde(rename = "gemWkExhausted")]
    pub gem_wk_exhausted: bool,
    #[serde(rename = "gemWkReset")]
    pub gem_wk_reset: String,
    #[serde(rename = "gemWkResetTs")]
    pub gem_wk_reset_ts: Option<f64>,
    #[serde(rename = "cgCurPct")]
    pub cg_cur_pct: Option<f64>,
    #[serde(rename = "cgCurRawPct")]
    pub cg_cur_raw_pct: Option<f64>,
    #[serde(rename = "cgCurRemPct")]
    pub cg_cur_rem_pct: Option<f64>,
    #[serde(rename = "cgCurExhausted")]
    pub cg_cur_exhausted: bool,
    #[serde(rename = "cgCurReset")]
    pub cg_cur_reset: String,
    #[serde(rename = "cgCurResetTs")]
    pub cg_cur_reset_ts: Option<f64>,
    #[serde(rename = "cgWkPct")]
    pub cg_wk_pct: Option<f64>,
    #[serde(rename = "cgWkRawPct")]
    pub cg_wk_raw_pct: Option<f64>,
    #[serde(rename = "cgWkRemPct")]
    pub cg_wk_rem_pct: Option<f64>,
    #[serde(rename = "cgWkExhausted")]
    pub cg_wk_exhausted: bool,
    #[serde(rename = "cgWkReset")]
    pub cg_wk_reset: String,
    #[serde(rename = "cgWkResetTs")]
    pub cg_wk_reset_ts: Option<f64>,
    pub elapsed: f64,
    pub mode: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
    pub plan: String,
    #[serde(rename = "gemModels")]
    pub gem_models: Vec<Value>,
    #[serde(rename = "cgModels")]
    pub cg_models: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StudioCache {
    pub ok: bool,
    pub tier: String,
    #[serde(rename = "peakPct")]
    pub peak_pct: Option<f64>,
    #[serde(rename = "peakExhausted")]
    pub peak_exhausted: bool,
    #[serde(rename = "peakMetric")]
    pub peak_metric: String,
    #[serde(rename = "topUsage")]
    pub top_usage: Vec<Value>,
    #[serde(rename = "availModels")]
    pub avail_models: Vec<Value>,
    #[serde(rename = "lockedModels")]
    pub locked_models: Vec<Value>,
    #[serde(rename = "availCount")]
    pub avail_count: usize,
    #[serde(rename = "lockedCount")]
    pub locked_count: usize,
    pub elapsed: f64,
    pub mode: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct QuotaCache {
    #[serde(rename = "currentPct")]
    pub current_pct: Option<f64>,
    #[serde(rename = "currentRawPct")]
    pub current_raw_pct: Option<f64>,
    #[serde(rename = "currentExhausted")]
    pub current_exhausted: bool,
    #[serde(rename = "currentReset")]
    pub current_reset: String,
    #[serde(rename = "currentResetTs")]
    pub current_reset_ts: Option<f64>,
    #[serde(rename = "currentRemaining")]
    pub current_remaining: String,
    #[serde(rename = "weeklyPct")]
    pub weekly_pct: Option<f64>,
    #[serde(rename = "weeklyRawPct")]
    pub weekly_raw_pct: Option<f64>,
    #[serde(rename = "weeklyExhausted")]
    pub weekly_exhausted: bool,
    #[serde(rename = "weeklyReset")]
    pub weekly_reset: String,
    #[serde(rename = "weeklyResetTs")]
    pub weekly_reset_ts: Option<f64>,
    #[serde(rename = "weeklyRemaining")]
    pub weekly_remaining: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
    pub elapsed: f64,
    pub mode: String,
    #[serde(rename = "planName")]
    pub plan_name: String,
    // Gemini 网页的订阅徽标独立于 Antigravity 资料与 AI Studio 的 API 层级。
    #[serde(rename = "geminiPlan")]
    pub gemini_plan: Option<String>,
    #[serde(rename = "geminiModels")]
    pub gemini_models: Option<Value>,
    #[serde(rename = "geminiModelsUpdatedAt")]
    pub gemini_models_updated_at: f64,
    pub agy: AgyCache,
    pub studio: StudioCache,
    pub codex: crate::providers::codex::CodexCache,
}

pub fn load_quota_cache(data_dir: &Path) -> QuotaCache {
    let path = data_dir.join("quota_cache.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return QuotaCache::default();
    };
    serde_json::from_str::<QuotaCache>(&text).unwrap_or_default()
}

pub fn save_quota_cache(data_dir: &Path, cache: &QuotaCache) -> Result<(), String> {
    atomic_write_json(&data_dir.join("quota_cache.json"), cache)
}

pub fn load_quota_history(data_dir: &Path) -> std::collections::HashMap<String, Vec<[f64; 2]>> {
    let path = data_dir.join("quota_history.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return std::collections::HashMap::new();
    };
    let Ok(mut map) =
        serde_json::from_str::<std::collections::HashMap<String, Vec<[f64; 2]>>>(&text)
    else {
        return std::collections::HashMap::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let cutoff = now - 604_800.0;
    for pts in map.values_mut() {
        pts.retain(|pt| pt[0].is_finite() && pt[1].is_finite() && pt[0] >= cutoff);
    }
    const LEGACY_TO_WEEKLY: [(&str, &str); 5] = [
        ("gem", "gem_weekly"),
        ("ag_gem", "ag_gem_weekly"),
        ("ag_cg", "ag_cg_weekly"),
        ("studio", "studio_weekly"),
        ("peak", "peak_weekly"),
    ];
    for (legacy_k, weekly_k) in LEGACY_TO_WEEKLY {
        if let Some(legacy_pts) = map.remove(legacy_k) {
            if !legacy_pts.is_empty() {
                map.entry(weekly_k.to_string()).or_default().extend(legacy_pts);
            }
        }
    }
    for pts in map.values_mut() {
        pts.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
        let mut deduped: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
        for pt in pts.drain(..) {
            if let Some(last) = deduped.last_mut() {
                if (pt[0] - last[0]).abs() < 5.0 {
                    *last = pt;
                    continue;
                }
            }
            deduped.push(pt);
        }
        *pts = deduped;
    }
    map.retain(|_, v| !v.is_empty());
    map
}

pub fn save_quota_history(
    data_dir: &Path,
    history: &std::collections::HashMap<String, Vec<[f64; 2]>>,
) -> Result<(), String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let cutoff = now - 604_800.0;
    let mut pruned = std::collections::HashMap::with_capacity(history.len());
    for (k, pts) in history {
        let kept: Vec<[f64; 2]> = pts
            .iter()
            .copied()
            .filter(|pt| pt[0].is_finite() && pt[1].is_finite() && pt[0] >= cutoff)
            .collect();
        if !kept.is_empty() {
            pruned.insert(k.clone(), kept);
        }
    }
    atomic_write_json(&data_dir.join("quota_history.json"), &pruned)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SourceView {
    pub id: String,
    pub name: String,
    pub short: String,
    pub css_var: String,
    pub cur_label: String,
    pub wk_label: String,
    pub cur: Option<f64>,
    pub cur_exhausted: bool,
    pub cur_reset: String,
    pub cur_reset_ts: Option<f64>,
    pub wk: Option<f64>,
    pub wk_exhausted: bool,
    pub wk_reset: String,
    pub wk_reset_ts: Option<f64>,
    pub exhausted: bool,
    pub has_weekly: bool,
    pub has_data: bool,
    pub has_session: bool,
    pub status_hint: String,
    pub mode: String,
    pub status: String,
    pub stale: bool,
    pub error: String,
    pub updated_at: f64,
    pub history: Vec<[f64; 2]>,
    pub last_delta: String,
    pub active_pace: [Option<serde_json::Value>;2],
    pub cycle_starts: [Option<f64>;2],
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ChannelStates {
    pub gemini: String,
    pub agy: String,
    pub studio: String,
    pub gemini_err: String,
    pub agy_err: String,
    pub studio_err: String,
    pub codex: String,
    pub codex_err: String,
    pub agy_cli_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct QuotaSnapshot {
    pub status: String,
    pub status_label: String,
    pub data_dir: String,
    pub updated_at: f64,
    pub peak: Option<f64>,
    pub peak_exhausted: bool,
    pub peak_source_id: String,
    pub peak_source_short: String,
    pub peak_history: Vec<[f64; 2]>,
    pub peak_last_delta: String,
    pub sparkline_window: String,
    pub server_now: f64,
    pub plan_badge: String,
    pub sources: Vec<SourceView>,
    pub flash_ids: Vec<String>,
    pub message: String,
    pub channels: ChannelStates,
}
