//! 前台窗口探测（仅 Windows）：识别当前前台窗口的进程路径与标题，
//! 并按“严格锚定标题 / 桌面端路径白名单”映射到 W 组池子（Gemini Web、AI Studio）。
//!
//! 进度交给主循环 5s 轮询调用一次，不做高频 Hook。

use crate::scheduler::{TARGET_AGY, TARGET_CODEX, TARGET_GEM, TARGET_STUDIO};

#[derive(Clone, Debug, Default)]
pub struct FgWindow {
    /// 小写进程名，例如 `chrome.exe`。
    pub exe_name: String,
    /// 小写完整路径。
    pub exe_path: String,
    /// 原始窗口标题。
    pub title: String,
}

const BROWSER_EXES: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "firefox.exe",
    "brave.exe",
    "opera.exe",
    "opera_gx.exe",
    "vivaldi.exe",
    "chromium.exe",
    "arc.exe",
    "360se.exe",
    "360chrome.exe",
    "qqbrowser.exe",
];

const BROWSER_SUFFIX_TOKENS: &[&str] = &[
    "google chrome",
    "microsoft edge",
    "mozilla firefox",
    "brave",
    "opera",
    "opera gx",
    "vivaldi",
    "chromium",
    "safari",
    "360安全浏览器",
    "360极速浏览器",
    "qq浏览器",
    "firefox",
];

/// 去掉标题里的零宽字符（Edge 标题偶发插入）并整理空白。
fn normalize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}' | '\u{2060}'))
        .collect();
    cleaned.trim().to_string()
}

/// 去掉 Edge 多标签窗口标题里的“和另外 N 个页面 / and N more pages”片段。
fn strip_extra_tabs(s: &str) -> String {
    for marker in [" 和另外", " 及其他", " and "] {
        if let Some(idx) = s.find(marker) {
            let rest = s[idx + marker.len()..].trim_start();
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                continue;
            }
            let after = rest[digits.len()..].trim_start();
            if after.starts_with("个页面")
                || after.starts_with("个标签页")
                || after.starts_with("more page")
                || after.starts_with("more tab")
            {
                return s[..idx].trim_end().to_string();
            }
        }
    }
    s.to_string()
}

/// 浏览器标题分隔为多段（页面标题自身可能含 ` | `，不拆）。
fn split_title_segments(title: &str) -> Vec<String> {
    let base = strip_extra_tabs(&normalize_title(title));
    let unified = base.replace(" — ", " - ").replace(" – ", " - ");
    unified
        .split(" - ")
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

fn is_browser_suffix(seg: &str) -> bool {
    let low = seg.trim().to_lowercase();
    BROWSER_SUFFIX_TOKENS
        .iter()
        .any(|b| low == *b || low.ends_with(&format!(" {b}")) || low.starts_with(&format!("{b} ")))
}

/// 从浏览器窗口标题中剥离常见浏览器后缀（含 Edge 的“ - 个人资料”一层），返回候选页面标题。
fn browser_title_candidates(title: &str) -> Vec<String> {
    let segs = split_title_segments(title);
    if segs.len() < 2 {
        return vec![strip_extra_tabs(&normalize_title(title))];
    }
    let mut out = Vec::new();
    let last_is_browser = is_browser_suffix(segs.last().map(String::as_str).unwrap_or(""));
    if !last_is_browser {
        out.push(segs.join(" - "));
        return out;
    }
    let without_browser = &segs[..segs.len() - 1];
    out.push(without_browser.join(" - "));
    // 仅 Edge 可能带一层资料名："Google Gemini - Personal - Microsoft Edge"
    let last_seg_low = segs.last().map(|s| s.to_lowercase()).unwrap_or_default();
    if last_seg_low.contains("edge") && without_browser.len() >= 2 {
        let maybe_profile = without_browser.last().map(String::as_str).unwrap_or("");
        let low = maybe_profile.to_lowercase();
        let looks_search_or_brand = low.contains("search")
            || low.contains("搜索")
            || low.contains("google")
            || low.contains("baidu")
            || low.contains("bing");
        if !looks_search_or_brand {
            out.push(without_browser[..without_browser.len() - 1].join(" - "));
        }
    }
    out
}

fn is_browser_exe(exe_name: &str) -> bool {
    let low = exe_name.to_ascii_lowercase();
    BROWSER_EXES.iter().any(|b| low == *b)
}

fn match_gemini_web_title(title: &str) -> bool {
    for cand in browser_title_candidates(title) {
        let low = cand.trim().to_lowercase();
        if low == "gemini" || low == "google gemini" {
            return true;
        }
        if low.ends_with("| google gemini") || low.ends_with(" - google gemini") {
            return true;
        }
        if low.starts_with("google gemini - ") {
            let rest = &low["google gemini - ".len()..];
            if !rest.contains("search")
                && !rest.contains("搜索")
                && !rest.contains("tutorial")
                && !rest.contains("教程")
            {
                return true;
            }
        }
    }
    false
}

fn match_antigravity_web_title(title: &str) -> bool {
    const EXCLUDE: &[&str] = &[
        "wikipedia", "wiki", "search", "搜索", "tutorial", "教程", "reddit", "youtube", "github",
        "news", "新闻",
    ];
    for cand in browser_title_candidates(title) {
        let low = cand.trim().to_lowercase();
        if low == "antigravity" || low == "google antigravity" {
            return true;
        }
        let suffix_hit = low.ends_with(" - antigravity") || low.ends_with("| antigravity");
        let prefix_hit = low.starts_with("antigravity - ") || low.starts_with("antigravity | ");
        if (suffix_hit || prefix_hit) && !EXCLUDE.iter().any(|w| low.contains(w)) {
            return true;
        }
    }
    false
}

fn match_studio_web_title(title: &str) -> bool {
    for cand in browser_title_candidates(title) {
        let low = cand.trim().to_lowercase();
        if low == "ai studio" || low == "google ai studio" {
            return true;
        }
        if low.starts_with("google ai studio - ")
            || low.starts_with("google ai studio:")
            || low.ends_with("| google ai studio")
            || low.ends_with(" - google ai studio")
        {
            return true;
        }
    }
    false
}

/// 根据前台窗口信息计算需要提速的 W 组池子掩码。
pub fn match_window(fg: &FgWindow) -> u8 {
    let mut mask = 0u8;
    let exe = fg.exe_name.to_ascii_lowercase();
    let path = fg.exe_path.to_ascii_lowercase();
    if exe == "codex.exe" {
        return TARGET_CODEX;
    }
    let is_browser = is_browser_exe(&exe);

    // Gemini 桌面客户端：进程名 gemini*.exe 且路径位于 \Google\Gemini\
    if (exe == "gemini.exe" || exe.starts_with("gemini"))
        && (path.contains("\\google\\gemini") || path.contains("/google/gemini"))
    {
        mask |= TARGET_GEM;
        return mask;
    }

    if is_browser {
        if match_gemini_web_title(&fg.title) {
            mask |= TARGET_GEM;
        }
        if match_studio_web_title(&fg.title) {
            mask |= TARGET_STUDIO;
        }
        if match_antigravity_web_title(&fg.title) {
            mask |= TARGET_AGY;
        }
    }
    mask
}

#[cfg(target_os = "windows")]
pub fn sample_foreground() -> Option<FgWindow> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    };

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid == 0 {
            return None;
        }

        let mut title_buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32);
        let title = if len > 0 {
            String::from_utf16_lossy(&title_buf[..len as usize])
        } else {
            String::new()
        };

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

        Some(FgWindow {
            exe_name: exe_name.to_lowercase(),
            exe_path: exe_path.to_lowercase(),
            title,
        })
    }
}

#[cfg(not(target_os = "windows"))]
pub fn sample_foreground() -> Option<FgWindow> {
    None
}

/// 采样当前前台窗口并返回匹配的 W 组池子掩码（失败返回 0，不阻塞调度）。
pub fn current_match_mask() -> u8 {
    sample_foreground()
        .map(|fg| match_window(&fg))
        .unwrap_or(0)
}

#[cfg(target_os = "windows")]
static FG_EVENT_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
#[cfg(target_os = "windows")]
static FG_EVENT_NOTIFY: std::sync::OnceLock<std::sync::Arc<tokio::sync::Notify>> =
    std::sync::OnceLock::new();

/// 启动进程外 Win32 `EVENT_SYSTEM_FOREGROUND` 事件监听线程（零 DLL 注入）。
/// 回调函数内仅更新原子 HWND 并唤醒 Notify，零 I/O、零阻塞、零 Mutex 锁。
/// 若 `SetWinEventHook` 失败，自动回退到轻量 250ms 轮询，绝不 panic。
#[cfg(target_os = "windows")]
pub fn spawn_foreground_event_listener(
    notify: std::sync::Arc<tokio::sync::Notify>,
) -> &'static std::sync::atomic::AtomicIsize {
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetForegroundWindow, GetMessageW, TranslateMessage,
        EVENT_SYSTEM_FOREGROUND, MSG, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    };

    const OBJID_WINDOW: i32 = 0;

    let _ = FG_EVENT_NOTIFY.set(notify);

    unsafe extern "system" fn on_win_event(
        _hook: HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        id_object: i32,
        _id_child: i32,
        _id_event_thread: u32,
        _dwms_event_time: u32,
    ) {
        if id_object == OBJID_WINDOW && !hwnd.is_null() {
            FG_EVENT_HWND.store(hwnd as isize, Ordering::Release);
            if let Some(n) = FG_EVENT_NOTIFY.get() {
                n.notify_one();
            }
        }
    }

    std::thread::spawn(move || unsafe {
        let initial = GetForegroundWindow() as isize;
        if initial != 0 {
            FG_EVENT_HWND.store(initial, Ordering::Release);
        }

        let hook = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(on_win_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        );

        if hook.is_null() {
            // 极端环境下 Hook 注册失败：优雅回退到轻量 250ms 轮询
            let mut last = initial;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let cur = GetForegroundWindow() as isize;
                if cur != 0 && cur != last {
                    last = cur;
                    FG_EVENT_HWND.store(cur, Ordering::Release);
                    if let Some(n) = FG_EVENT_NOTIFY.get() {
                        n.notify_one();
                    }
                }
            }
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWinEvent(hook);
    });

    &FG_EVENT_HWND
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fg_browser(title: &str, exe: &str) -> FgWindow {
        FgWindow {
            exe_name: exe.to_string(),
            exe_path: format!("c:\\program files\\browser\\{exe}"),
            title: title.to_string(),
        }
    }

    #[test]
    fn gemini_browser_strict_titles() {
        assert_eq!(match_window(&fg_browser("Google Gemini - Google Chrome", "chrome.exe")), TARGET_GEM);
        assert_eq!(match_window(&fg_browser("Gemini - Google Chrome", "chrome.exe")), TARGET_GEM);
        assert_eq!(match_window(&fg_browser("Google Gemini - Personal - Microsoft Edge", "msedge.exe")), TARGET_GEM);
        // 搜索结果、教程、其他站点不命中
        assert_eq!(match_window(&fg_browser("Gemini - Google Search - Google Chrome", "chrome.exe")), 0);
        assert_eq!(match_window(&fg_browser("Gemini 教程 - Google Chrome", "chrome.exe")), 0);
        assert_eq!(match_window(&fg_browser("Gemini Exchange - Google Chrome", "chrome.exe")), 0);
        // 非浏览器进程不按标题命中
        assert_eq!(match_window(&fg_browser("Google Gemini", "notepad.exe")), 0);
    }

    #[test]
    fn gemini_desktop_process_path() {
        let mut fg = FgWindow {
            exe_name: "gemini.exe".into(),
            exe_path: "c:\\users\\me\\appdata\\local\\google\\gemini\\gemini.exe".into(),
            title: "Gemini".into(),
        };
        assert_eq!(match_window(&fg), TARGET_GEM);
        fg.exe_path = "d:\\apps\\gemini\\gemini.exe".into();
        assert_eq!(match_window(&fg), 0);
    }

    #[test]
    fn studio_titles() {
        assert_eq!(match_window(&fg_browser("Google AI Studio - Google Chrome", "chrome.exe")), TARGET_STUDIO);
        assert_eq!(match_window(&fg_browser("AI Studio - Mozilla Firefox", "firefox.exe")), TARGET_STUDIO);
        assert_eq!(match_window(&fg_browser("AI Studio 教程 - Google Chrome", "chrome.exe")), 0);
        assert_eq!(match_window(&fg_browser("AI Studio Pro 课程 - Google Chrome", "chrome.exe")), 0);
    }

    #[test]
    fn antigravity_web_titles() {
        // 真实采集：Edge 多标签后缀 + 零宽字符
        assert_eq!(
            match_window(&fg_browser(
                "Antigravity 和另外 3 个页面 - 个人 - Microsoft\u{200b} Edge",
                "msedge.exe"
            )),
            TARGET_AGY
        );
        assert_eq!(match_window(&fg_browser("Antigravity - Google Chrome", "chrome.exe")), TARGET_AGY);
        assert_eq!(match_window(&fg_browser("Google Antigravity - Microsoft Edge", "msedge.exe")), TARGET_AGY);
        assert_eq!(match_window(&fg_browser("Antigravity - Wikipedia - Google Chrome", "chrome.exe")), 0);
        assert_eq!(match_window(&fg_browser("零重力 Antigravity 教程 - Google Chrome", "chrome.exe")), 0);
    }

    #[test]
    fn browser_suffix_firefox_pipe_and_edge_extra_tabs() {
        assert_eq!(match_window(&fg_browser("Google Gemini — Mozilla Firefox", "firefox.exe")), TARGET_GEM);
        // 真实采集：Edge 带多标签“和另外 N 个页面”、资料名与零宽字符
        assert_eq!(
            match_window(&fg_browser(
                "Rate Limit | Google AI Studio 和另外 1 个页面 - 个人 - Microsoft\u{200b} Edge",
                "msedge.exe"
            )),
            TARGET_STUDIO
        );
        assert_eq!(
            match_window(&fg_browser(
                "Rate Limit | Google AI Studio and 1 more page - Profile 1 - Microsoft Edge",
                "msedge.exe"
            )),
            TARGET_STUDIO
        );
        assert_eq!(
            match_window(&fg_browser(
                "Google Gemini 和另外 1 个页面 - 个人 - Microsoft Edge",
                "msedge.exe"
            )),
            TARGET_GEM
        );
        // 真实采集：Gemini 网页会话标题格式 "<会话名> - Google Gemini"
        assert_eq!(
            match_window(&fg_browser(
                "System Test - Google Gemini 和另外 1 个页面 - 个人 - Microsoft\u{200b} Edge",
                "msedge.exe"
            )),
            TARGET_GEM
        );
        assert_eq!(
            match_window(&fg_browser("Google Gemini - 对话 - Google Chrome", "chrome.exe")),
            TARGET_GEM
        );
    }
}
