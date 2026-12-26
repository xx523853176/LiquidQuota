//! Read-only CLI queries. No shell, interactive prompts, or logging of account payloads.
use super::google_web::{agy_cache_from_rows, now_unix_secs, parse_any_ts};
use crate::config::{AgyCache, AppConfig};
use serde_json::{json, Value};
use std::{
    env,
    io::{BufReader, Read},
    path::PathBuf,
    process::{ChildStdin, ChildStdout, Command, Stdio},
    time::Duration,
};

pub(super) type Query<T> = Result<T, &'static str>;

fn executable(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(home) = env::var_os("USERPROFILE").map(PathBuf::from) {
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".antigravity/bin"));
        dirs.push(home.join(".codex/bin"));
    }
    for dir in dirs {
        let exe = dir.join(format!("{name}.exe"));
        if exe.is_file() {
            return Some(exe);
        }
        if name == "codex" && dir.join("codex.cmd").is_file() {
            let npm = dir.join("node_modules/@openai/codex");
            let arch = env::consts::ARCH;
            let nested = npm.join(format!(
                "node_modules/@openai/codex-win32-{}",
                if arch == "aarch64" { "arm64" } else { "x64" }
            ));
            for base in [nested, npm] {
                let path = base.join(format!("vendor/{arch}-pc-windows-msvc/codex/codex.exe"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    #[cfg(windows)]
    if name == "codex" {
        return desktop_codex();
    }
    None
}

// The Microsoft Store edition bundles its CLI outside the desktop shell's PATH.
#[cfg(windows)]
fn desktop_codex() -> Option<PathBuf> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::Packaging::Appx::{
        GetPackagePathByFullName, GetPackagesByPackageFamily,
    };
    let family: Vec<_> = "OpenAI.Codex_2p2nqsd0c76g0\0".encode_utf16().collect();
    let (mut count, mut len) = (0, 0);
    // SAFETY: query the required sizes first, then keep the UTF-16 buffer alive
    // for the entire lifetime of the name pointers returned by Windows.
    unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            null_mut(),
            &mut len,
            null_mut(),
        );
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![null_mut(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut len,
            buf.as_mut_ptr(),
        ) != 0
        {
            return None;
        }
        for name in names.into_iter().take(count as usize) {
            let mut size = 0;
            GetPackagePathByFullName(name, &mut size, null_mut());
            if size == 0 {
                continue;
            }
            let mut path = vec![0u16; size as usize];
            if GetPackagePathByFullName(name, &mut size, path.as_mut_ptr()) == 0 {
                let root = PathBuf::from(String::from_utf16_lossy(&path[..size as usize - 1]));
                let exe = root.join("app/resources/codex.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

pub(super) async fn query<T: Send + 'static>(
    name: &'static str,
    args: &[&str],
    read: impl FnOnce(ChildStdin, BufReader<ChildStdout>) -> Query<T> + Send + 'static,
) -> Query<T> {
    let path = executable(name).ok_or("未找到官方 CLI")?;
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "无法启动官方 CLI")?;
    let stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let worker = tokio::task::spawn_blocking(move || read(stdin, BufReader::new(stdout)));
    let result = tokio::time::timeout(Duration::from_secs(12), worker).await;
    // app-server normally exits at EOF. A hung client must never block the refresh queue.
    if let Ok(None) = child.try_wait() {
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let _ = child.kill();
    let _ = child.wait();
    result
        .map_err(|_| "官方 CLI 查询超时")?
        .map_err(|_| "官方 CLI 读取失败")?
}

fn agy_summary(data: &Value, cfg: &AppConfig) -> Option<AgyCache> {
    if data["status"] != "SUCCESS" || data["command"]["name"] != "usage" {
        return None;
    }
    let mut rows = Vec::new();
    for group in data.pointer("/command/data/groups")?.as_array()? {
        for bucket in group["buckets"].as_array()? {
            let Some(id) = bucket["id"].as_str() else {
                continue;
            };
            if !matches!(id, "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly")
                || bucket["disabled"] == true
            {
                continue;
            }
            let Some(rem) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            if !(0.0..=1.0).contains(&rem) {
                return None;
            }
            let reset = parse_any_ts(&bucket["reset_time"]).filter(|&t| t > 0.0);
            // Normalize into the existing quota row format for identical precision and thresholds.
            rows.push(json!([id, null, null, rem, null, reset]));
        }
    }
    let mut a = agy_cache_from_rows(&Value::Array(rows))?;
    if (cfg.show_ag_gemini && (a.gem_cur_pct.is_none() || a.gem_wk_pct.is_none()))
        || (cfg.show_ag_cg && (a.cg_cur_pct.is_none() || a.cg_wk_pct.is_none()))
    {
        return None;
    }
    a.mode = "cli".into();
    a.updated_at = now_unix_secs();
    Some(a)
}

pub(super) async fn agy(cfg: &AppConfig, prev: &AgyCache) -> Query<AgyCache> {
    let data = query("agy", &["usage", "--json"], |stdin, stdout| {
        drop(stdin);
        serde_json::from_reader(stdout.take(1024 * 1024))
            .map_err(|_| "CLI 未返回用量，请检查版本和登录状态")
    })
    .await?;
    let mut a = agy_summary(&data, cfg).ok_or("CLI 额度不完整或账号不支持")?;
    a.plan.clone_from(&prev.plan);
    a.gem_models.clone_from(&prev.gem_models);
    a.cg_models.clone_from(&prev.cg_models);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_requires_enabled_pools_and_handles_empty_or_missing_windows() {
        let mut cfg = AppConfig::default();
        cfg.show_ag_cg = false;
        let data = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[
            {"id":"gemini-5h","remaining_fraction":0,"reset_time":"2027-01-01T00:00:00Z"},
            {"id":"gemini-weekly","remaining_fraction":0.75},
            {"id":"3p-5h","remaining_amount":10}
        ]}]}}});
        let a = agy_summary(&data, &cfg).unwrap();
        assert!(a.gem_cur_exhausted && a.gem_cur_reset_ts.is_some());
        assert_eq!(a.gem_wk_pct, Some(25.0));
        assert!(a.gem_wk_reset_ts.is_none());
        cfg.show_ag_cg = true;
        assert!(agy_summary(&data, &cfg).is_none());
        assert!(agy_summary(&json!({"status":"ERROR"}), &cfg).is_none());
    }
}
