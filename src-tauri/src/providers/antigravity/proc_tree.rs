use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ActiveCommandProc {
    pub exe_name: String,
    pub is_build_tool: bool,
    pub created_unix_secs: Option<f64>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProcInfo {
    pub pid: u32,
    pub ppid: u32,
    pub exe_lower: String,
    pub created_unix_secs: Option<f64>,
}

fn strip_exe(exe_lower: &str) -> &str {
    exe_lower.strip_suffix(".exe").unwrap_or(exe_lower)
}

fn is_host_root(exe_lower: &str) -> bool {
    exe_lower == "antigravity.exe"
        || exe_lower == "language_server_windows_x64.exe"
        || exe_lower.starts_with("language_server")
}

fn is_ignored_proc(exe_lower: &str) -> bool {
    if is_host_root(exe_lower) {
        return true;
    }
    matches!(
        strip_exe(exe_lower),
        "conhost"
            | "openconsole"
            | "windowsterminal"
            | "wt"
            | "code"
            | "crashpad_handler"
            | "electron"
            | "chrome"
            | "msedge"
            | "msedgewebview2"
            | "webview2"
            | "liquidquota"
            | "dllhost"
            | "runtimebroker"
            | "smartscreen"
    )
}

fn is_shell_proc(exe_lower: &str) -> bool {
    matches!(
        strip_exe(exe_lower),
        "powershell" | "pwsh" | "cmd" | "bash" | "sh" | "zsh" | "wsl"
    )
}

pub(crate) fn is_bare_shell_name(name: &str) -> bool {
    is_shell_proc(&name.to_ascii_lowercase())
}

/// 阻断穿透黑名单：遇到这些语言服务器/后台工具进程立即跳过且绝不遍历其子树
fn is_blocked_subtree_proc(exe_lower: &str) -> bool {
    matches!(
        strip_exe(exe_lower),
        "rust-analyzer"
            | "rust-analyzer-proc-macro-srv"
            | "ra-multiplex"
            | "gopls"
            | "clangd"
            | "pylance"
            | "pyright"
            | "pyright-langserver"
            | "tsserver"
            | "typescript-language-server"
            | "eslint"
            | "prettier"
            | "jdtls"
            | "omnisharp"
            | "csharp-ls"
            | "vtsls"
            | "svelte-language-server"
            | "vue-language-server"
    )
}

/// 返回构建/工具白名单优先级：3=顶层构建器，2=编译器/运行时/常用工具，0=非白名单
fn build_tool_rank(exe_lower: &str) -> u8 {
    match strip_exe(exe_lower) {
        "cargo" | "npm" | "pnpm" | "yarn" | "bun" | "deno" | "pytest" | "msbuild" | "gradle"
        | "mvn" | "go" | "dotnet" | "cmake" | "ninja" | "make" | "docker" | "kubectl"
        | "playwright" | "vitest" | "jest" => 3,
        "rustc" | "rustdoc" | "clippy-driver" | "cl" | "link" | "lld" | "lld-link" | "clang"
        | "gcc" | "g++" | "cc" | "tsc" | "esbuild" | "vite" | "webpack" | "node" | "python"
        | "python3" | "pip" | "uv" | "java" | "javac" | "git" | "tar" | "7z" | "robocopy"
        | "curl" => 2,
        _ => 0,
    }
}

/// 纯函数：从进程快照中识别所有由 Antigravity / language_server 拉起的活跃命令子进程。
/// 按顶层终端 shell 子树去重（1 壳 = 1 槽），每棵子树仅产出优先级最高的 1 个代表：
/// `build > custom > fresh_shell`；最终全局按 `build > custom > shell` 排序，
/// 构建类内部按 `rank desc, depth asc, created desc`，其余类内部按 `created_unix_secs desc`。
pub(crate) fn detect_active_commands_from_procs(
    procs: &[ProcInfo],
    self_pid: u32,
    cmd_started_ts: f64,
) -> Vec<ActiveCommandProc> {
    let mut by_pid: HashMap<u32, &ProcInfo> = HashMap::with_capacity(procs.len());
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut host_roots: Vec<u32> = Vec::new();

    for p in procs {
        by_pid.insert(p.pid, p);
        children.entry(p.ppid).or_default().push(p.pid);
        if is_host_root(&p.exe_lower) && p.pid != self_pid {
            host_roots.push(p.pid);
        }
    }

    if host_roots.is_empty() {
        return Vec::new();
    }

    // 收集 LiquidQuota 自身及其后代 PID，避免误计
    let mut excluded: HashSet<u32> = HashSet::new();
    if self_pid != 0 {
        let mut q = VecDeque::new();
        q.push_back((self_pid, 0usize));
        excluded.insert(self_pid);
        while let Some((pid, depth)) = q.pop_front() {
            if depth >= 16 {
                continue;
            }
            if let Some(kids) = children.get(&pid) {
                for &k in kids {
                    if excluded.insert(k) {
                        q.push_back((k, depth + 1));
                    }
                }
            }
        }
    }

    let fresh_cutoff = cmd_started_ts - 2.0;
    let mut visited: HashSet<u32> = HashSet::new();
    // (pid, depth, root_shell_pid, shell_is_fresh)
    let mut queue: VecDeque<(u32, usize, Option<u32>, bool)> = VecDeque::new();

    for root_pid in host_roots {
        if excluded.contains(&root_pid) || !visited.insert(root_pid) {
            continue;
        }
        queue.push_back((root_pid, 0, None, false));
    }

    // 按顶层 shell PID 聚合：每棵独立终端子树最多产出 1 个代表 ActiveCommandProc
    let mut per_shell_build: HashMap<u32, (u8, usize, ActiveCommandProc)> = HashMap::new();
    let mut per_shell_custom: HashMap<u32, (bool, usize, ActiveCommandProc)> = HashMap::new();
    let mut per_shell_shell: HashMap<u32, (bool, usize, ActiveCommandProc)> = HashMap::new();
    let mut shells_with_fresh_child: HashSet<u32> = HashSet::new();
    let mut visited_shells: Vec<(u32, usize, u32, &ProcInfo)> = Vec::new();

    while let Some((pid, depth, root_shell_pid, shell_is_fresh)) = queue.pop_front() {
        if depth >= 16 {
            continue;
        }
        let Some(kids) = children.get(&pid) else {
            continue;
        };

        for &kid_pid in kids {
            if excluded.contains(&kid_pid) || !visited.insert(kid_pid) {
                continue;
            }
            let Some(kid) = by_pid.get(&kid_pid) else {
                continue;
            };
            let next_depth = depth + 1;
            let exe = kid.exe_lower.as_str();

            if is_blocked_subtree_proc(exe) {
                continue;
            }

            if is_ignored_proc(exe) {
                // 穿透 ignored 的中间包装器（不穿透另一个 host_root），保持 shell 继承态
                if !is_host_root(exe) {
                    queue.push_back((kid_pid, next_depth, root_shell_pid, shell_is_fresh));
                }
                continue;
            }

            if is_shell_proc(exe) {
                let sh_fresh = kid
                    .created_unix_secs
                    .map(|t| t >= fresh_cutoff)
                    .unwrap_or(false);
                let shell_root = root_shell_pid.unwrap_or(kid_pid);
                visited_shells.push((kid_pid, next_depth, shell_root, kid));
                queue.push_back((kid_pid, next_depth, Some(shell_root), sh_fresh));
                continue;
            }

            // 非壳、非忽略：双重铁锁
            // ① 必须经过终端 shell（root_shell_pid.is_some()），100% 剔除 rust-analyzer -> cargo 等语言服务派生
            // ② 必须是本次命令期间新拉起（kid_is_fresh || shell_is_fresh），剔除旧残留 cargo
            let kid_is_fresh = kid
                .created_unix_secs
                .map(|t| t >= fresh_cutoff)
                .unwrap_or(false);
            if let Some(shell_root) = root_shell_pid {
                if kid_is_fresh || shell_is_fresh {
                    if by_pid
                        .get(&pid)
                        .map(|p| is_shell_proc(&p.exe_lower))
                        .unwrap_or(false)
                    {
                        shells_with_fresh_child.insert(pid);
                    }
                    let short_name = strip_exe(exe).to_string();
                    let rank = build_tool_rank(exe);
                    if rank > 0 {
                        let cand = ActiveCommandProc {
                            exe_name: short_name,
                            is_build_tool: true,
                            created_unix_secs: kid.created_unix_secs,
                        };
                        let replace = match per_shell_build.get(&shell_root) {
                            None => true,
                            Some((best_rank, best_depth, best_proc)) => {
                                rank > *best_rank
                                    || (rank == *best_rank && next_depth < *best_depth)
                                    || (rank == *best_rank
                                        && next_depth == *best_depth
                                        && kid.created_unix_secs.unwrap_or(0.0)
                                            > best_proc.created_unix_secs.unwrap_or(0.0))
                            }
                        };
                        if replace {
                            per_shell_build.insert(shell_root, (rank, next_depth, cand));
                        }
                    } else {
                        let cand = ActiveCommandProc {
                            exe_name: short_name,
                            is_build_tool: false,
                            created_unix_secs: kid.created_unix_secs,
                        };
                        let replace = match per_shell_custom.get(&shell_root) {
                            None => true,
                            Some((best_fresh, best_depth, best_proc)) => {
                                (kid_is_fresh && !*best_fresh)
                                    || (kid_is_fresh == *best_fresh
                                        && kid.created_unix_secs.unwrap_or(0.0)
                                            > best_proc.created_unix_secs.unwrap_or(0.0))
                                    || (kid_is_fresh == *best_fresh
                                        && kid.created_unix_secs == best_proc.created_unix_secs
                                        && next_depth > *best_depth)
                            }
                        };
                        if replace {
                            per_shell_custom.insert(shell_root, (kid_is_fresh, next_depth, cand));
                        }
                    }
                }
            }

            queue.push_back((kid_pid, next_depth, root_shell_pid, shell_is_fresh));
        }
    }

    for (sh_pid, sh_depth, shell_root, sh_info) in visited_shells {
        let is_fresh = sh_info
            .created_unix_secs
            .map(|t| t >= fresh_cutoff)
            .unwrap_or(false);
        let has_cmd_child = shells_with_fresh_child.contains(&sh_pid);
        if is_fresh || has_cmd_child {
            let cand = ActiveCommandProc {
                exe_name: strip_exe(&sh_info.exe_lower).to_string(),
                is_build_tool: false,
                created_unix_secs: sh_info.created_unix_secs,
            };
            let replace = match per_shell_shell.get(&shell_root) {
                None => true,
                Some((best_fresh, best_depth, best_proc)) => {
                    (is_fresh && !*best_fresh)
                        || (is_fresh == *best_fresh
                            && sh_info.created_unix_secs.unwrap_or(0.0)
                                > best_proc.created_unix_secs.unwrap_or(0.0))
                        || (is_fresh == *best_fresh
                            && sh_info.created_unix_secs == best_proc.created_unix_secs
                            && sh_depth > *best_depth)
                }
            };
            if replace {
                per_shell_shell.insert(shell_root, (is_fresh, sh_depth, cand));
            }
        }
    }

    let mut shell_roots: HashSet<u32> = HashSet::new();
    shell_roots.extend(per_shell_build.keys().copied());
    shell_roots.extend(per_shell_custom.keys().copied());
    shell_roots.extend(per_shell_shell.keys().copied());

    let mut builds: Vec<(u8, usize, ActiveCommandProc)> = Vec::new();
    let mut customs: Vec<(bool, usize, ActiveCommandProc)> = Vec::new();
    let mut shells: Vec<(bool, usize, ActiveCommandProc)> = Vec::new();

    for sr in shell_roots {
        if let Some(v) = per_shell_build.remove(&sr) {
            builds.push(v);
        } else if let Some(v) = per_shell_custom.remove(&sr) {
            customs.push(v);
        } else if let Some(v) = per_shell_shell.remove(&sr) {
            shells.push(v);
        }
    }

    builds.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| {
                b.2.created_unix_secs
                    .unwrap_or(0.0)
                    .total_cmp(&a.2.created_unix_secs.unwrap_or(0.0))
            })
    });
    customs.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| {
                b.2.created_unix_secs
                    .unwrap_or(0.0)
                    .total_cmp(&a.2.created_unix_secs.unwrap_or(0.0))
            })
            .then_with(|| b.1.cmp(&a.1))
    });
    shells.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| {
                b.2.created_unix_secs
                    .unwrap_or(0.0)
                    .total_cmp(&a.2.created_unix_secs.unwrap_or(0.0))
            })
            .then_with(|| b.1.cmp(&a.1))
    });

    let mut out = Vec::with_capacity(builds.len() + customs.len() + shells.len());
    out.extend(builds.into_iter().map(|(_, _, p)| p));
    out.extend(customs.into_iter().map(|(_, _, p)| p));
    out.extend(shells.into_iter().map(|(_, _, p)| p));
    out
}

/// 纯函数：返回优先级最高的活跃命令子进程（兼容旧调用）。
#[cfg(test)]
pub(crate) fn detect_active_cmd_in_procs(
    procs: &[ProcInfo],
    self_pid: u32,
    cmd_started_ts: f64,
) -> Option<ActiveCommandProc> {
    detect_active_commands_from_procs(procs, self_pid, cmd_started_ts)
        .into_iter()
        .next()
}

#[cfg(windows)]
mod win {
    use super::{detect_active_commands_from_procs, ActiveCommandProc, ProcInfo};

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const INVALID_HANDLE_VALUE: isize = -1;
    const FILETIME_UNIX_EPOCH_DIFF_SECS: f64 = 11_644_473_600.0;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        dw_low_date_time: u32,
        dw_high_date_time: u32,
    }

    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut ProcessEntry32W) -> i32;
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> isize;
        fn GetProcessTimes(
            h_process: isize,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    struct HandleGuard(isize);

    impl HandleGuard {
        fn new(handle: isize) -> Option<Self> {
            if handle == 0 || handle == INVALID_HANDLE_VALUE {
                None
            } else {
                Some(Self(handle))
            }
        }

        fn as_raw(&self) -> isize {
            self.0
        }
    }

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    fn query_process_created_unix_secs(pid: u32) -> Option<f64> {
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        let guard = HandleGuard::new(raw)?;
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        let ok = unsafe {
            GetProcessTimes(
                guard.as_raw(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok == 0 {
            return None;
        }
        let ticks = ((creation.dw_high_date_time as u64) << 32) | (creation.dw_low_date_time as u64);
        let secs = (ticks as f64 / 10_000_000.0) - FILETIME_UNIX_EPOCH_DIFF_SECS;
        if secs.is_finite() && secs > 0.0 {
            Some(secs)
        } else {
            None
        }
    }

    pub(super) fn probe_active_commands_impl(cmd_started_ts: f64) -> Vec<ActiveCommandProc> {
        let snap_raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        let Some(snap) = HandleGuard::new(snap_raw) else {
            return Vec::new();
        };

        let mut entry = ProcessEntry32W {
            dw_size: core::mem::size_of::<ProcessEntry32W>() as u32,
            cnt_usage: 0,
            th32_process_id: 0,
            th32_default_heap_id: 0,
            th32_module_id: 0,
            cnt_threads: 0,
            th32_parent_process_id: 0,
            pc_pri_class_base: 0,
            dw_flags: 0,
            sz_exe_file: [0u16; 260],
        };

        let mut procs: Vec<ProcInfo> = Vec::with_capacity(128);
        let mut ok = unsafe { Process32FirstW(snap.as_raw(), &mut entry) };
        while ok != 0 {
            let nul_pos = entry
                .sz_exe_file
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let exe_lower = String::from_utf16_lossy(&entry.sz_exe_file[..nul_pos])
                .trim()
                .to_ascii_lowercase();
            let pid = entry.th32_process_id;
            let ppid = entry.th32_parent_process_id;
            let created_unix_secs =
                if super::is_shell_proc(&exe_lower)
                    || super::build_tool_rank(&exe_lower) > 0
                    || !super::is_ignored_proc(&exe_lower)
                {
                    query_process_created_unix_secs(pid)
                } else {
                    None
                };
            procs.push(ProcInfo {
                pid,
                ppid,
                exe_lower,
                created_unix_secs,
            });
            ok = unsafe { Process32NextW(snap.as_raw(), &mut entry) };
        }

        drop(snap);
        detect_active_commands_from_procs(&procs, std::process::id(), cmd_started_ts)
    }
}

#[cfg(windows)]
pub(crate) fn probe_active_commands(cmd_started_ts: f64) -> Vec<ActiveCommandProc> {
    win::probe_active_commands_impl(cmd_started_ts)
}

#[cfg(not(windows))]
pub(crate) fn probe_active_commands(_cmd_started_ts: f64) -> Vec<ActiveCommandProc> {
    Vec::new()
}

#[allow(dead_code)]
pub(crate) fn probe_active_command(cmd_started_ts: f64) -> Option<ActiveCommandProc> {
    probe_active_commands(cmd_started_ts).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(pid: u32, ppid: u32, exe: &str, created: Option<f64>) -> ProcInfo {
        ProcInfo {
            pid,
            ppid,
            exe_lower: exe.to_ascii_lowercase(),
            created_unix_secs: created,
        }
    }

    #[test]
    fn test_idle_persistent_shell_ignored() {
        let now = 1_700_000_100.0;
        let procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "language_server_windows_x64.exe", Some(now - 3600.0)),
            mk(30, 10, "conhost.exe", Some(now - 3600.0)),
            mk(40, 20, "powershell.exe", Some(now - 300.0)),
        ];
        assert_eq!(detect_active_cmd_in_procs(&procs, 999, now - 10.0), None);
    }

    #[test]
    fn test_fresh_shell_detected_as_non_build() {
        let now = 1_700_000_100.0;
        let procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "powershell.exe", Some(now - 5.0)),
        ];
        let res = detect_active_cmd_in_procs(&procs, 999, now - 6.0).unwrap();
        assert_eq!(res.exe_name, "powershell");
        assert!(!res.is_build_tool);
    }

    #[test]
    fn test_build_tool_chain_prefers_top_builder() {
        let now = 1_700_000_100.0;
        let procs = vec![
            mk(10, 1, "language_server_windows_x64.exe", Some(now - 3600.0)),
            mk(20, 10, "powershell.exe", Some(now - 300.0)),
            mk(30, 20, "cargo.exe", Some(now - 10.0)),
            mk(40, 30, "rustc.exe", Some(now - 5.0)),
        ];
        let res = detect_active_cmd_in_procs(&procs, 999, now - 12.0).unwrap();
        assert_eq!(res.exe_name, "cargo");
        assert!(res.is_build_tool);
    }

    #[test]
    fn test_grandchild_custom_exe_under_shell() {
        let now = 1_700_000_100.0;
        let cmd_ts = now - 5.0;
        // 新鲜的自定义命令 -> 命中
        let procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "cmd.exe", Some(now - 300.0)),
            mk(30, 20, "my_tool.exe", Some(cmd_ts + 0.5)),
        ];
        let res = detect_active_cmd_in_procs(&procs, 999, cmd_ts).unwrap();
        assert_eq!(res.exe_name, "my_tool");
        assert!(!res.is_build_tool);
    }

    #[test]
    fn test_double_lock_blocks_rust_analyzer_and_stale_cargo() {
        let now = 1_700_000_100.0;
        let cmd_ts = now - 5.0;

        // 1. antigravity -> node -> rust-analyzer -> cargo(全新时间) -> 必须 None
        let ra_procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "node.exe", Some(now - 100.0)),
            mk(30, 20, "rust-analyzer.exe", Some(now - 100.0)),
            mk(40, 30, "cargo.exe", Some(now - 1.0)),
        ];
        assert_eq!(detect_active_cmd_in_procs(&ra_procs, 999, cmd_ts), None);

        // 2. antigravity -> powershell(旧) -> cargo(早于 cmd_started_ts 10s) -> 必须 None
        let stale_procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "powershell.exe", Some(now - 300.0)),
            mk(30, 20, "cargo.exe", Some(cmd_ts - 10.0)),
        ];
        assert_eq!(detect_active_cmd_in_procs(&stale_procs, 999, cmd_ts), None);

        // 3. antigravity -> powershell(旧) -> cargo(晚于 cmd_started_ts 0.5s) -> Some("cargo", true)
        let fresh_cargo = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "powershell.exe", Some(now - 300.0)),
            mk(30, 20, "cargo.exe", Some(cmd_ts + 0.5)),
        ];
        let r3 = detect_active_cmd_in_procs(&fresh_cargo, 999, cmd_ts).unwrap();
        assert_eq!(r3.exe_name, "cargo");
        assert!(r3.is_build_tool);

        // 4. antigravity -> powershell(新) -> rustc(无创建时间) -> Some("rustc", true)
        let new_shell_rustc = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            mk(20, 10, "powershell.exe", Some(cmd_ts + 0.2)),
            mk(30, 20, "rustc.exe", None),
        ];
        let r4 = detect_active_cmd_in_procs(&new_shell_rustc, 999, cmd_ts).unwrap();
        assert_eq!(r4.exe_name, "rustc");
        assert!(r4.is_build_tool);
    }

    #[test]
    fn test_cycle_and_self_pid_excluded() {
        let now = 1_700_000_100.0;
        let procs = vec![
            mk(10, 1, "antigravity.exe", Some(now - 3600.0)),
            // self_pid (999) 及其子进程必须被忽略
            mk(999, 10, "liquidquota.exe", Some(now - 100.0)),
            mk(1000, 999, "cargo.exe", Some(now - 2.0)),
            // 伪造 PID 环
            mk(50, 10, "conhost.exe", Some(now - 10.0)),
            mk(60, 50, "conhost.exe", Some(now - 10.0)),
            mk(50, 60, "conhost.exe", Some(now - 10.0)),
        ];
        assert_eq!(detect_active_cmd_in_procs(&procs, 999, now - 5.0), None);
    }
}
