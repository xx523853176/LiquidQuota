//! Clear only LiquidQuota's saved web logins. Never sign out a system browser or CLI.
use crate::{current_snapshot, providers::workbuddy, AppState, RefreshGuard};
use std::{
    fs, io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{AppHandle, Emitter, WebviewWindow};

const SESSIONS: &[&str] = &[
    "api_session.json",
    "gemini_session.json",
    "agy_session.json",
    "aistudio_session.json",
    workbuddy::SESSION_FILE,
];
const PROFILES: &[&str] = &["browser_profile", "wb_browser_profile"];

// Refuse links and Windows junctions, including at intermediate path components.
fn clear_entry(root: &Path, relative: &str, directory: bool) -> io::Result<()> {
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        #[cfg(windows)]
        let linked = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes() & 0x400 != 0
        };
        #[cfg(not(windows))]
        let linked = meta.is_symlink();
        if linked {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn clear_web_sessions(root: &Path) -> Result<(), String> {
    let mut failed = Vec::new();
    let mut clear = |name: &str, directory| {
        if clear_entry(root, name, directory).is_err() {
            failed.push(name.to_owned());
        }
    };
    for name in SESSIONS {
        clear(name, false);
    }
    // Only the embedded login profiles. Preserve History, Bookmarks, preferences,
    // app databases, billing snapshots, quota curves and all unrelated files.
    for profile in PROFILES {
        for db in ["Network/Cookies", "Cookies", "Login Data", "Login Data For Account"] {
            for suffix in ["", "-journal", "-wal", "-shm"] {
                clear(&format!("{profile}/Default/{db}{suffix}"), false);
            }
        }
        for dir in ["Local Storage", "Session Storage", "IndexedDB"] {
            clear(&format!("{profile}/Default/{dir}"), true);
        }
    }
    if let Some(first) = failed.first() {
        return Err(format!("有 {} 项未清除（{}），请关闭登录窗口并检查文件权限后重试。", failed.len(), first));
    }
    Ok(())
}

fn reserve(flag: &AtomicBool) -> Result<RefreshGuard<'_>, String> {
    flag.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .map(|_| RefreshGuard(flag))
        .map_err(|_| "正在登录或同步，请等待完成后重试。".into())
}

#[tauri::command]
pub(crate) async fn forget_web_logins(
    window: WebviewWindow,
    app: AppHandle,
    state: tauri::State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if window.label() != "settings" {
        return Err("仅可从偏好设置清除登录记忆。".into());
    }
    let state = Arc::clone(&*state);
    tauri::async_runtime::spawn_blocking(move || {
        let _google = reserve(&state.login_watching)?;
        let _wb = reserve(&state.wb_login_watching)?;
        let _billing = state.wb_refresh_lock.try_lock().map_err(|_| "正在同步积分，请稍后重试。")?;
        let refresh = reserve(&state.refreshing)?;
        state.gemini_sync_epoch.fetch_add(1, Ordering::SeqCst);
        state.gemini_sync_cancel.notify_waiters();
        crate::clear_debug_mock_state(&app, &state);
        let result = clear_web_sessions(&state.data_dir);
        for pool in ["ag_gem", "ag_cg", "gem", "wb"] {
            crate::quota_log::forecast::boundary(&state.data_dir, pool, crate::providers::google_web::now_unix_secs());
        }
        let agy_cli = state.cache.lock().map(|c| c.agy.mode == "cli").unwrap_or(false);
        let cfg = state.config.lock().map(|c| c.clone()).unwrap_or_default();
        let mut live = false;
        if let Ok(mut ch) = state.last_channels.lock() {
            ch.gemini = "需登录".into();
            ch.gemini_err.clear();
            ch.studio = "需登录".into();
            ch.studio_err.clear();
            if !cfg.prefer_agy_cli || !agy_cli {
                ch.agy = "需登录".into();
                ch.agy_err.clear();
            }
            live = (cfg.show_codex && ch.codex == "已直连") ||
                ((cfg.show_ag_cg || cfg.show_ag_gemini) && ch.agy == "已直连");
        }
        if let Ok(mut status) = state.last_status.lock() {
            *status = if live {
                ("live".into(), "API LIVE".into(), String::new())
            } else {
                let message = result.as_ref().err().map(String::as_str).unwrap_or("网页登录已清除");
                ("need_login".into(), "NEED LOGIN".into(), message.into())
            };
        }
        if let Ok(mut wb) = state.wb_billing.lock() {
            wb.logged_in = false;
            wb.error = None;
            let _ = app.emit("wb-billing-updated", &*wb);
        }
        drop(refresh);
        let _ = app.emit("quota-updated", current_snapshot(&state, Vec::new()));
        result
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forget_is_scoped_and_repeatable() {
        let root = std::env::temp_dir().join(format!("lq-auth-{}-{}", std::process::id(), crate::api_client::now_unix_secs()));
        fs::create_dir(&root).unwrap();
        for name in SESSIONS { fs::write(root.join(name), "{}").unwrap(); }
        for profile in PROFILES {
            let p = root.join(profile).join("Default");
            fs::create_dir_all(p.join("Network")).unwrap();
            fs::create_dir_all(p.join("Local Storage")).unwrap();
            fs::write(p.join("Network/Cookies"), "cookie").unwrap();
            fs::write(p.join("Local Storage/token"), "dummy").unwrap();
            fs::write(p.join("History"), "keep").unwrap();
        }
        let keep = [
            "config.json", "turns.db", "quota_cache.json", "quota_history.json",
            "unknown_session.json", "auth.json",
        ];
        for name in keep { fs::write(root.join(name), "keep").unwrap(); }
        fs::write(root.join("wb_billing.json"), r#"{"logged_in":true,"remaining":85}"#).unwrap();
        assert!(crate::cdp::has_login_cookies(&root));
        clear_web_sessions(&root).unwrap();
        assert!(!crate::cdp::has_login_cookies(&root));
        clear_web_sessions(&root).unwrap();
        for name in SESSIONS { assert!(!root.join(name).exists()); }
        for profile in PROFILES {
            let p = root.join(profile).join("Default");
            assert!(!p.join("Network/Cookies").exists() && !p.join("Local Storage/token").exists());
            assert!(p.join("History").is_file());
        }
        for name in keep { assert_eq!(fs::read_to_string(root.join(name)).unwrap(), "keep"); }
        let billing = workbuddy::load_cached_billing(&root);
        assert!(!billing.logged_in);
        assert_eq!(billing.remaining, 85.0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unrelated_data_at_session_path_is_preserved() {
        let root = std::env::temp_dir().join(format!("lq-login-type-{}", std::process::id()));
        let unexpected = root.join("api_session.json");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&unexpected).unwrap();
        fs::write(unexpected.join("keep"), "data").unwrap();
        assert!(clear_web_sessions(&root).is_err());
        assert_eq!(fs::read_to_string(unexpected.join("keep")).unwrap(), "data");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn busy_session_cannot_be_cleared() {
        let flag = AtomicBool::new(false);
        let first = reserve(&flag).unwrap();
        assert!(reserve(&flag).is_err());
        drop(first);
        assert!(reserve(&flag).is_ok());
    }
}
