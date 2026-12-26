use crate::providers::antigravity::PoolLiveState;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};

/// 单个 1s 采样周期内 `network.mojom.NetworkService` 子进程的网络字节增量阈值。
/// 实测空闲/打字噪点低于 12 KB/s，流式生成通常持续高于此阈值。
pub const ACTIVE_NET_SVC_DELTA_BYTES: u64 = 12_288;
/// 从 idle 切到 running 所需连续活跃 tick 数（过滤 1s 切窗口焦点的单帧尖峰）。
pub const REQUIRED_ACTIVE_STREAK: u32 = 2;
/// 活跃结束后保持 running 的缓冲秒数（容忍流式思考停顿）。
pub const RUNNING_HOLD_SECS: f64 = 6.0;
/// 触发用量刷新唤醒所需的最小持续生成秒数。
pub const MIN_RUN_SECS_FOR_WAKE: f64 = 3.0;
/// 触发 `TARGET_GEM` 用量刷新的最小冷却间隔（秒）。
pub const WAKE_COOLDOWN_SECS: f64 = 45.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeminiDesktopSample {
    pub process_count: usize,
    pub net_svc_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct GeminiDesktopStatus {
    pub online: bool,
    /// `"offline"` | `"idle"` | `"running"`
    pub state: String,
    /// `""` | `"桌面端活跃"` | `"桌面端在线"`
    pub action_label: String,
    pub active_secs: u64,
    pub process_count: usize,
    pub updated_at: f64,
}

impl GeminiDesktopStatus {
    pub fn offline(now_ts: f64) -> Self {
        Self {
            online: false,
            state: "offline".to_string(),
            action_label: String::new(),
            active_secs: 0,
            process_count: 0,
            updated_at: now_ts,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeminiDesktopTransition {
    pub status: GeminiDesktopStatus,
    pub changed: bool,
    pub should_wake_usage: bool,
}

/// 本地 `Gemini.exe` `network.mojom.NetworkService` 实时活动灯状态机（零外部依赖、纯只读）。
#[derive(Debug, Clone)]
pub struct GeminiDesktopMonitor {
    status: GeminiDesktopStatus,
    has_baseline: bool,
    prev_net_svc_bytes: u64,
    active_streak: u32,
    first_streak_ts: Option<f64>,
    run_started_ts: Option<f64>,
    last_active_ts: f64,
    last_wake_ts: f64,
    activity_end: Option<f64>,
}

impl Default for GeminiDesktopMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl GeminiDesktopMonitor {
    pub fn new() -> Self {
        Self {
            status: GeminiDesktopStatus::offline(0.0),
            has_baseline: false,
            prev_net_svc_bytes: 0,
            active_streak: 0,
            first_streak_ts: None,
            run_started_ts: None,
            last_active_ts: 0.0,
            last_wake_ts: 0.0,
            activity_end: None,
        }
    }

    #[allow(dead_code)]
    pub fn status(&self) -> &GeminiDesktopStatus {
        &self.status
    }

    /// 供现有 `LiveWorkSummary.by_source["gem"]` 复用。
    /// 离线时返回 `None`，保证关闭桌面端时现有 UI 零变化。
    pub fn to_pool_live_state(&self) -> Option<PoolLiveState> {
        if !self.status.online {
            return None;
        }
        let is_running = self.status.state == "running";
        let done = self.activity_end.is_some();
        let tooltip = if done {
            vec!["Gemini 桌面端活动已结束，依据本机活动推断".to_string()]
        } else if is_running {
            vec!["Gemini 桌面端活跃".to_string()]
        } else {
            vec!["Gemini 桌面端在线".to_string()]
        };
        Some(PoolLiveState {
            pool: "gem".to_string(),
            top_state: if done { "just_done".into() } else { self.status.state.clone() },
            running_count: if is_running { 1 } else { 0 },
            waiting_count: 0,
            stalled_count: 0,
            just_done_count: u32::from(done),
            top_action: if done { "活动结束".into() } else { self.status.action_label.clone() },
            top_state_secs: self.status.active_secs,
            active_model: String::new(),
            burn_rate_tpm: 0.0,
            tooltip_lines: tooltip,
        })
    }

    /// 纯逻辑状态推进函数（仅依据 `NetworkService` 子进程 `OtherTransferCount` 增量）。
    pub fn step_with_sample(
        &mut self,
        running_pids: usize,
        net_svc_bytes: u64,
        now_ts: f64,
    ) -> GeminiDesktopTransition {
        let prev_sig = (
            self.activity_end.is_some(),
            self.status.online,
            self.status.state.clone(),
            self.status.action_label.clone(),
            self.status.active_secs,
            self.status.process_count,
        );

        let mut should_wake_usage = false;

        if running_pids == 0 {
            self.status = GeminiDesktopStatus::offline(now_ts);
            self.has_baseline = false;
            self.prev_net_svc_bytes = 0;
            self.active_streak = 0;
            self.first_streak_ts = None;
            self.run_started_ts = None;
            self.last_active_ts = 0.0;
        } else if !self.has_baseline {
            // 离线 -> 在线首帧仅建立基线，避免历史累计字节触发误报脉冲
            self.has_baseline = true;
            self.prev_net_svc_bytes = net_svc_bytes;
            self.active_streak = 0;
            self.first_streak_ts = None;
            self.run_started_ts = None;
            self.last_active_ts = 0.0;
            self.status = GeminiDesktopStatus {
                online: true,
                state: "idle".to_string(),
                action_label: "桌面端在线".to_string(),
                active_secs: 0,
                process_count: running_pids,
                updated_at: now_ts,
            };
        } else {
            // saturating_sub 同时防范 NetworkService 子进程重启导致的计数回退
            let net_delta = net_svc_bytes.saturating_sub(self.prev_net_svc_bytes);
            self.prev_net_svc_bytes = net_svc_bytes;

            let is_active = net_delta >= ACTIVE_NET_SVC_DELTA_BYTES;

            let mut next_state = self.status.state.clone();
            if next_state == "offline" {
                next_state = "idle".to_string();
            }

            if is_active {
                if self.active_streak == 0 {
                    self.first_streak_ts = Some(now_ts);
                }
                self.active_streak = self.active_streak.saturating_add(1);
                self.last_active_ts = now_ts;
                if next_state != "running" && self.active_streak >= REQUIRED_ACTIVE_STREAK {
                    next_state = "running".to_string();
                    self.run_started_ts = self.first_streak_ts.or(Some(now_ts));
                }
            } else if next_state != "running" {
                self.active_streak = 0;
                self.first_streak_ts = None;
            }

            let mut active_secs = 0_u64;
            if next_state == "running" {
                if (now_ts - self.last_active_ts) > RUNNING_HOLD_SECS {
                    let run_dur = self
                        .run_started_ts
                        .map(|s| (now_ts - s).max(0.0))
                        .unwrap_or(0.0);
                    next_state = "idle".to_string();
                    self.active_streak = 0;
                    self.first_streak_ts = None;
                    self.run_started_ts = None;
                    if run_dur >= MIN_RUN_SECS_FOR_WAKE
                        && (self.last_wake_ts <= 0.0
                            || (now_ts - self.last_wake_ts) >= WAKE_COOLDOWN_SECS)
                    {
                        self.last_wake_ts = now_ts;
                        should_wake_usage = true;
                    }
                } else {
                    active_secs = self
                        .run_started_ts
                        .map(|s| (now_ts - s).max(0.0).floor() as u64)
                        .unwrap_or(0);
                }
            }

            let action_label = if next_state == "running" {
                "桌面端活跃".to_string()
            } else {
                "桌面端在线".to_string()
            };

            self.status = GeminiDesktopStatus {
                online: true,
                state: next_state,
                action_label,
                active_secs,
                process_count: running_pids,
                updated_at: now_ts,
            };
        }

        if !self.status.online || self.status.state == "running" {
            self.activity_end = None;
        } else if prev_sig.2 == "running" {
            self.activity_end = Some(now_ts);
        } else if self.activity_end.is_some_and(|at| !(0.0..=crate::providers::antigravity::WORK_DONE_SECS).contains(&(now_ts-at))) {
            self.activity_end = None;
        }
        let new_sig = (
            self.activity_end.is_some(),
            self.status.online,
            self.status.state.clone(),
            self.status.action_label.clone(),
            self.status.active_secs,
            self.status.process_count,
        );

        GeminiDesktopTransition {
            status: self.status.clone(),
            changed: prev_sig != new_sig,
            should_wake_usage,
        }
    }
}

#[cfg(windows)]
fn cached_net_svc_pid() -> &'static Mutex<Option<u32>> {
    static CACHE: OnceLock<Mutex<Option<u32>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

#[cfg(windows)]
pub fn sample_os_process() -> GeminiDesktopSample {
    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
    const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005_u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC000_0023_u32 as i32;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct PROCESSENTRY32W {
        dwSize: u32,
        cntUsage: u32,
        th32ProcessID: u32,
        th32DefaultHeapID: usize,
        th32ModuleID: u32,
        cntThreads: u32,
        th32ParentProcessID: u32,
        pcPriClassBase: i32,
        dwFlags: u32,
        szExeFile: [u16; 260],
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct IO_COUNTERS {
        ReadOperationCount: u64,
        WriteOperationCount: u64,
        OtherOperationCount: u64,
        ReadTransferCount: u64,
        WriteTransferCount: u64,
        OtherTransferCount: u64,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    struct UNICODE_STRING {
        Length: u16,
        MaximumLength: u16,
        Buffer: *const u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> isize;
        fn Process32FirstW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
        fn Process32NextW(h_snapshot: isize, lppe: *mut PROCESSENTRY32W) -> i32;
        fn OpenProcess(dw_desired_access: u32, b_inherit_handle: i32, dw_process_id: u32) -> isize;
        fn GetProcessIoCounters(h_process: isize, lp_io_counters: *mut IO_COUNTERS) -> i32;
        fn CloseHandle(h_object: isize) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryInformationProcess(
            process_handle: isize,
            process_information_class: u32,
            process_information: *mut u8,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    unsafe fn is_network_service_pid(pid: u32) -> bool {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // 使用 u64 切片保证 UNICODE_STRING 对齐
        let mut buf: Vec<u64> = vec![0u64; 512];
        let mut ret_len: u32 = 0;
        let mut status = NtQueryInformationProcess(
            handle,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr() as *mut u8,
            (buf.len() * std::mem::size_of::<u64>()) as u32,
            &mut ret_len,
        );
        if (status == STATUS_INFO_LENGTH_MISMATCH
            || status == STATUS_BUFFER_OVERFLOW
            || status == STATUS_BUFFER_TOO_SMALL)
            && ret_len > 0
        {
            let words = (ret_len as usize).div_ceil(std::mem::size_of::<u64>()) + 2;
            buf.resize(words, 0u64);
            ret_len = 0;
            status = NtQueryInformationProcess(
                handle,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr() as *mut u8,
                (buf.len() * std::mem::size_of::<u64>()) as u32,
                &mut ret_len,
            );
        }
        let matched = if status >= 0 && buf.len() * std::mem::size_of::<u64>() >= std::mem::size_of::<UNICODE_STRING>() {
            let base_addr = buf.as_ptr() as usize;
            let end_addr = base_addr + buf.len() * std::mem::size_of::<u64>();
            let us = &*(buf.as_ptr() as *const UNICODE_STRING);
            let ptr_addr = us.Buffer as usize;
            let byte_len = us.Length as usize;
            if ptr_addr != 0
                && byte_len > 0
                && byte_len % 2 == 0
                && ptr_addr >= base_addr
                && ptr_addr.saturating_add(byte_len) <= end_addr
            {
                let wide = std::slice::from_raw_parts(us.Buffer, byte_len / 2);
                let cmdline = String::from_utf16_lossy(wide);
                cmdline.to_ascii_lowercase().contains("network.mojom.networkservice")
            } else {
                false
            }
        } else {
            false
        };
        CloseHandle(handle);
        matched
    }

    let mut gemini_pids: Vec<u32> = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == 0 || snap == INVALID_HANDLE_VALUE {
            return GeminiDesktopSample::default();
        }

        let mut entry = std::mem::zeroed::<PROCESSENTRY32W>();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let nul_idx = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..nul_idx]);
                if exe.eq_ignore_ascii_case("Gemini.exe") {
                    gemini_pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }

        CloseHandle(snap);
    }

    if gemini_pids.is_empty() {
        if let Ok(mut g) = cached_net_svc_pid().lock() {
            *g = None;
        }
        return GeminiDesktopSample::default();
    }

    let mut target_pid = cached_net_svc_pid()
        .lock()
        .ok()
        .and_then(|g| *g)
        .filter(|pid| gemini_pids.contains(pid));

    if target_pid.is_none() {
        for &pid in &gemini_pids {
            if unsafe { is_network_service_pid(pid) } {
                target_pid = Some(pid);
                break;
            }
        }
        if let Ok(mut g) = cached_net_svc_pid().lock() {
            *g = target_pid;
        }
    }

    let mut net_svc_bytes = 0_u64;
    if let Some(pid) = target_pid {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle != 0 && handle != INVALID_HANDLE_VALUE {
                let mut io = std::mem::zeroed::<IO_COUNTERS>();
                if GetProcessIoCounters(handle, &mut io) != 0 {
                    net_svc_bytes = io.OtherTransferCount;
                }
                CloseHandle(handle);
            } else if let Ok(mut g) = cached_net_svc_pid().lock() {
                *g = None;
            }
        }
    }

    GeminiDesktopSample {
        process_count: gemini_pids.len(),
        net_svc_bytes,
    }
}

#[cfg(not(windows))]
pub fn sample_os_process() -> GeminiDesktopSample {
    GeminiDesktopSample::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_baseline_does_not_false_trigger_running() {
        let mut mon = GeminiDesktopMonitor::new();
        let t = mon.step_with_sample(5, 500_000, 100.0);
        assert!(t.status.online);
        assert_eq!(t.status.state, "idle");
        assert_eq!(t.status.action_label, "桌面端在线");
        assert_eq!(t.status.active_secs, 0);
        assert!(!t.should_wake_usage);
        assert!(t.changed);
    }

    #[test]
    fn test_background_noise_and_single_focus_spike_filtered_out() {
        let mut mon = GeminiDesktopMonitor::new();
        mon.step_with_sample(5, 100_000, 100.0);

        // 打字/侧栏噪点 8,192B/s（低于 12,288B/s 阈值）
        let t_noise = mon.step_with_sample(5, 108_192, 101.0);
        assert_eq!(t_noise.status.state, "idle");
        assert!(!t_noise.should_wake_usage);

        // 单秒切窗口焦点尖峰 18KB -> streak=1，仍保持 idle
        let t_spike = mon.step_with_sample(5, 126_192, 102.0);
        assert_eq!(t_spike.status.state, "idle");
        assert!(!t_spike.should_wake_usage);

        // 下一秒归零 -> streak 清零
        let t_back = mon.step_with_sample(5, 126_192, 103.0);
        assert_eq!(t_back.status.state, "idle");
        assert!(!t_back.should_wake_usage);
    }

    #[test]
    fn test_consecutive_active_ticks_start_at_first_streak_ts() {
        let mut mon = GeminiDesktopMonitor::new();
        mon.step_with_sample(5, 10_000, 100.0);

        // tick 1 (t=101): +15KB -> streak=1, first_streak_ts=101, 仍 idle
        let t1 = mon.step_with_sample(5, 25_000, 101.0);
        assert_eq!(t1.status.state, "idle");

        // tick 2 (t=102): +25KB -> streak=2, running, active_secs 从 first_streak_ts 起算 == 1s
        let t2 = mon.step_with_sample(5, 50_000, 102.0);
        assert_eq!(t2.status.state, "running");
        assert_eq!(t2.status.action_label, "桌面端活跃");
        assert_eq!(t2.status.active_secs, 1);
        assert!(t2.changed);

        // tick 3 (t=103): +15KB -> active_secs == 2s
        let t3 = mon.step_with_sample(5, 65_000, 103.0);
        assert_eq!(t3.status.state, "running");
        assert_eq!(t3.status.active_secs, 2);

        let pool = mon.to_pool_live_state().expect("online pool state");
        assert_eq!(pool.pool, "gem");
        assert_eq!(pool.top_state, "running");
        assert_eq!(pool.running_count, 1);
        assert_eq!(pool.top_action, "桌面端活跃");
        assert_eq!(pool.tooltip_lines, vec!["Gemini 桌面端活跃".to_string()]);
    }

    #[test]
    fn test_thinking_pause_tolerated_and_second_prompt_restarts_timer() {
        let mut mon = GeminiDesktopMonitor::new();
        mon.step_with_sample(5, 0, 100.0);

        // 第一轮活跃：t=101, t=102 触发 running (active_secs=1)，t=103 继续 (active_secs=2)
        mon.step_with_sample(5, 16_000, 101.0);
        let r1 = mon.step_with_sample(5, 32_000, 102.0);
        assert_eq!(r1.status.state, "running");
        assert_eq!(r1.status.active_secs, 1);
        mon.step_with_sample(5, 48_000, 103.0);

        // t=108: 思考停顿（5.0s <= 6.0s），不得提前切回 idle
        let p1 = mon.step_with_sample(5, 48_000, 108.0);
        assert_eq!(p1.status.state, "running");
        assert_eq!(p1.status.active_secs, 7);

        // t=110: 停顿 7.0s > 6.0s -> 回到 idle，active_secs 归 0，触发一次唤醒
        let done = mon.step_with_sample(5, 48_000, 110.0);
        assert_eq!(done.status.state, "idle");
        assert_eq!(mon.to_pool_live_state().unwrap().top_state,"just_done");
        assert_eq!(done.status.active_secs, 0);
        assert!(done.should_wake_usage);

        // 第二轮活跃（t=120, t=121）必须从 1s 重新计时，绝不累加第一轮时长
        mon.step_with_sample(5, 64_000, 120.0);
        let r2 = mon.step_with_sample(5, 80_000, 121.0);
        assert_eq!(r2.status.state, "running");
        assert_eq!(mon.to_pool_live_state().unwrap().top_state,"running");
        assert_eq!(r2.status.active_secs, 1);

        // 第二轮结束仍在 45s 冷却期内 -> should_wake_usage 为 false
        let done2 = mon.step_with_sample(5, 80_000, 128.0);
        assert_eq!(done2.status.state, "idle");
        assert_eq!(done2.status.active_secs, 0);
        assert!(!done2.should_wake_usage);
        assert!(mon.step_with_sample(5, 80_000, 189.0).changed);
        assert_eq!(mon.to_pool_live_state().unwrap().top_state,"idle");
    }

    #[test]
    fn test_process_exit_resets_to_offline() {
        let mut mon = GeminiDesktopMonitor::new();
        mon.step_with_sample(5, 1_000, 100.0);
        mon.step_with_sample(5, 20_000, 101.0);
        mon.step_with_sample(5, 40_000, 102.0);
        assert_eq!(mon.status().state, "running");

        let off = mon.step_with_sample(0, 0, 103.0);
        assert!(!off.status.online);
        assert_eq!(off.status.state, "offline");
        assert_eq!(off.status.active_secs, 0);
        assert_eq!(off.status.process_count, 0);
        assert!(!off.should_wake_usage);
        assert!(mon.to_pool_live_state().is_none());
    }
}
