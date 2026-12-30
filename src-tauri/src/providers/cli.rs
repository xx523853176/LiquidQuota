//! Generic read-only CLI runner & executable locator. No shell, interactive prompts, or platform-specific parsing.
use std::{
    collections::HashSet,
    env,
    io::BufReader,
    path::{Path, PathBuf},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    time::Duration,
};

pub(super) type Query<T> = Result<T, &'static str>;

const INVALID_CUSTOM_PATH: &str = "自定义 CLI 路径无效，请指向对应的 .exe 文件或所在目录";

fn expand_env_vars(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty() {
                if let Some(val) = lookup(var) {
                    out.push_str(&val);
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(var);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push('%');
            out.push_str(after);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn push_unique_abs_dir(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: PathBuf) {
    if !dir.is_absolute() {
        return;
    }
    let key = dir.to_string_lossy().to_ascii_lowercase();
    if seen.insert(key) {
        dirs.push(dir);
    }
}

fn default_candidate_dirs(
    local_app_data: Option<&Path>,
    app_data: Option<&Path>,
    user_profile: Option<&Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(lad) = local_app_data {
        dirs.push(lad.join("agy/bin"));
        dirs.push(lad.join("Programs/agy/bin"));
        dirs.push(lad.join("Microsoft/WinGet/Links"));
    }
    if let Some(ad) = app_data {
        dirs.push(ad.join("npm"));
    }
    if let Some(home) = user_profile {
        dirs.push(home.join("scoop/shims"));
        dirs.push(home.join(".local/bin"));
        dirs.push(home.join(".antigravity/bin"));
        dirs.push(home.join(".codex/bin"));
    }
    dirs
}

#[cfg(windows)]
fn read_registry_path(is_machine: bool) -> Option<String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ,
    };
    let (root, subkey): (HKEY, &str) = if is_machine {
        (
            HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment\0",
        )
    } else {
        (HKEY_CURRENT_USER, "Environment\0")
    };
    let subkey_w: Vec<u16> = subkey.encode_utf16().collect();
    let value_w: Vec<u16> = "Path\0".encode_utf16().collect();
    let mut hkey: HKEY = null_mut();
    unsafe {
        if RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return None;
        }
        let mut kind = 0u32;
        let mut size = 0u32;
        let q1 = RegQueryValueExW(
            hkey,
            value_w.as_ptr(),
            null_mut(),
            &mut kind,
            null_mut(),
            &mut size,
        );
        if q1 != 0 || size == 0 || (kind != REG_SZ && kind != REG_EXPAND_SZ) {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        let mut out_size = (buf.len() * 2) as u32;
        let q2 = RegQueryValueExW(
            hkey,
            value_w.as_ptr(),
            null_mut(),
            &mut kind,
            buf.as_mut_ptr() as *mut u8,
            &mut out_size,
        );
        RegCloseKey(hkey);
        if q2 != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn resolve_custom_path(name: &str, custom_path: &str) -> Result<PathBuf, &'static str> {
    let expected = format!("{name}.exe");
    let raw = PathBuf::from(custom_path.trim().trim_matches('"'));
    let candidate = if raw.is_dir() {
        raw.join(&expected)
    } else {
        raw
    };
    if candidate.is_file()
        && candidate
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(&expected))
    {
        Ok(candidate)
    } else {
        Err(INVALID_CUSTOM_PATH)
    }
}

fn executable(
    name: &str,
    custom_path: Option<&str>,
    extra_candidates: &[PathBuf],
) -> Result<PathBuf, &'static str> {
    // L1: Optional explicit user path (strict validation, never silently ignored).
    if let Some(custom) = custom_path.map(str::trim).filter(|s| !s.is_empty()) {
        return resolve_custom_path(name, custom);
    }

    let mut dirs = Vec::new();
    let mut seen = HashSet::new();

    // L2: Current process PATH + fresh Windows Registry User & Machine PATH.
    for p in env::split_paths(&env::var_os("PATH").unwrap_or_default()) {
        push_unique_abs_dir(&mut dirs, &mut seen, p);
    }
    #[cfg(windows)]
    for is_machine in [false, true] {
        if let Some(raw_path) = read_registry_path(is_machine) {
            let expanded = expand_env_vars(&raw_path, |k| env::var(k).ok());
            for p in env::split_paths(&expanded) {
                push_unique_abs_dir(&mut dirs, &mut seen, p);
            }
        }
    }

    // L3: Well-known official & package manager install directories.
    let lad = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let ad = env::var_os("APPDATA").map(PathBuf::from);
    let home = env::var_os("USERPROFILE").map(PathBuf::from);
    for dir in default_candidate_dirs(lad.as_deref(), ad.as_deref(), home.as_deref()) {
        push_unique_abs_dir(&mut dirs, &mut seen, dir);
    }

    let expected = format!("{name}.exe");
    for dir in dirs {
        let exe = dir.join(&expected);
        if exe.is_file() {
            return Ok(exe);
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
                    return Ok(path);
                }
            }
        }
    }

    // L4: Optional platform-supplied fallback executable paths.
    for exe in extra_candidates {
        if exe.is_file() {
            return Ok(exe.clone());
        }
    }
    Err("未找到官方 CLI")
}

pub(super) async fn query<T: Send + 'static>(
    name: &'static str,
    custom_path: Option<&str>,
    args: &[&str],
    extra_candidates: &[PathBuf],
    read: impl FnOnce(ChildStdin, BufReader<ChildStdout>) -> Query<T> + Send + 'static,
) -> Query<T> {
    let path = executable(name, custom_path, extra_candidates)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_path_validates_exe_and_dir_strictly() {
        let dir = std::env::temp_dir().join(format!("lq-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let agy_exe = dir.join("agy.exe");
        let bad_exe = dir.join("calc.exe");
        std::fs::write(&agy_exe, b"stub").unwrap();
        std::fs::write(&bad_exe, b"stub").unwrap();

        assert_eq!(
            executable("agy", Some(agy_exe.to_str().unwrap()), &[]).unwrap(),
            agy_exe
        );
        assert_eq!(
            executable("agy", Some(dir.to_str().unwrap()), &[]).unwrap(),
            agy_exe
        );
        assert_eq!(
            executable("agy", Some(bad_exe.to_str().unwrap()), &[]).unwrap_err(),
            INVALID_CUSTOM_PATH
        );
        assert_eq!(
            executable("agy", Some(dir.join("missing.exe").to_str().unwrap()), &[]).unwrap_err(),
            INVALID_CUSTOM_PATH
        );
        // Empty custom path falls through to auto-detection (no custom error).
        if let Err(err) = executable("agy", Some("   "), &[]) {
            assert_ne!(err, INVALID_CUSTOM_PATH);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expands_env_vars_and_includes_official_agy_dir() {
        let expanded = expand_env_vars("%LOCALAPPDATA%\\agy\\bin;%UNKNOWN%\\x", |k| {
            (k == "LOCALAPPDATA").then(|| "C:\\Users\\Demo\\AppData\\Local".to_string())
        });
        assert_eq!(
            expanded,
            "C:\\Users\\Demo\\AppData\\Local\\agy\\bin;%UNKNOWN%\\x"
        );
        let dirs = default_candidate_dirs(
            Some(Path::new("C:\\LAD")),
            Some(Path::new("C:\\AD")),
            Some(Path::new("C:\\HOME")),
        );
        assert!(dirs.contains(&PathBuf::from("C:\\LAD").join("agy/bin")));
        assert!(dirs.contains(&PathBuf::from("C:\\LAD").join("Programs/agy/bin")));
        assert!(dirs.contains(&PathBuf::from("C:\\LAD").join("Microsoft/WinGet/Links")));
        assert!(dirs.contains(&PathBuf::from("C:\\AD").join("npm")));
        assert!(dirs.contains(&PathBuf::from("C:\\HOME").join("scoop/shims")));
        assert!(dirs.contains(&PathBuf::from("C:\\HOME").join(".local/bin")));
    }
}
