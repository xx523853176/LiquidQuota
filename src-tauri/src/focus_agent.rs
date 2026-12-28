//! 一键切回目标 Agent 窗口（零 UIA、零注入）与防越界循环切窗游标。

/// 循环切窗游标：绑定 `(task_id, entered_ts)`，按 `entered_ts` 降序轮询。
/// 新任务到达自动抢占队首，旧任务消失自动安全回退。
#[derive(Debug, Default)]
pub struct JumpCycle {
    cursor: Option<(String, f64)>,
}

impl JumpCycle {
    pub fn next_target<T>(&mut self, mut items: Vec<(String, f64, T)>) -> Option<T> {
        if items.is_empty() {
            self.cursor = None;
            return None;
        }
        items.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let chosen_idx = match &self.cursor {
            None => 0,
            Some((cur_id, cur_ts)) => {
                // 新任务（entered_ts 严格大于当前游标）到达时抢占队首
                if items[0].1 > *cur_ts {
                    0
                } else if let Some(pos) = items.iter().position(|(id, _, _)| id == cur_id) {
                    (pos + 1) % items.len()
                } else {
                    0
                }
            }
        };

        let (id, ts, value) = items.swap_remove(chosen_idx);
        self.cursor = Some((id, ts));
        Some(value)
    }
}

#[cfg(target_os = "windows")]
pub fn focus_agent_window(source: &str) -> bool {
    use crate::foreground::{match_window, FgWindow};
    use crate::scheduler::{TARGET_GEM, TARGET_STUDIO};
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM};
    use windows_sys::Win32::System::Threading::{
        AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, EnumWindows, GetForegroundWindow, GetWindow, GetWindowLongW,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SetForegroundWindow,
        ShowWindowAsync, GWL_EXSTYLE, GW_OWNER, SW_RESTORE, SW_SHOW, WS_EX_TOOLWINDOW,
    };

    static CYCLE: OnceLock<Mutex<HashMap<String, JumpCycle>>> = OnceLock::new();
    static SEEN_AT: OnceLock<Mutex<HashMap<isize, f64>>> = OnceLock::new();

    struct Collector<'a> {
        self_pid: u32,
        source: &'a str,
        found: Vec<(isize, String)>,
    }

    fn matches_source(source: &str, exe_name: &str, exe_path: &str, title: &str) -> bool {
        let exe = exe_name.to_ascii_lowercase();
        let title_low = title.to_ascii_lowercase();
        match source {
            "ag_gem" | "ag_cg" => exe.contains("antigravity"),
            "wb" => exe.contains("workbuddy") || exe.contains("codebuddy"),
            "gem" => {
                let fg = FgWindow {
                    exe_name: exe,
                    exe_path: exe_path.to_ascii_lowercase(),
                    title: title.to_string(),
                };
                (match_window(&fg) & TARGET_GEM) != 0
            }
            "studio" => {
                let fg = FgWindow {
                    exe_name: exe,
                    exe_path: exe_path.to_ascii_lowercase(),
                    title: title.to_string(),
                };
                (match_window(&fg) & TARGET_STUDIO) != 0
            }
            "codex" => exe.contains("codex") || title_low.contains("codex"),
            _ => false,
        }
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam as *mut Collector<'_>);
        if IsWindowVisible(hwnd) == 0 {
            return 1;
        }
        if !GetWindow(hwnd, GW_OWNER).is_null() {
            return 1;
        }
        if (GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOOLWINDOW as i32) != 0 {
            return 1;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 || pid == ctx.self_pid {
            return 1;
        }

        let mut title_buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if len > 0 {
            String::from_utf16_lossy(&title_buf[..len as usize])
        } else {
            String::new()
        };
        if title.trim().is_empty() {
            return 1;
        }

        let mut exe_path = String::new();
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if !proc.is_null() {
            let mut path_buf = [0u16; 1024];
            let mut size = path_buf.len() as u32;
            if QueryFullProcessImageNameW(proc, 0, path_buf.as_mut_ptr(), &mut size) != 0
                && size > 0
            {
                exe_path = String::from_utf16_lossy(&path_buf[..size as usize]);
            }
            CloseHandle(proc);
        }
        let exe_name = exe_path
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_string();

        if matches_source(ctx.source, &exe_name, &exe_path, &title) {
            ctx.found.push((hwnd as isize, format!("{pid}:{}", hwnd as isize)));
        }
        1
    }

    let mut collector = Collector {
        self_pid: std::process::id(),
        source,
        found: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), &mut collector as *mut _ as LPARAM);
    }
    if collector.found.is_empty() {
        return false;
    }

    let now = crate::util::now_unix_secs();
    let seen_map = SEEN_AT.get_or_init(|| Mutex::new(HashMap::new()));
    let items: Vec<(String, f64, isize)> = {
        let mut guard = seen_map.lock().unwrap_or_else(|e| e.into_inner());
        let active_hwnds: std::collections::HashSet<isize> =
            collector.found.iter().map(|(h, _)| *h).collect();
        guard.retain(|h, _| active_hwnds.contains(h));
        // EnumWindows 按 Z-Order（最近使用在前）枚举：首次发现时用微小递减偏移保留 Z-Order，
        // 既确保第一下优先切回最近用过的窗口（App 或网页），又保证连点时 JumpCycle 稳定循环。
        collector
            .found
            .into_iter()
            .enumerate()
            .map(|(idx, (hwnd_val, id))| {
                let entered = *guard
                    .entry(hwnd_val)
                    .or_insert(now - (idx as f64) * 0.001);
                (id, entered, hwnd_val)
            })
            .collect()
    };

    let cycle_map = CYCLE.get_or_init(|| Mutex::new(HashMap::new()));
    let target_hwnd = {
        let mut guard = cycle_map.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(source.to_string()).or_default().next_target(items)
    };
    let Some(hwnd_val) = target_hwnd else {
        return false;
    };

    let hwnd = hwnd_val as HWND;
    unsafe fn force_foreground(hwnd: HWND) {
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, 0);
        }
    }
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindowAsync(hwnd, SW_SHOW);
        }
        force_foreground(hwnd);
        if GetForegroundWindow() != hwnd {
            std::thread::sleep(Duration::from_millis(140));
            force_foreground(hwnd);
        }
        GetForegroundWindow() == hwnd
    }
}

#[cfg(not(target_os = "windows"))]
pub fn focus_agent_window(_source: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_cycle_preempt_wrap_and_vanish() {
        let mut cycle = JumpCycle::default();
        fn make<'a>(rows: &[(&'a str, f64)]) -> Vec<(String, f64, &'a str)> {
            rows.iter()
                .map(|(id, ts)| ((*id).to_string(), *ts, *id))
                .collect()
        }

        // 按 entered_ts 降序：先跳最新 B，再循环到 A，再回到 B
        assert_eq!(cycle.next_target(make(&[("A", 10.0), ("B", 20.0)])), Some("B"));
        assert_eq!(cycle.next_target(make(&[("A", 10.0), ("B", 20.0)])), Some("A"));
        assert_eq!(cycle.next_target(make(&[("A", 10.0), ("B", 20.0)])), Some("B"));

        // 新任务 C 到达 -> 立即抢占队首
        assert_eq!(
            cycle.next_target(make(&[("A", 10.0), ("B", 20.0), ("C", 30.0)])),
            Some("C")
        );

        // 当前游标 C 消失 -> 安全回退到当前队首 B，不越界
        assert_eq!(cycle.next_target(make(&[("A", 10.0), ("B", 20.0)])), Some("B"));

        // 清空 -> 返回 None 且重置游标
        assert_eq!(cycle.next_target(make(&[])), None);
    }
}
