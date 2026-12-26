//! 刷新调度纯逻辑：每池独立节奏、前台感知提速、固定间隔与失败退避。
//!
//! 该模块不依赖 Tauri/Windows API，便于单测覆盖。

use std::collections::HashSet;

pub const TARGET_GEM: u8 = 1 << 0;
pub const TARGET_AGY: u8 = 1 << 1;
pub const TARGET_STUDIO: u8 = 1 << 2;
pub const TARGET_CODEX: u8 = 1 << 3;
pub const TARGETS: [u8; 4] = [TARGET_GEM, TARGET_AGY, TARGET_STUDIO, TARGET_CODEX];

/// 离席判定：系统级键鼠无输入满 5 分钟（且没有匹配的 AI 前台窗口豁免）。
pub const AWAY_IDLE_SECS: u64 = 300;
/// 前台匹配且输入空闲低于该值，视为“正在使用”，进入 33–45s 快速档。
pub const FOREGROUND_ACTIVE_IDLE_SECS: u64 = 120;
/// 离开匹配前台后的粘滞宽限期（覆盖“发起生成后立刻切走/最小化”）。
pub const FOREGROUND_STICKY_SECS: f64 = 90.0;
/// 从离席归来时的立即补刷门槛（与既有逻辑一致）。
pub const RETURN_MIN_ELAPSED_SECS: f64 = 45.0;

#[derive(Clone, Debug, Default)]
pub struct PoolState {
    pub last_refresh_ts: f64,
    pub last_fg_seen_ts: f64,
    pub unchanged_rounds: u32,
    pub last_fingerprint: Option<String>,
}

#[derive(Default)]
pub struct RefreshSchedulerState {
    pub gem: PoolState,
    pub agy: PoolState,
    pub studio: PoolState,
    pub codex: PoolState,
    pub was_away: bool,
    pub triggered_reset_ts: HashSet<i64>,
    pub backoff_failures: u32,
    pub backoff_until_ts: f64,
    /// 遇锁时排队的手动刷新掩码（结束后补刷一次）。
    pub pending_targets: u8,
    /// 最近一次采样的前台匹配掩码（仅供设置页状态展示）。
    pub last_fg_mask: u8,
}

impl RefreshSchedulerState {
    pub fn pool(&self, target: u8) -> Option<&PoolState> {
        match target {
            TARGET_GEM => Some(&self.gem),
            TARGET_AGY => Some(&self.agy),
            TARGET_STUDIO => Some(&self.studio),
            TARGET_CODEX => Some(&self.codex),
            _ => None,
        }
    }

    pub fn pool_mut(&mut self, target: u8) -> Option<&mut PoolState> {
        match target {
            TARGET_GEM => Some(&mut self.gem),
            TARGET_AGY => Some(&mut self.agy),
            TARGET_STUDIO => Some(&mut self.studio),
            TARGET_CODEX => Some(&mut self.codex),
            _ => None,
        }
    }

    /// 记录匹配前台的 W 组池子最近可见时间（用于离开前台后的粘滞宽限）。
    pub fn note_foreground(&mut self, now: f64, fg_mask: u8) {
        self.last_fg_mask = fg_mask;
        for target in TARGETS {
            if fg_mask & target != 0 {
                if let Some(pool) = self.pool_mut(target) {
                    pool.last_fg_seen_ts = now;
                }
            }
        }
    }

    pub fn enqueue_pending(&mut self, mask: u8) {
        self.pending_targets |= mask;
    }

    pub fn take_pending(&mut self) -> u8 {
        let m = self.pending_targets;
        self.pending_targets = 0;
        m
    }

    pub fn reset_backoff(&mut self) {
        self.backoff_failures = 0;
        self.backoff_until_ts = 0.0;
    }
}

pub fn jitter_hash(seed: u64) -> u64 {
    let mut x = seed.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

pub fn fixed_interval_with_jitter(base_secs: i64, seed: u64) -> f64 {
    let base = base_secs.max(60) as f64;
    let max_jitter = (base * 0.10).min(60.0).round() as u64;
    if max_jitter == 0 {
        return base;
    }
    let span = max_jitter * 2 + 1;
    let offset = (jitter_hash(seed) % span) as f64 - (max_jitter as f64);
    (base + offset).max(30.0)
}

/// W 组（网页型）自适应节奏：
/// - 匹配前台 + 输入未空闲 → 33–45s；
/// - 匹配前台但输入已离席 → 豁免降到 10 分钟，保持 105–135s；
/// - 离开前台后粘滞期内且未离席 → 33–45s；
/// - 不匹配且离席 → 555–645s；
/// - 其余按数值变化活跃档 / 平稳档。
pub fn adaptive_interval_with_foreground(
    unchanged_rounds: u32,
    idle_secs: u64,
    seed: u64,
    fg_matched: bool,
    fg_recent: bool,
) -> f64 {
    let x = jitter_hash(seed);
    let fast = (33 + (x % 13)) as f64;
    let active = (39 + (x % 13)) as f64;
    let steady = (105 + (x % 31)) as f64;
    let away = (555 + (x % 91)) as f64;

    if fg_matched && idle_secs < FOREGROUND_ACTIVE_IDLE_SECS {
        fast
    } else if fg_matched {
        if unchanged_rounds < 2 && idle_secs < AWAY_IDLE_SECS {
            active
        } else {
            steady
        }
    } else if idle_secs >= AWAY_IDLE_SECS {
        away
    } else if unchanged_rounds < 2 {
        active
    } else if fg_recent {
        fast
    } else {
        steady
    }
}

/// 计算接下来到期需要刷新的来源掩码。
///
/// 规则：
/// - 失败退避期内不触发任何自动刷新；
/// - 重置补刷优先（且与旧版一致，即便“仅手动”也会触发一次）；
/// - “仅手动”模式下定时器不触发；
/// - 每池独立计时，使用各自上次刷新时间与指纹变化计数；
/// - 离席归来且距上次刷新 ≥45s 时立即补刷该池。
pub fn compute_due_mask(
    sched: &mut RefreshSchedulerState,
    now: f64,
    cfg_enabled_mask: u8,
    refresh_seconds: i64,
    reset_due: bool,
    idle_secs: u64,
    fg_mask: u8,
) -> u8 {
    if cfg_enabled_mask == 0 {
        return 0;
    }
    if now < sched.backoff_until_ts {
        return 0;
    }
    if reset_due {
        return cfg_enabled_mask;
    }
    if refresh_seconds == 0 {
        return 0;
    }

    let mut due = 0u8;
    for target in TARGETS {
        if cfg_enabled_mask & target == 0 {
            continue;
        }
        // W 组（Gemini Web / AI Studio）与 L 组（Antigravity 网页端补充触发）在命中前台时均可提速；
        // Antigravity 桌面端本地落盘遥测仍独立按 1s 扫描驱动，二者取最早到期。
        let fg_matched = fg_mask & target != 0;
        let Some(pool) = sched.pool(target) else {
            continue;
        };
        let elapsed = now - pool.last_refresh_ts;
        if pool.last_refresh_ts <= 0.0 {
            due |= target;
            continue;
        }
        if sched.was_away && idle_secs < 60 && elapsed >= RETURN_MIN_ELAPSED_SECS {
            due |= target;
            continue;
        }
        let seed = (pool.last_refresh_ts as u64)
            ^ ((pool.unchanged_rounds as u64) << 16)
            ^ ((target as u64) << 40);
        let target_secs = if refresh_seconds > 0 {
            fixed_interval_with_jitter(refresh_seconds, seed)
        } else {
            let fg_recent = pool.last_fg_seen_ts > 0.0
                && (now - pool.last_fg_seen_ts) <= FOREGROUND_STICKY_SECS;
            adaptive_interval_with_foreground(
                pool.unchanged_rounds,
                idle_secs,
                seed,
                fg_matched,
                fg_recent,
            )
        };
        if elapsed >= target_secs {
            due |= target;
        }
    }

    if due != 0 && sched.was_away && idle_secs < 60 {
        sched.was_away = false;
    }
    let any_fg = fg_mask & (TARGET_GEM | TARGET_AGY | TARGET_STUDIO | TARGET_CODEX) != 0;
    sched.was_away = idle_secs >= AWAY_IDLE_SECS && !any_fg;
    due
}

/// 根据本次实际刷新的来源掩码，更新每池的时间戳与指纹变化计数。
pub fn record_success(
    sched: &mut RefreshSchedulerState,
    now: f64,
    targets: u8,
    track_activity: bool,
    fingerprints: &[(u8, String)],
) {
    for target in TARGETS {
        if targets & target == 0 {
            continue;
        }
        if let Some(pool) = sched.pool_mut(target) {
            pool.last_refresh_ts = now;
            if track_activity {
                if let Some((_, fp)) = fingerprints.iter().find(|(t, _)| *t == target) {
                    if let Some(prev) = &pool.last_fingerprint {
                        if prev == fp {
                            pool.unchanged_rounds = pool.unchanged_rounds.saturating_add(1);
                        } else {
                            pool.unchanged_rounds = 0;
                        }
                    } else {
                        pool.unchanged_rounds = 0;
                    }
                    pool.last_fingerprint = Some(fp.clone());
                }
            }
        }
    }
}

pub fn record_failure(sched: &mut RefreshSchedulerState, now: f64) {
    sched.backoff_failures = sched.backoff_failures.saturating_add(1);
    let backoff_secs = match sched.backoff_failures {
        1 => 300.0,
        2 => 900.0,
        _ => 1800.0,
    };
    sched.backoff_until_ts = now + backoff_secs;
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: u8 = TARGET_GEM | TARGET_AGY | TARGET_STUDIO | TARGET_CODEX;

    #[test]
    fn adaptive_ranges_match_baseline() {
        for i in 0..200u64 {
            let active = adaptive_interval_with_foreground(0, 0, i, false, false);
            assert!((39.0..=51.0).contains(&active), "active {active}");
            let steady = adaptive_interval_with_foreground(2, 0, i, false, false);
            assert!((105.0..=135.0).contains(&steady), "steady {steady}");
            let away = adaptive_interval_with_foreground(0, 300, i, false, false);
            assert!((555.0..=645.0).contains(&away), "away {away}");
        }
    }

    #[test]
    fn fixed_ranges_and_jitter() {
        for i in 0..200u64 {
            let m1 = fixed_interval_with_jitter(60, i);
            assert!((54.0..=66.0).contains(&m1));
            let m5 = fixed_interval_with_jitter(300, i);
            assert!((270.0..=330.0).contains(&m5));
            let m20 = fixed_interval_with_jitter(1200, i);
            assert!((1140.0..=1260.0).contains(&m20));
        }
    }

    #[test]
    fn foreground_fast_and_away_exemption() {
        for i in 0..200u64 {
            let fast = adaptive_interval_with_foreground(5, 10, i, true, true);
            assert!((33.0..=45.0).contains(&fast), "fast {fast}");
            // 匹配前台但人已离席：豁免降到 10 分钟，保持平稳档
            let hold = adaptive_interval_with_foreground(5, 400, i, true, true);
            assert!((105.0..=135.0).contains(&hold), "hold {hold}");
            // 不匹配前台且离席：10 分钟档
            let away = adaptive_interval_with_foreground(5, 400, i, false, false);
            assert!((555.0..=645.0).contains(&away), "away {away}");
            // 离开前台但仍在粘滞期、未离席：继续快速档
            let sticky = adaptive_interval_with_foreground(5, 20, i, false, true);
            assert!((33.0..=45.0).contains(&sticky), "sticky {sticky}");
        }
    }

    #[test]
    fn reset_and_manual_semantics() {
        let mut s = RefreshSchedulerState::default();
        assert_eq!(
            compute_due_mask(&mut s, 100.0, ALL, 0, true, 0, 0),
            ALL
        );
        assert_eq!(
            compute_due_mask(&mut s, 100.0, ALL, 0, false, 0, 0),
            0
        );
        s.backoff_until_ts = 200.0;
        assert_eq!(
            compute_due_mask(&mut s, 100.0, ALL, 60, true, 0, 0),
            0
        );
    }

    #[test]
    fn per_pool_due_is_independent() {
        let mut s = RefreshSchedulerState::default();
        s.gem.last_refresh_ts = 100.0;
        s.gem.unchanged_rounds = 5;
        s.agy.last_refresh_ts = 160.0;
        s.agy.unchanged_rounds = 5;
        s.studio.last_refresh_ts = 100.0;
        s.studio.unchanged_rounds = 5;
        // 仅 gem 距上次已超过平稳档（105–135s），agy 仅 45s 尚未到期
        let due = compute_due_mask(&mut s, 250.0, ALL, -1, false, 0, 0);
        assert!(due & TARGET_GEM != 0);
        assert!(due & TARGET_AGY == 0);
    }

    #[test]
    fn record_success_updates_only_target_and_fingerprint() {
        let mut s = RefreshSchedulerState::default();
        let fps = vec![
            (TARGET_GEM, "g1".to_string()),
            (TARGET_STUDIO, "s1".to_string()),
        ];
        record_success(&mut s, 1000.0, TARGET_GEM | TARGET_STUDIO, true, &fps);
        assert_eq!(s.gem.last_refresh_ts, 1000.0);
        assert_eq!(s.studio.last_refresh_ts, 1000.0);
        assert_eq!(s.agy.last_refresh_ts, 0.0);
        assert_eq!(s.gem.unchanged_rounds, 0);
        record_success(&mut s, 1100.0, TARGET_GEM, true, &fps);
        assert_eq!(s.gem.unchanged_rounds, 1);
        assert_eq!(s.studio.last_refresh_ts, 1000.0);
        // 不追踪活跃度（例如 AGY 定向刷新）只更新时间戳
        record_success(&mut s, 1200.0, TARGET_AGY, false, &[]);
        assert_eq!(s.agy.last_refresh_ts, 1200.0);
        assert_eq!(s.agy.unchanged_rounds, 0);
    }

    #[test]
    fn mask_smoke() {
        assert_eq!(TARGET_GEM | TARGET_AGY | TARGET_STUDIO | TARGET_CODEX, ALL);
    }

    #[test]
    fn foreground_fast_only_accelerates_matched_pool() {
        let mut s = RefreshSchedulerState::default();
        s.gem.last_refresh_ts = 100.0;
        s.gem.unchanged_rounds = 5;
        s.agy.last_refresh_ts = 100.0;
        s.agy.unchanged_rounds = 5;
        s.studio.last_refresh_ts = 100.0;
        s.studio.unchanged_rounds = 5;
        // 前台匹配 Gemini 且已过快速档上限（45s）：只有 Gemini 到期
        let due = compute_due_mask(&mut s, 145.0, ALL, -1, false, 0, TARGET_GEM);
        assert!(due & TARGET_GEM != 0);
        assert!(due & TARGET_AGY == 0);
        assert!(due & TARGET_STUDIO == 0);
        // Antigravity 网页命中前台时（作为补充触发）同样可进入 33–45s 档
        let mut s2 = RefreshSchedulerState::default();
        s2.agy.last_refresh_ts = 100.0;
        s2.agy.unchanged_rounds = 5;
        let due2 = compute_due_mask(&mut s2, 145.0, TARGET_AGY, -1, false, 0, TARGET_AGY);
        assert!(due2 & TARGET_AGY != 0);
    }

    #[test]
    fn foreground_sticky_grace_after_leaving() {
        let mut s = RefreshSchedulerState::default();
        s.studio.last_refresh_ts = 100.0;
        s.studio.unchanged_rounds = 5;
        s.note_foreground(130.0, TARGET_STUDIO);
        // 离开前台 15s 仍在粘滞期：到快速档上限 45s 时进入 33–45s 档
        let due = compute_due_mask(&mut s, 145.0, TARGET_STUDIO, -1, false, 0, 0);
        assert!(due & TARGET_STUDIO != 0);
        // 离开超过粘滞期（>90s）：距上次刷新 50s 时既不在快速档也不在平稳档，不应触发
        let mut s2 = RefreshSchedulerState::default();
        s2.studio.last_refresh_ts = 100.0;
        s2.studio.unchanged_rounds = 5;
        s2.note_foreground(30.0, TARGET_STUDIO);
        let due2 = compute_due_mask(&mut s2, 150.0, TARGET_STUDIO, -1, false, 0, 0);
        assert_eq!(due2, 0);
    }

    #[test]
    fn foreground_match_exempts_away_downgrade() {
        let mut s = RefreshSchedulerState::default();
        s.gem.last_refresh_ts = 100.0;
        s.gem.unchanged_rounds = 5;
        // 人在 Gemini 前台但 400s 无键鼠输入：保持平稳档（105–135s），而不是离席档（555–645s）
        let due = compute_due_mask(&mut s, 240.0, TARGET_GEM, -1, false, 400, TARGET_GEM);
        assert!(due & TARGET_GEM != 0);
        assert!(!s.was_away);
        // 不在匹配前台且离席：555–645s 内不触发
        let mut s2 = RefreshSchedulerState::default();
        s2.gem.last_refresh_ts = 100.0;
        s2.gem.unchanged_rounds = 5;
        let due2 = compute_due_mask(&mut s2, 400.0, TARGET_GEM, -1, false, 400, 0);
        assert_eq!(due2, 0);
        assert!(s2.was_away);
    }
}
