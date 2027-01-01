#[cfg(target_os = "windows")]
use crate::dxgi_capture;
#[cfg(target_os = "windows")]
use crate::window_ops;
use crate::{
    api_client, cdp, collect_enabled_reset_ts, enabled_refresh_mask, enqueue_toast, foreground,
    get_user_idle_secs, merge_local_work, providers, run_agy_targeted_refresh,
    run_refresh_inner, try_sync_pricing, turn_log, workbuddy_telemetry, AppState,
};
use crate::scheduler::{compute_due_mask, TARGET_GEM};
#[cfg(target_os = "windows")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
#[cfg(target_os = "windows")]
use tauri::WebviewWindow;
use tauri::{AppHandle, Emitter};
#[cfg(target_os = "windows")]
use tauri::Manager;

pub(crate) fn spawn_core_tasks(app: &AppHandle, state: &Arc<AppState>) {
    // 2. 启动 15s 后独立执行一次低频 WAL checkpoint（避免干扰首屏启动）
    let wal_init_dir = state.data_dir.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let _ = turn_log::checkpoint_turns_db_wal(&wal_init_dir, 1_048_576);
        })
        .await;
    });

    // 3. 后台启动清理 & 定时刷新任务
    let app_bg = app.clone();
    let state_bg = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let init_dir = state_bg.data_dir.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            cdp::cleanup_orphan_headless(&init_dir);
            cdp::prune_browser_profile(&init_dir);
        })
        .await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        if !state_bg.debug_mock_active.load(Ordering::SeqCst)
            && !state_bg.login_watching.load(Ordering::SeqCst)
        {
            let start_mask = state_bg
                .config
                .lock()
                .map(|c| enabled_refresh_mask(&c))
                .unwrap_or(0);
            let _ = run_refresh_inner(&app_bg, &state_bg, start_mask, false).await;
        }

        let mut last_wal_ckpt = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if state_bg.debug_mock_active.load(Ordering::SeqCst)
                || state_bg.login_watching.load(Ordering::SeqCst)
                || state_bg.refreshing.load(Ordering::SeqCst)
            {
                continue;
            }
            if last_wal_ckpt.elapsed() >= Duration::from_secs(1800)
                && !state_bg.refreshing.load(Ordering::Relaxed)
            {
                last_wal_ckpt = Instant::now();
                let ckpt_dir = state_bg.data_dir.clone();
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    let _ = turn_log::checkpoint_turns_db_wal(&ckpt_dir, 1_048_576);
                })
                .await;
            }

            let now = api_client::now_unix_secs();
            let (cfg_g, cache_g) = {
                let cfg_g = state_bg
                    .config
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                let cache_g = state_bg
                    .cache
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_default();
                (cfg_g, cache_g)
            };
            let enabled_mask = enabled_refresh_mask(&cfg_g);
            let reset_candidates = collect_enabled_reset_ts(&cfg_g, &cache_g);

            let due_mask = {
                let mut sched = match state_bg.refresh_sched.lock() {
                    Ok(g) => g,
                    Err(_) => continue,
                };
                let mut reset_due = false;
                for rts in reset_candidates {
                    if rts > 0.0 {
                        let past = now - rts;
                        if (3.0..=60.0).contains(&past) {
                            let key = rts.round() as i64;
                            if sched.triggered_reset_ts.insert(key) {
                                reset_due = true;
                            }
                        }
                    }
                }
                let idle_secs = get_user_idle_secs();
                // 仅智能自适应模式采样前台窗口；固定间隔与仅手动不套用前台规则
                let fg_mask = if cfg_g.refresh_seconds < 0 {
                    foreground::current_match_mask() & enabled_mask
                } else {
                    0
                };
                sched.note_foreground(now, fg_mask);
                compute_due_mask(
                    &mut sched,
                    now,
                    enabled_mask,
                    cfg_g.refresh_seconds,
                    reset_due,
                    idle_secs,
                    fg_mask,
                )
            };

            if due_mask != 0 {
                let _ = run_refresh_inner(&app_bg, &state_bg, due_mask, false).await;
            }
        }
    });

    // 3b. 事件驱动本机 Token 增量监听 & Antigravity 定向刷新
    let app_tel = app.clone();
    let state_tel = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let mut pending_agy_refresh_at: Option<f64> = None;
        let mut last_work_key: Option<(
            u32,
            u32,
            u32,
            u32,
            String,
            String,
            String,
            u64,
            Vec<(String, String, u32, u32, u32, u32, String, String, u64)>,
            Vec<String>,
        )> = None;
        let mut sleep_ms: u64 = 3000;
        let mut agy_watcher = crate::fs_watch::FsWakeWatcher::new();
        if let Some(ag_root) = std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| std::path::PathBuf::from(h).join(".gemini").join("antigravity"))
        {
            agy_watcher.watch_path(&ag_root, false);
            agy_watcher.watch_path(&ag_root.join("brain"), true);
        }
        let mut last_agy_scan_at = Instant::now() - Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
                _ = agy_watcher.notified() => {
                    let _ = agy_watcher.take_dirty();
                    let elapsed = last_agy_scan_at.elapsed();
                    if elapsed < Duration::from_millis(250) {
                        tokio::time::sleep(Duration::from_millis(250) - elapsed).await;
                    }
                }
            }
            last_agy_scan_at = Instant::now();
            if state_tel.config.lock().is_ok_and(|cfg| cfg.show_codex) {
                let local = Arc::clone(&state_tel);
                let _ = tauri::async_runtime::spawn_blocking(move || {
                    if let Ok(mut index) = local.codex_local.lock() {
                        index.poll_live();
                    }
                }).await;
            }
            let local_scan = Arc::clone(&state_tel);
            let scan_res = tauri::async_runtime::spawn_blocking(move || {
                let (delta, badges_opt, probe_ts, pending) = {
                    let Ok(mut tel) = local_scan.telemetry.lock() else {
                        return None;
                    };
                    let (delta, pending) = tel.scan_incremental_in_memory();
                    let badges = if delta.new_turns > 0 {
                        Some(tel.build_pool_badges())
                    } else {
                        None
                    };
                    let probe_ts = tel.needs_proc_tree_probe();
                    (delta, badges, probe_ts, pending)
                };
                let probed_proc = probe_ts.map(|cmd_ts| {
                    let res = providers::antigravity::proc_tree::probe_active_commands(cmd_ts);
                    (api_client::now_unix_secs(), res)
                });
                let summary = {
                    let Ok(mut tel) = local_scan.telemetry.lock() else {
                        return None;
                    };
                    if let Some((probed_at, ref procs)) = probed_proc {
                        tel.set_cached_proc_probe(probed_at, procs.clone());
                    }
                    if let Some((_, ref procs)) = probed_proc {
                        tel.live_work_summary_with_proc(procs.as_slice())
                    } else {
                        tel.live_work_summary()
                    }
                };
                Some((delta, badges_opt, summary, pending))
            })
            .await
            .ok()
            .flatten();
            if let Some((delta, badges_opt, mut summary, pending)) = scan_res {
                merge_local_work(&state_tel, &mut summary);
                sleep_ms = if summary.running_count > 0
                    || summary.attention_count > 0
                    || summary.just_done_count > 0
                {
                    500
                } else {
                    3000
                };
                if delta.new_turns > 0 {
                    if let Some(badges) = badges_opt {
                        let _ = app_tel.emit("telemetry-updated", &badges);
                    }
                    pending_agy_refresh_at = Some(api_client::now_unix_secs() + 2.5);
                }
                let mut per_pool_key: Vec<(
                    String,
                    String,
                    u32,
                    u32,
                    u32,
                    u32,
                    String,
                    String,
                    u64,
                )> = summary
                    .by_source
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.top_state.clone(),
                            v.running_count,
                            v.waiting_count,
                            v.stalled_count,
                            v.just_done_count,
                            v.top_action.clone(),
                            v.active_model.clone(),
                            v.burn_rate_tpm.round() as u64,
                        )
                    })
                    .collect();
                per_pool_key.sort();
                let tooltip_fingerprint: Vec<String> = summary
                    .tooltip_lines
                    .iter()
                    .map(|line| {
                        // 去掉末尾纯耗时秒数段（如 " · 12s" / " · 1m5s"），防止纯秒数变化高频刷 DOM
                        if let Some((head, tail)) = line.rsplit_once(" · ") {
                            let is_elapsed = !tail.is_empty()
                                && tail.ends_with('s')
                                && tail
                                    .chars()
                                    .all(|c| c.is_ascii_digit() || c == 'm' || c == 's');
                            if is_elapsed {
                                return head.to_string();
                            }
                        }
                        line.clone()
                    })
                    .collect();
                let work_key = (
                    summary.running_count,
                    summary.attention_count,
                    summary.just_done_count,
                    summary.error_streak_count,
                    summary.top_state.clone(),
                    summary.top_action.clone(),
                    summary.top_title.clone(),
                    summary.total_burn_rate_tpm.round() as u64,
                    per_pool_key,
                    tooltip_fingerprint,
                );
                let has_work_override = state_tel
                    .debug_work_override
                    .lock()
                    .map(|g| g.is_some())
                    .unwrap_or(false);
                if !has_work_override
                    && (delta.runtime_changed
                        || delta.new_turns > 0
                        || last_work_key.as_ref() != Some(&work_key))
                {
                    last_work_key = Some(work_key);
                    let _ = app_tel.emit("work-status-updated", &summary);
                }
                if pending.needs_flush() {
                    let local_flush = Arc::clone(&state_tel);
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        if let Ok(mut tel) = local_flush.telemetry.lock() {
                            tel.flush_persistence(pending);
                        }
                    })
                    .await;
                }
            }

            let Some(due_at) = pending_agy_refresh_at else {
                continue;
            };
            let now = api_client::now_unix_secs();
            if now < due_at {
                continue;
            }

            if state_tel.debug_mock_active.load(Ordering::SeqCst)
                || state_tel.login_watching.load(Ordering::SeqCst)
            {
                pending_agy_refresh_at = None;
                continue;
            }

            let (want_agy, is_manual_only) = state_tel
                .config
                .lock()
                .map(|c| (c.show_ag_gemini || c.show_ag_cg, c.refresh_seconds == 0))
                .unwrap_or((false, false));
            if !want_agy || is_manual_only {
                pending_agy_refresh_at = None;
                continue;
            }

            if state_tel.refreshing.load(Ordering::SeqCst) {
                continue;
            }

            let sched_state = state_tel
                .refresh_sched
                .lock()
                .map(|s| (s.backoff_until_ts, s.agy.last_refresh_ts))
                .unwrap_or((0.0, 0.0));
            if now < sched_state.0 {
                pending_agy_refresh_at = None;
                continue;
            }
            if sched_state.1 > 0.0 && (now - sched_state.1) < 10.0 {
                continue;
            }

            pending_agy_refresh_at = None;
            let _ = run_agy_targeted_refresh(&app_tel, &state_tel).await;
        }
    });

    // 3b2. WorkBuddy 本机只读遥测（事件唤醒 + 250ms 硬节流 + 5s 兜底 + 消耗防抖定向刷新云端账单）
    let app_wb = app.clone();
    let state_wb = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        let mut last_sig = String::new();
        let mut prev_credits: Option<f64> = None;
        let mut prev_requests: Option<u32> = None;
        let mut prev_working: u32 = 0;
        let mut pending_wb_billing_at: Option<Instant> = None;
        let mut last_wb_billing_sync_at: Option<Instant> = None;
        let mut wb_watcher = crate::fs_watch::FsWakeWatcher::new();
        if let Ok(wb) = state_wb.workbuddy.lock() {
            if let Some(root) = wb.root_dir() {
                wb_watcher.watch_path(root, false);
                wb_watcher.watch_path(&root.join("projects"), true);
            }
        }
        let mut last_wb_scan_at = Instant::now() - Duration::from_secs(1);
        loop {
            let sleep_dur = pending_wb_billing_at
                .map(|due| {
                    let cooled_due = last_wb_billing_sync_at
                        .map(|t| (t + Duration::from_secs(20)).max(due))
                        .unwrap_or(due);
                    cooled_due
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_secs(5))
                })
                .unwrap_or_else(|| Duration::from_secs(5));

            tokio::select! {
                _ = tokio::time::sleep(sleep_dur) => {}
                _ = wb_watcher.notified() => {
                    let _ = wb_watcher.take_dirty();
                    let elapsed = last_wb_scan_at.elapsed();
                    if elapsed < Duration::from_millis(250) {
                        tokio::time::sleep(Duration::from_millis(250) - elapsed).await;
                    }
                }
            }
            last_wb_scan_at = Instant::now();
            let (enabled, allow_auto_net) = state_wb
                .config
                .lock()
                .map(|c| (c.show_workbuddy, c.refresh_seconds != 0))
                .unwrap_or((false, false));
            if !enabled {
                pending_wb_billing_at = None;
                continue;
            }
            let local_wb = Arc::clone(&state_wb);
            let prev_sig = last_sig.clone();
            let scan_wb = tauri::async_runtime::spawn_blocking(move || {
                let Ok(mut wb) = local_wb.workbuddy.lock() else {
                    return None;
                };
                wb.scan();
                let sig = wb.signature();
                if sig != prev_sig {
                    Some((sig, Some(wb.summary())))
                } else {
                    Some((sig, None))
                }
            })
            .await
            .ok()
            .flatten();
            if let Some((sig, maybe_summary)) = scan_wb {
                if let Some(mut summary) = maybe_summary {
                    let pricing = state_wb
                        .telemetry
                        .lock()
                        .map(|t| t.get_pricing_info())
                        .unwrap_or_default();
                    workbuddy_telemetry::apply_pricing(&mut summary, &pricing);
                    last_sig = sig;
                    let _ = app_wb.emit("workbuddy-updated", &summary);

                    if prev_credits.is_none() {
                        prev_credits = Some(summary.total_credits);
                        prev_requests = Some(summary.total_requests);
                        prev_working = summary.working_sessions;
                    } else {
                        let credits_grew =
                            prev_credits.is_some_and(|p| summary.total_credits > p + 1e-6);
                        let reqs_grew =
                            prev_requests.is_some_and(|p| summary.total_requests > p);
                        let task_finished =
                            prev_working > 0 && summary.working_sessions < prev_working;
                        prev_credits = Some(summary.total_credits);
                        prev_requests = Some(summary.total_requests);
                        prev_working = summary.working_sessions;
                        if allow_auto_net && (credits_grew || reqs_grew || task_finished) {
                            pending_wb_billing_at =
                                Some(Instant::now() + Duration::from_millis(3500));
                        }
                    }
                }
            }

            if let Some(due) = pending_wb_billing_at {
                let now = Instant::now();
                let cooled_due = last_wb_billing_sync_at
                    .map(|t| (t + Duration::from_secs(20)).max(due))
                    .unwrap_or(due);
                if now >= cooled_due {
                    pending_wb_billing_at = None;
                    if allow_auto_net && !state_wb.wb_login_watching.load(Ordering::SeqCst) {
                        last_wb_billing_sync_at = Some(now);
                        let app_sync = app_wb.clone();
                        let state_sync = Arc::clone(&state_wb);
                        tauri::async_runtime::spawn(async move {
                            let _ = crate::commands::sync::sync_wb_billing(
                                &app_sync,
                                &state_sync,
                                true,
                            )
                            .await;
                        });
                    }
                }
            }
        }
    });

    // 3c. LiteLLM 费率：启动静默同步 + 运行期每 10 分钟检查 24h 续期（失败 30 分钟退避）
    let app_price = app.clone();
    let state_price = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let _ = try_sync_pricing(&app_price, &state_price).await;
        loop {
            tokio::time::sleep(Duration::from_secs(600)).await;
            let need = state_price
                .telemetry
                .lock()
                .map(|t| t.pricing_needs_sync())
                .unwrap_or(false);
            if need {
                let _ = try_sync_pricing(&app_price, &state_price).await;
            }
        }
    });

    // 3d. WorkBuddy 云端账单：启动同步一次 + 运行期每 30 分钟刷新（仅已登录会话）
    let app_wbb = app.clone();
    let state_wbb = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(6)).await;
        loop {
            let enabled = state_wbb
                .config
                .lock()
                .map(|c| c.show_workbuddy)
                .unwrap_or(false);
            if enabled {
                let _ = crate::commands::sync::sync_wb_billing(&app_wbb, &state_wbb, true).await;
            }
            tokio::time::sleep(Duration::from_secs(1800)).await;
        }
    });

    // 4. 空闲陪伴 60s 巡检任务
    let app_idle = app.clone();
    let state_idle = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let cfg = state_idle
                .config
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let payload = state_idle
                .bubble_engine
                .lock()
                .ok()
                .and_then(|mut eng| eng.on_idle_tick(&state_idle.data_dir, &cfg));
            if let Some(p) = payload {
                enqueue_toast(&app_idle, &state_idle, p, false);
            }
        }
    });
}

#[cfg(target_os = "windows")]
pub(crate) fn spawn_windows_watchers(
    app: &AppHandle,
    state: &Arc<AppState>,
    main_win: &WebviewWindow,
) {
    // 3 秒置顶守护 + 全屏自动避让线程
    let app_top = app.clone();
    let state_top = Arc::clone(state);
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(3));
        let Some(w_main) = app_top.get_webview_window("main") else {
            break;
        };
        let want_top = state_top
            .config
            .lock()
            .map(|c| c.always_on_top)
            .unwrap_or(true);
        if !want_top || !w_main.is_visible().unwrap_or(false) {
            continue;
        }
        let fs = window_ops::is_foreground_fullscreen(&app_top);
        state_top.temp_unpinned.store(fs, Ordering::Relaxed);
        let h_apply = app_top.clone();
        let _ = app_top.run_on_main_thread(move || {
            if let Some(wm) = h_apply.get_webview_window("main") {
                window_ops::set_window_topmost(&wm, !fs);
            }
            for lbl in ["toast", "detail", "insights"] {
                if let Some(w) = h_apply.get_webview_window(lbl) {
                    if w.is_visible().unwrap_or(false) {
                        window_ops::set_window_topmost(&w, !fs);
                    }
                }
            }
        });
    });

    // DXGI 事件驱动液态玻璃背景脏区探测（静止 0% CPU，不可用时回退 250ms 前台窗口探测）
    let app_glass = app.clone();
    let state_glass = Arc::clone(state);
    std::thread::spawn(move || {
        use windows_sys::Win32::Foundation::RECT;
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};
        let mut last_fg_state: Option<(isize, i32, i32, i32, i32)> = None;
        let mut last_emit_inst: Option<std::time::Instant> = None;
        loop {
            if app_glass.get_webview_window("main").is_none() {
                break;
            }
            let is_liquid_glass = state_glass
                .config
                .lock()
                .map(|c| c.window_material == "liquid_glass")
                .unwrap_or(false);
            if !is_liquid_glass || state_glass.taking_screenshot.load(Ordering::SeqCst) {
                last_fg_state = None;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            let all_wins = app_glass.webview_windows();
            let mut visible_wins: Vec<(String, WebviewWindow)> = Vec::new();
            let mut win_rects: Vec<(i32, i32, i32, i32)> = Vec::new();
            for (lbl, w) in &all_wins {
                if w.is_visible().unwrap_or(false) {
                    if let (Ok(pos), Ok(sz)) = (w.outer_position(), w.outer_size()) {
                        if sz.width > 0 && sz.height > 0 {
                            win_rects.push((
                                pos.x,
                                pos.y,
                                pos.x + sz.width as i32,
                                pos.y + sz.height as i32,
                            ));
                        }
                    }
                    visible_wins.push((lbl.clone(), w.clone()));
                }
            }
            if visible_wins.is_empty() || win_rects.is_empty() {
                last_fg_state = None;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }

            match dxgi_capture::wait_desktop_dirty_overlap(400, &win_rects) {
                Some(true) => {
                    last_fg_state = None;
                    let can_emit = last_emit_inst
                        .map(|t| t.elapsed() >= Duration::from_millis(40))
                        .unwrap_or(true);
                    if can_emit {
                        last_emit_inst = Some(std::time::Instant::now());
                        for (lbl, w) in &visible_wins {
                            let _ = w.emit_to(lbl.as_str(), "glass-bg-changed", ());
                        }
                    }
                }
                Some(false) => {
                    last_fg_state = None;
                }
                None => {
                    std::thread::sleep(Duration::from_millis(250));
                    let fg_state = unsafe {
                        let fg = GetForegroundWindow();
                        if fg.is_null() {
                            None
                        } else {
                            let fg_id = fg as isize;
                            let is_own = all_wins.values().any(|w| {
                                w.hwnd()
                                    .map(|h| h.0 as isize == fg_id)
                                    .unwrap_or(false)
                            });
                            if is_own {
                                None
                            } else {
                                let mut rect: RECT = core::mem::zeroed();
                                if GetWindowRect(fg, &mut rect) != 0 {
                                    Some((fg_id, rect.left, rect.top, rect.right, rect.bottom))
                                } else {
                                    Some((fg_id, 0, 0, 0, 0))
                                }
                            }
                        }
                    };
                    let Some(cur) = fg_state else {
                        continue;
                    };
                    if let Some(prev) = last_fg_state {
                        if prev != cur {
                            last_fg_state = Some(cur);
                            let can_emit = last_emit_inst
                                .map(|t| t.elapsed() >= Duration::from_millis(40))
                                .unwrap_or(true);
                            if can_emit {
                                last_emit_inst = Some(std::time::Instant::now());
                                for (lbl, w) in &visible_wins {
                                    let _ = w.emit_to(lbl.as_str(), "glass-bg-changed", ());
                                }
                            }
                        }
                    } else {
                        last_fg_state = Some(cur);
                    }
                }
            }
        }
    });

    // 前台窗口事件 Hook（进程外 EVENT_SYSTEM_FOREGROUND，替换 25ms 轮询）+ 立即唤醒 Gemini
    let gem_fg_notify = Arc::new(tokio::sync::Notify::new());
    if let Ok(hwnd) = main_win.hwnd() {
        let self_hwnd = hwnd.0 as isize;
        let app_handle = app.clone();
        let fg_event_notify = Arc::new(tokio::sync::Notify::new());
        let fg_hwnd_ref = foreground::spawn_foreground_event_listener(Arc::clone(&fg_event_notify));
        let fg_gen = Arc::new(AtomicU64::new(0));
        let gem_wake = Arc::clone(&gem_fg_notify);
        tauri::async_runtime::spawn(async move {
            let mut last_fg: isize = 0;
            loop {
                fg_event_notify.notified().await;
                let Some(w_now) = app_handle.get_webview_window("main") else {
                    break;
                };
                let fg = fg_hwnd_ref.load(Ordering::Acquire);
                if fg == 0 || fg == self_hwnd || fg == last_fg {
                    continue;
                }
                last_fg = fg;
                gem_wake.notify_one();
                let gen = fg_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let _ = w_now.emit_to("main", "backdrop-dirty", ());
                let h_pulse = app_handle.clone();
                let gen_ref = Arc::clone(&fg_gen);
                tauri::async_runtime::spawn(async move {
                    for wait_ms in [80u64, 90u64, 110u64] {
                        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                        if gen_ref.load(Ordering::SeqCst) != gen {
                            return;
                        }
                        let Some(w) = h_pulse.get_webview_window("main") else {
                            return;
                        };
                        let _ = w.emit_to("main", "backdrop-dirty", ());
                    }
                });
            }
        });
    }

    // 3c. Gemini 桌面端（Gemini.exe / GeminiConnector.exe）实时活动灯与用量唤醒
    let app_gem = app.clone();
    let state_gem = Arc::clone(state);
    let gem_wake_rx = Arc::clone(&gem_fg_notify);
    tauri::async_runtime::spawn(async move {
        let mut next_poll_secs: u64 = 6;
        let mut last_probe_at = std::time::Instant::now() - Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(next_poll_secs)) => {}
                _ = gem_wake_rx.notified() => {
                    let elapsed = last_probe_at.elapsed();
                    if elapsed < Duration::from_millis(200) {
                        tokio::time::sleep(Duration::from_millis(200) - elapsed).await;
                    }
                }
            }
            last_probe_at = std::time::Instant::now();
            let sample = tauri::async_runtime::spawn_blocking(providers::gemini::sample_os_process)
                .await
                .unwrap_or_default();
            let now = api_client::now_unix_secs();
            let transition = match state_gem.gemini_desktop.lock() {
                Ok(mut mon) => mon.step_with_sample(
                    sample.process_count,
                    sample.net_svc_bytes,
                    now,
                ),
                Err(_) => continue,
            };
            next_poll_secs = if transition.status.online { 1 } else { 6 };

            if transition.changed {
                let has_work_override = state_gem
                    .debug_work_override
                    .lock()
                    .map(|g| g.is_some())
                    .unwrap_or(false);
                if !has_work_override {
                    let mut summary = state_gem
                        .telemetry
                        .lock()
                        .map(|tel| tel.live_work_summary())
                        .unwrap_or_default();
                    merge_local_work(&state_gem, &mut summary);
                    let _ = app_gem.emit("work-status-updated", &summary);
                }
            }

            if transition.should_wake_usage {
                state_gem.gemini_sync_notify.notify_one();
                if state_gem.debug_mock_active.load(Ordering::SeqCst)
                    || state_gem.login_watching.load(Ordering::SeqCst)
                    || state_gem.refreshing.load(Ordering::SeqCst)
                {
                    continue;
                }
                let (want_gem, is_manual_only) = state_gem
                    .config
                    .lock()
                    .map(|c| (c.show_gemini, c.refresh_seconds == 0))
                    .unwrap_or((false, false));
                if !want_gem || is_manual_only {
                    continue;
                }
                let (backoff_until, gem_last_ts) = state_gem
                    .refresh_sched
                    .lock()
                    .map(|s| (s.backoff_until_ts, s.gem.last_refresh_ts))
                    .unwrap_or((0.0, 0.0));
                if now < backoff_until {
                    continue;
                }
                if gem_last_ts > 0.0 && (now - gem_last_ts) < 10.0 {
                    continue;
                }
                let _ = run_refresh_inner(&app_gem, &state_gem, TARGET_GEM, false).await;
            }
        }
    });

    // 3d. Gemini 30 天云端会话增量同步（仅在用户开启 `gemini_sync_enabled` 时运行）
    let app_gsync = app.clone();
    let state_gsync = Arc::clone(state);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            let enabled = state_gsync
                .config
                .lock()
                .map(|c| c.gemini_sync_enabled)
                .unwrap_or(false);
            if enabled && !state_gsync.debug_mock_active.load(Ordering::SeqCst) {
                let my_epoch = state_gsync.gemini_sync_epoch.load(Ordering::SeqCst);
                let app_progress = app_gsync.clone();
                let emit_cb = move |summary: &providers::gemini::GeminiSyncSummary| {
                    let _ = app_progress.emit("gemini-sync-updated", summary);
                };
                let cancel_ctx = providers::gemini::sync::GeminiSyncCancelCtx {
                    epoch: my_epoch,
                    epoch_ref: &state_gsync.gemini_sync_epoch,
                    cancel: &state_gsync.gemini_sync_cancel,
                };
                let started = std::sync::atomic::AtomicBool::new(false);
                let progress = crate::sync_progress::reporter(&app_gsync);
                let _ = providers::gemini::sync_once(
                    &state_gsync.data_dir,
                    &state_gsync.gemini_sync,
                    Some(&emit_cb),
                    &|msg| {
                        started.store(true, Ordering::Relaxed);
                        progress("gem_sync", msg);
                    },
                    Some(cancel_ctx),
                )
                .await;
                if started.load(Ordering::Relaxed) {
                    let st = state_gsync
                        .gemini_sync
                        .lock()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let cancelled = my_epoch != state_gsync.gemini_sync_epoch.load(Ordering::SeqCst);
                    let result = if cancelled { "明细同步已取消" }
                        else if st.backoff_until_ts > api_client::now_unix_secs() { "明细同步暂停" }
                        else if !st.last_error.is_empty() { "明细同步失败" }
                        else { "明细同步完成" };
                    crate::sync_progress::finish(&app_gsync, "gem_sync", result);
                    if !cancelled {
                        let summary = providers::gemini::build_sync_summary(
                            &state_gsync.data_dir,
                            true,
                            &st,
                        );
                        let _ = app_gsync.emit("gemini-sync-updated", &summary);
                    }
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(120)) => {}
                _ = state_gsync.gemini_sync_notify.notified() => {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
            }
        }
    });
}
