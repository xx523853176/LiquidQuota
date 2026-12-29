use super::*;
use crate::pricing::{classify_model_pool, infer_context_limit};
use std::collections::HashSet;
pub(super) fn simplify_model_short_name(model_id: &str) -> String {
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "system-aux" {
        return String::new();
    }
    if lower.contains("neon") {
        "Neon".to_string()
    } else if lower.contains("hydrogen") {
        "Hydrogen".to_string()
    } else if lower.contains("opus") {
        "Opus".to_string()
    } else if lower.contains("sonnet") {
        "Sonnet".to_string()
    } else if lower.contains("haiku") {
        "Haiku".to_string()
    } else if lower.contains("flash") {
        "Flash".to_string()
    } else if lower.contains("gemini") && lower.contains("pro") {
        "Pro".to_string()
    } else if lower.contains("gpt") {
        "GPT".to_string()
    } else if lower.contains("o4") {
        "o4".to_string()
    } else if lower.contains("o3") {
        "o3".to_string()
    } else if lower.contains("o1") {
        "o1".to_string()
    } else {
        format_model_display_name(model_id)
    }
}

pub(super) fn is_busy_work_state(state: &str) -> bool {
    matches!(
        state,
        "running"
            | "waiting_input"
            | "waiting_approval"
            | "possibly_stalled"
            | "stalled"
            | "rate_limited"
            | "net_retry"
            | "error_retrying"
    )
}

pub(super) fn is_attention_work_state(state: &str) -> bool {
    matches!(
        state,
        "waiting_input"
            | "waiting_approval"
            | "possibly_stalled"
            | "stalled"
            | "rate_limited"
            | "net_retry"
            | "error_retrying"
    )
}

pub(super) fn short_child_label(label: &str) -> &str {
    label.strip_prefix("子代理·").unwrap_or(label)
}

pub(super) fn map_tool_action_label(tools: &[String]) -> &'static str {
    if tools.iter().any(|t| t == "invoke_subagent") {
        "等子代理"
    } else if tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "run_command" | "send_command_input" | "command_status"
        )
    }) {
        "执行命令"
    } else if tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "edit_file"
                | "write_file"
                | "write_to_file"
                | "replace_file_content"
                | "multi_replace_file_content"
        )
    }) {
        "修改代码"
    } else if tools.iter().any(|t| {
        matches!(
            t.as_str(),
            "read_file" | "view_file" | "list_dir" | "find_by_name" | "grep_search"
        )
    }) {
        "检索代码"
    } else if tools.iter().any(|t| t == "search_web") {
        "联网搜索"
    } else if tools
        .iter()
        .any(|t| t == "browser" || t.starts_with("browser_"))
    {
        "操控网页"
    } else if tools
        .iter()
        .any(|t| matches!(t.as_str(), "image-generator" | "generate_image"))
    {
        "生成图像"
    } else if tools
        .iter()
        .any(|t| t == "call_mcp_tool" || t.starts_with("mcp_"))
    {
        "调用 MCP"
    } else if tools.iter().any(|t| t == "run_workflow") {
        "跑工作流"
    } else if tools
        .iter()
        .any(|t| matches!(t.as_str(), "swarm" | "define_subagent" | "manage_subagents"))
    {
        "调度协同"
    } else if tools.iter().any(|t| t == "send_message") {
        "协同通信"
    } else if tools.iter().any(|t| t == "schedule") {
        "定时等待"
    } else {
        "执行工具"
    }
}

pub(super) fn work_state_priority(state: &str) -> u8 {
    match state {
        "stalled" => 8,
        "rate_limited" => 7,
        "waiting_input" => 6,
        "waiting_approval" => 5,
        "net_retry" | "error_retrying" | "possibly_stalled" => 4,
        "running" => 3,
        "just_done" => 2,
        "aborted" => 1,
        _ => 0,
    }
}

pub(super) fn thinking_or_stall_state(idle_secs: f64, state_secs: u64) -> (String, String, u64) {
    if idle_secs >= 120.0 {
        ("stalled".to_string(), "响应超时".to_string(), state_secs)
    } else if idle_secs >= 60.0 {
        (
            "possibly_stalled".to_string(),
            "可能断流".to_string(),
            state_secs,
        )
    } else {
        ("running".to_string(), "思考输出".to_string(), state_secs)
    }
}

#[cfg(test)]
pub(super) fn derive_instance_work_state(
    rt: Option<&SessionRuntimeState>,
    not_fully_idle: bool,
    is_blocked_for_user: bool,
    ev_last_ts: f64,
    now: f64,
) -> (String, String, u64) {
    derive_instance_work_state_with_proc(rt, not_fully_idle, is_blocked_for_user, ev_last_ts, now, None)
}

pub(super) fn assign_active_cmds_exclusively<'a>(
    sessions: &[(&str, &SessionRuntimeState)],
    now: f64,
    procs: &'a [proc_tree::ActiveCommandProc],
) -> HashMap<String, &'a proc_tree::ActiveCommandProc> {
    let mut assigned: HashMap<String, &'a proc_tree::ActiveCommandProc> = HashMap::new();
    if procs.is_empty() || sessions.is_empty() {
        return assigned;
    }

    let mut claimers: Vec<(&str, &SessionRuntimeState)> = sessions
        .iter()
        .copied()
        .filter(|(_, r)| {
            let has_pending = r.last_event_type == "PLANNER_RESPONSE"
                || (r.last_event_type == "GENERIC"
                    && r.pending_tool_count > 0
                    && !r.last_tool_names.is_empty());
            let is_cmd_tool = has_pending
                && r.last_tool_names.iter().any(|t| {
                    matches!(
                        t.as_str(),
                        "run_command" | "send_command_input" | "command_status"
                    )
                });
            is_cmd_tool || r.bg_task_active
        })
        .collect();

    // 非 BypassSandbox 会话优先认领；同级按 last_ts 升序（更早发起优先），再按 sid 确定性排序
    claimers.sort_by(|a, b| {
        a.1.last_tool_bypass_sandbox
            .cmp(&b.1.last_tool_bypass_sandbox)
            .then_with(|| a.1.last_ts.total_cmp(&b.1.last_ts))
            .then_with(|| a.0.cmp(b.0))
    });

    let mut used = vec![false; procs.len()];
    for (sid, r) in claimers {
        let last_activity_ts = r.last_ts.max(r.last_file_mtime);
        let idle_secs = if last_activity_ts > 0.0 {
            (now - last_activity_ts).max(0.0)
        } else {
            0.0
        };
        let best_idx = procs
            .iter()
            .enumerate()
            .filter(|(idx, ap)| {
                if used[*idx] {
                    return false;
                }
                if let Some(created) = ap.created_unix_secs {
                    if r.last_ts > 0.0 && created < r.last_ts - 2.0 {
                        return false;
                    }
                }
                if r.last_tool_bypass_sandbox
                    && idle_secs >= 2.0
                    && !ap.is_build_tool
                    && proc_tree::is_bare_shell_name(&ap.exe_name)
                {
                    return false;
                }
                true
            })
            .max_by(|(_, a), (_, b)| {
                let dt_a = a
                    .created_unix_secs
                    .map(|c| (c - r.last_ts).abs())
                    .unwrap_or(f64::INFINITY);
                let dt_b = b
                    .created_unix_secs
                    .map(|c| (c - r.last_ts).abs())
                    .unwrap_or(f64::INFINITY);
                a.is_build_tool
                    .cmp(&b.is_build_tool)
                    .then_with(|| dt_b.total_cmp(&dt_a))
            })
            .map(|(idx, _)| idx);

        if let Some(idx) = best_idx {
            used[idx] = true;
            assigned.insert(sid.to_string(), &procs[idx]);
        }
    }

    assigned
}

#[cfg(test)]
pub(super) fn select_active_cmd_for_record<'a>(
    rt: Option<&SessionRuntimeState>,
    now: f64,
    procs: &'a [proc_tree::ActiveCommandProc],
) -> Option<&'a proc_tree::ActiveCommandProc> {
    let r = rt?;
    if procs.is_empty() {
        return None;
    }
    let last_activity_ts = r.last_ts.max(r.last_file_mtime);
    let idle_secs = if last_activity_ts > 0.0 {
        (now - last_activity_ts).max(0.0)
    } else {
        0.0
    };
    procs.iter().find(|ap| {
        if let Some(created) = ap.created_unix_secs {
            if r.last_ts > 0.0 && created < r.last_ts - 2.0 {
                return false;
            }
        }
        if r.last_tool_bypass_sandbox
            && idle_secs >= 2.0
            && !ap.is_build_tool
            && proc_tree::is_bare_shell_name(&ap.exe_name)
        {
            return false;
        }
        true
    })
}

pub(super) fn derive_instance_work_state_with_proc(
    rt: Option<&SessionRuntimeState>,
    not_fully_idle: bool,
    is_blocked_for_user: bool,
    ev_last_ts: f64,
    now: f64,
    active_cmd: Option<&proc_tree::ActiveCommandProc>,
) -> (String, String, u64) {
    let last_activity_ts = rt
        .map(|r| r.last_ts.max(r.last_file_mtime))
        .unwrap_or(ev_last_ts)
        .max(ev_last_ts);
    if last_activity_ts <= 0.0 {
        if is_blocked_for_user {
            return ("waiting_approval".to_string(), "等待审批".to_string(), 0);
        }
        return ("idle".to_string(), "已静默".to_string(), 0);
    }
    let idle_secs = (now - last_activity_ts).max(0.0);
    let state_secs = idle_secs.floor() as u64;

    if idle_secs > ZOMBIE_IDLE_SECS {
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    if let Some(r) = rt {
        if let Some(ek) = r.last_error_kind {
            let err_age = (now - r.last_error_ts).max(0.0);
            match ek {
                ErrorKind::Aborted if err_age <= 60.0 => {
                    return ("aborted".to_string(), "已中断".to_string(), state_secs);
                }
                ErrorKind::RateLimited if err_age <= 45.0 => {
                    return ("rate_limited".to_string(), "触发限流".to_string(), state_secs);
                }
                ErrorKind::StreamRetry if err_age <= 45.0 => {
                    return ("net_retry".to_string(), "断流重试".to_string(), state_secs);
                }
                ErrorKind::NetworkRetry if err_age <= 45.0 => {
                    return ("net_retry".to_string(), "网络重连".to_string(), state_secs);
                }
                ErrorKind::ServiceRetry if err_age <= 45.0 => {
                    return ("net_retry".to_string(), "服务重试".to_string(), state_secs);
                }
                _ => {}
            }
        }
    }

    if is_blocked_for_user {
        return (
            "waiting_approval".to_string(),
            "等待审批".to_string(),
            state_secs,
        );
    }

    let Some(r) = rt else {
        if not_fully_idle || idle_secs <= 15.0 {
            return thinking_or_stall_state(idle_secs, state_secs);
        }
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    };

    if r.last_event_type == "PLANNER_RESPONSE" && r.last_tool_names.is_empty() {
        // 本轮已回复完毕，但存在已确认的异步后台任务（或活跃后台构建进程）且 DB 仍未完全空闲：
        // 识别为“等待后台任务”/“后台构建”，避免普通对话因 DB not_fully_idle 滞留而误报。
        if not_fully_idle && (r.bg_task_active || active_cmd.is_some_and(|ap| ap.is_build_tool)) {
            let lbl = match active_cmd {
                Some(ap) if ap.is_build_tool => format!("后台构建({})", ap.exe_name),
                _ => "等待后台任务".to_string(),
            };
            return ("running".to_string(), lbl, state_secs);
        }
        if idle_secs <= super::WORK_DONE_SECS {
            return ("just_done".to_string(), "已完成".to_string(), state_secs);
        }
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    if !(not_fully_idle || idle_secs <= 15.0) {
        return ("idle".to_string(), "已静默".to_string(), state_secs);
    }

    let has_pending_tools = r.last_event_type == "PLANNER_RESPONSE"
        || (r.last_event_type == "GENERIC"
            && r.pending_tool_count > 0
            && !r.last_tool_names.is_empty());

    if has_pending_tools {
        if r.last_tool_names.iter().any(|t| t == "ask_question") {
            return (
                "waiting_input".to_string(),
                "等待答复".to_string(),
                state_secs,
            );
        }
        let is_cmd_tool = r.last_tool_names.iter().any(|t| {
            matches!(
                t.as_str(),
                "run_command" | "send_command_input" | "command_status"
            )
        });
        if is_cmd_tool {
            let usable_active_cmd = active_cmd.filter(|ap| {
                // 1) 按本会话自己的 r.last_ts 校验时间窗，剔除其他旧会话残留进程
                if let Some(created) = ap.created_unix_secs {
                    if r.last_ts > 0.0 && created < r.last_ts - 2.0 {
                        return false;
                    }
                }
                // 2) 纯裸壳不得覆盖 BypassSandbox 授权等待
                if r.last_tool_bypass_sandbox
                    && idle_secs >= 2.0
                    && !ap.is_build_tool
                    && proc_tree::is_bare_shell_name(&ap.exe_name)
                {
                    return false;
                }
                true
            });
            if let Some(ap) = usable_active_cmd {
                if idle_secs < 600.0 {
                    let lbl = if ap.is_build_tool {
                        format!("构建中({})", ap.exe_name)
                    } else {
                        format!("执行命令({})", ap.exe_name)
                    };
                    return ("running".to_string(), lbl, state_secs);
                } else {
                    return ("stalled".to_string(), "工具卡顿".to_string(), state_secs);
                }
            }
            if r.last_tool_bypass_sandbox && idle_secs >= 2.0 {
                return (
                    "waiting_approval".to_string(),
                    "等授权确认".to_string(),
                    state_secs,
                );
            }
            if idle_secs >= 5.0 {
                return (
                    "waiting_approval".to_string(),
                    "等命令审批".to_string(),
                    state_secs,
                );
            }
            return ("running".to_string(), "执行命令".to_string(), state_secs);
        }

        if r.last_tool_bypass_sandbox && idle_secs >= 2.0 {
            return (
                "waiting_approval".to_string(),
                "等授权确认".to_string(),
                state_secs,
            );
        }

        let is_file_tool = r.last_tool_names.iter().any(|t| {
            matches!(
                t.as_str(),
                "read_file"
                    | "list_dir"
                    | "find_by_name"
                    | "grep_search"
                    | "write_file"
                    | "edit_file"
                    | "view_file"
                    | "write_to_file"
                    | "replace_file_content"
                    | "multi_replace_file_content"
            )
        });
        if is_file_tool {
            if idle_secs >= 4.0 {
                return (
                    "waiting_approval".to_string(),
                    "等文件审批".to_string(),
                    state_secs,
                );
            }
            return (
                "running".to_string(),
                map_tool_action_label(&r.last_tool_names).to_string(),
                state_secs,
            );
        }

        if r.last_tool_names
            .iter()
            .any(|t| t == "browser" || t.starts_with("browser_"))
        {
            if idle_secs >= 15.0 {
                return (
                    "waiting_approval".to_string(),
                    "等网页授权".to_string(),
                    state_secs,
                );
            }
            return ("running".to_string(), "操控网页".to_string(), state_secs);
        }

        if r.last_tool_names
            .iter()
            .any(|t| t == "call_mcp_tool" || t.starts_with("mcp_"))
        {
            if idle_secs >= 15.0 {
                return (
                    "waiting_approval".to_string(),
                    "等MCP审批".to_string(),
                    state_secs,
                );
            }
            return ("running".to_string(), "调用 MCP".to_string(), state_secs);
        }

        if r.last_tool_names.iter().any(|t| t == "schedule") {
            return ("running".to_string(), "定时等待".to_string(), state_secs);
        }

        let base_label = map_tool_action_label(&r.last_tool_names);
        if idle_secs >= 120.0 {
            ("stalled".to_string(), "工具卡顿".to_string(), state_secs)
        } else if idle_secs >= 60.0 {
            (
                "possibly_stalled".to_string(),
                "耗时较长".to_string(),
                state_secs,
            )
        } else {
            ("running".to_string(), base_label.to_string(), state_secs)
        }
    } else if r.error_streak >= 2 && idle_secs < 60.0 && r.last_error_kind.is_some() {
        (
            "error_retrying".to_string(),
            format!("异常重试 ×{}", r.error_streak),
            state_secs,
        )
    } else if r.last_compact_ts > 0.0
        && (now - r.last_compact_ts) <= 12.0
        && r.last_compact_ts >= r.last_ts
    {
        ("running".to_string(), "整理上下文".to_string(), state_secs)
    } else {
        thinking_or_stall_state(idle_secs, state_secs)
    }
}

fn format_compact_elapsed(secs: u64) -> String {
    if secs >= 60 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{}s", secs)
    }
}

pub(super) fn truncate_short_title(title: &str, max_chars: usize) -> String {
    let trimmed = title.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

pub(super) fn format_compact_tpm(tpm: f64) -> String {
    if !tpm.is_finite() || tpm < 1.0 {
        String::new()
    } else if tpm >= 1_000_000.0 {
        format!("{:.1}M/m", tpm / 1_000_000.0)
    } else if tpm >= 1_000.0 {
        format!("{}K/m", (tpm / 1_000.0).round() as u64)
    } else {
        format!("{}/m", tpm.round() as u64)
    }
}

impl super::LocalTelemetry {
    pub fn live_work_summary(&self) -> LiveWorkSummary {
        let now = now_unix_secs();
        let active_procs = self.active_cached_proc_probes(now);
        self.live_work_summary_with_proc(active_procs)
    }

    pub fn live_work_summary_with_proc(
        &self,
        active_procs: &[proc_tree::ActiveCommandProc],
    ) -> LiveWorkSummary {
        let now = now_unix_secs();
        let cutoff_5m = now - 300.0;
        let mut burn_5m_by_pool: HashMap<&str, u64> = HashMap::new();
        for ev in &self.events {
            if ev.ts >= cutoff_5m {
                let tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                *burn_5m_by_pool.entry(ev.pool.as_str()).or_insert(0) += tot;
            }
        }

        #[derive(Clone)]
        struct SummaryCandidate {
            title: String,
            work_state: String,
            action_label: String,
            action_detail: String,
            state_secs: u64,
            burn_rate_tpm: f64,
            error_streak: u32,
            model_id: String,
            active_children: Vec<(String, String, String, u64)>,
        }

        let flows = self.build_session_flows_with_proc("all", Some(now - FIVE_HOURS_SECS), active_procs);
        let mut candidates: Vec<SummaryCandidate> = Vec::with_capacity(flows.len() + 4);
        let mut pool_cands: HashMap<String, Vec<SummaryCandidate>> = HashMap::from([
            ("ag_gem".to_string(), Vec::new()),
            ("ag_cg".to_string(), Vec::new()),
        ]);

        for f in flows {
            for pool in ["ag_gem", "ag_cg"] {
                let mut best_inst: Option<&SessionInstanceNode> = None;
                for inst in &f.instances {
                    if inst.pool == pool {
                        let replace = best_inst
                            .map(|cur| {
                                work_state_priority(&inst.work_state)
                                    > work_state_priority(&cur.work_state)
                                    || (work_state_priority(&inst.work_state)
                                        == work_state_priority(&cur.work_state)
                                        && inst.state_secs < cur.state_secs)
                            })
                            .unwrap_or(true);
                        if replace {
                            best_inst = Some(inst);
                        }
                    }
                }
                if let Some(inst) = best_inst {
                    let mid = inst
                        .models
                        .first()
                        .map(|m| m.model_id.clone())
                        .unwrap_or_else(|| f.primary_model.clone());
                    let rate = if inst.work_state == "running" {
                        inst.burn_rate_tpm
                    } else {
                        0.0
                    };
                    pool_cands
                        .entry(pool.to_string())
                        .or_default()
                        .push(SummaryCandidate {
                            title: f.title.clone(),
                            work_state: inst.work_state.clone(),
                            action_label: inst.action_label.clone(),
                            action_detail: inst.action_detail.clone(),
                            state_secs: inst.state_secs,
                            burn_rate_tpm: rate,
                            error_streak: inst.error_streak,
                            model_id: mid,
                            active_children: Vec::new(),
                        });
                } else if f.instances.is_empty() && f.pool == pool {
                    let rate = if f.work_state == "running" {
                        f.burn_rate_tpm
                    } else {
                        0.0
                    };
                    pool_cands
                        .entry(pool.to_string())
                        .or_default()
                        .push(SummaryCandidate {
                            title: f.title.clone(),
                            work_state: f.work_state.clone(),
                            action_label: f.action_label.clone(),
                            action_detail: String::new(),
                            state_secs: f.state_secs,
                            burn_rate_tpm: rate,
                            error_streak: f.error_streak,
                            model_id: f.primary_model.clone(),
                            active_children: Vec::new(),
                        });
                }
            }

            let active_children: Vec<(String, String, String, u64)> = f
                .instances
                .iter()
                .filter(|i| i.kind == "subagent" && is_busy_work_state(&i.work_state))
                .map(|i| {
                    (
                        truncate_short_title(&i.label, 14),
                        i.action_label.clone(),
                        i.action_detail.clone(),
                        i.state_secs,
                    )
                })
                .collect();
            let main_detail = f
                .instances
                .iter()
                .find(|i| i.kind == "main")
                .map(|i| i.action_detail.clone())
                .unwrap_or_default();

            let flow_rate = if f.work_state == "running" {
                f.burn_rate_tpm
            } else {
                0.0
            };
            candidates.push(SummaryCandidate {
                title: f.title,
                work_state: f.work_state,
                action_label: f.action_label,
                action_detail: main_detail,
                state_secs: f.state_secs,
                burn_rate_tpm: flow_rate,
                error_streak: f.error_streak,
                model_id: f.primary_model,
                active_children,
            });
        }

        let mut by_source: HashMap<String, PoolLiveState> = HashMap::with_capacity(2);
        for pool in ["ag_gem", "ag_cg"] {
            let mut list = pool_cands.remove(pool).unwrap_or_default();
            let mut p_run = 0u32;
            let mut p_wait = 0u32;
            let mut p_stall = 0u32;
            let mut p_done = 0u32;
            for c in &list {
                match c.work_state.as_str() {
                    "running" => p_run = p_run.saturating_add(1),
                    "waiting_input" | "waiting_approval" | "possibly_stalled" | "net_retry"
                    | "error_retrying" => p_wait = p_wait.saturating_add(1),
                    "stalled" | "rate_limited" => p_stall = p_stall.saturating_add(1),
                    "just_done" => p_done = p_done.saturating_add(1),
                    _ => {}
                }
            }
            list.sort_by(|a, b| {
                work_state_priority(&b.work_state)
                    .cmp(&work_state_priority(&a.work_state))
                    .then_with(|| a.state_secs.cmp(&b.state_secs))
            });
            let (p_top_state, p_top_action, p_top_secs, p_active_model) =
                if let Some(top) = list.first() {
                    let active_m = if p_run > 0 || p_wait > 0 || p_stall > 0 {
                        simplify_model_short_name(&top.model_id)
                    } else {
                        String::new()
                    };
                    (
                        top.work_state.clone(),
                        top.action_label.clone(),
                        top.state_secs,
                        active_m,
                    )
                } else {
                    ("idle".to_string(), "已静默".to_string(), 0, String::new())
                };
            let p_burn_rate_tpm = if p_run > 0 {
                burn_5m_by_pool.get(pool).copied().unwrap_or(0) as f64 / 5.0
            } else {
                0.0
            };
            let p_tooltip_lines: Vec<String> = list
                .iter()
                .filter(|c| c.work_state != "idle")
                .take(4)
                .map(|c| {
                    let short_title = truncate_short_title(&c.title, 18);
                    let action_part = if c.action_detail.is_empty() {
                        c.action_label.clone()
                    } else {
                        format!("{}({})", c.action_label, c.action_detail)
                    };
                    let rate = if c.work_state == "running" {
                        format_compact_tpm(c.burn_rate_tpm)
                    } else {
                        String::new()
                    };
                    if rate.is_empty() {
                        format!("{short_title} · {action_part} · {}", format_compact_elapsed(c.state_secs))
                    } else {
                        format!("{short_title} · {action_part} · {rate}")
                    }
                })
                .collect();

            by_source.insert(
                pool.to_string(),
                PoolLiveState {
                    pool: pool.to_string(),
                    top_state: p_top_state,
                    running_count: p_run,
                    waiting_count: p_wait,
                    stalled_count: p_stall,
                    just_done_count: p_done,
                    top_action: p_top_action,
                    top_state_secs: p_top_secs,
                    active_model: p_active_model,
                    burn_rate_tpm: p_burn_rate_tpm,
                    tooltip_lines: p_tooltip_lines,
                },
            );
        }

        let mut running_count = 0u32;
        let mut attention_count = 0u32;
        let mut just_done_count = 0u32;
        let mut error_streak_count = 0u32;

        for c in &candidates {
            match c.work_state.as_str() {
                "running" => running_count = running_count.saturating_add(1),
                s if is_attention_work_state(s) => {
                    attention_count = attention_count.saturating_add(1);
                }
                "just_done" => just_done_count = just_done_count.saturating_add(1),
                _ => {}
            }
            if c.error_streak > 0 && c.work_state != "idle" {
                error_streak_count = error_streak_count.saturating_add(1);
            }
        }

        let total_burn_rate_tpm = if running_count > 0 {
            by_source.values().map(|p| p.burn_rate_tpm).sum()
        } else {
            0.0
        };

        candidates.sort_by(|a, b| {
            work_state_priority(&b.work_state)
                .cmp(&work_state_priority(&a.work_state))
                .then_with(|| a.state_secs.cmp(&b.state_secs))
        });

        let (top_state, top_action, top_state_secs, top_title) =
            if let Some(top) = candidates.first() {
                (
                    top.work_state.clone(),
                    top.action_label.clone(),
                    top.state_secs,
                    truncate_short_title(&top.title, 20),
                )
            } else {
                ("idle".to_string(), "已静默".to_string(), 0, String::new())
            };

        let mut tooltip_lines: Vec<String> = Vec::new();
        for c in candidates.iter().filter(|c| c.work_state != "idle").take(4) {
            let short_title = truncate_short_title(&c.title, 18);
            let action_part = if c.action_detail.is_empty() {
                c.action_label.clone()
            } else {
                format!("{}({})", c.action_label, c.action_detail)
            };
            tooltip_lines.push(format!(
                "{short_title} · {action_part} · {}",
                format_compact_elapsed(c.state_secs)
            ));
            for (role, act, detail, secs) in &c.active_children {
                if tooltip_lines.len() >= 10 {
                    break;
                }
                let c_act = if detail.is_empty() {
                    act.clone()
                } else {
                    format!("{act}({detail})")
                };
                tooltip_lines.push(format!(
                    "  ↳ {role} · {c_act} · {}",
                    format_compact_elapsed(*secs)
                ));
            }
            if tooltip_lines.len() >= 10 {
                break;
            }
        }

        LiveWorkSummary {
            running_count,
            attention_count,
            just_done_count,
            error_streak_count,
            total_burn_rate_tpm,
            top_state,
            top_action,
            top_state_secs,
            top_title,
            tooltip_lines,
            by_source,
        }
    }

    pub(super) fn resolve_root_session<'a>(&'a self, sid: &'a str) -> &'a str {
        let mut cur = sid;
        let mut steps = 0usize;
        while steps < 8 {
            let Some(parent) = self.child_to_parent.get(cur) else {
                break;
            };
            if parent.as_str() == sid || parent.as_str() == cur {
                break;
            }
            cur = parent.as_str();
            steps += 1;
        }
        cur
    }

    pub(super) fn build_session_flows(
        &self,
        norm_pool: &str,
        cutoff_ts: Option<f64>,
    ) -> Vec<SessionFlowRow> {
        let active_procs = self.active_cached_proc_probes(now_unix_secs());
        self.build_session_flows_with_proc(norm_pool, cutoff_ts, active_procs)
    }

    pub(super) fn build_session_flows_with_proc(
        &self,
        norm_pool: &str,
        cutoff_ts: Option<f64>,
        active_procs: &[proc_tree::ActiveCommandProc],
    ) -> Vec<SessionFlowRow> {
        let now = now_unix_secs();
        let cutoff_5m = now - 300.0;
        let claim_candidates: Vec<(&str, &SessionRuntimeState)> = self
            .session_runtime
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        let assigned_cmds = assign_active_cmds_exclusively(&claim_candidates, now, active_procs);
        let mut by_root: HashMap<String, Vec<&TokenEvent>> = HashMap::new();
        for ev in &self.events {
            if let Some(c) = cutoff_ts {
                if ev.ts < c {
                    continue;
                }
            }
            let root = self.resolve_root_session(&ev.session_id).to_string();
            by_root.entry(root).or_default().push(ev);
        }

        let mut seen_sids: HashSet<String> = HashSet::new();
        let mut rows = Vec::new();
        for (root_id, mut evs) in by_root {
            seen_sids.insert(root_id.clone());
            for ev in &evs {
                seen_sids.insert(ev.session_id.clone());
            }
            if let Some(db_row) = self.summary_cache.rows.get(&root_id) {
                if db_row.nesting_depth > 0 || db_row.parent_id.is_some() {
                    continue;
                }
            }
            evs.sort_by(|a, b| a.ts.partial_cmp(&b.ts).unwrap_or(std::cmp::Ordering::Equal));
            let Some(last_ev) = evs.last().copied() else {
                continue;
            };

            struct SliceAgg {
                usd: f64,
                turns: u32,
                inp: u64,
                cr: u64,
                out: u64,
                last_ctx: u64,
                last_ts: f64,
            }
            struct ChildAgg {
                turns: u32,
                inp: u64,
                cr: u64,
                out: u64,
                tokens_5m: u64,
                last_ts: f64,
                last_ev: Option<(f64, u64, u64, String)>,
                last_real_ev: Option<(f64, u64, u64, String)>,
                pool_tokens: HashMap<String, u64>,
                by_model: HashMap<String, SliceAgg>,
            }
            let mut root_by_m: HashMap<String, SliceAgg> = HashMap::new();
            let mut root_turns = 0u32;
            let mut root_in = 0u64;
            let mut root_cr = 0u64;
            let mut root_out = 0u64;
            let mut root_tokens_5m = 0u64;
            let mut root_last_ts = 0.0_f64;
            let mut root_last_ev: Option<(f64, u64, u64, String)> = None;
            let mut root_last_real_ev: Option<(f64, u64, u64, String)> = None;
            let mut root_pool_tokens: HashMap<String, u64> = HashMap::new();
            let mut task_pool_tokens: HashMap<String, u64> = HashMap::new();
            let mut child_by_sid: HashMap<String, ChildAgg> = HashMap::new();
            let mut total_in = 0u64;
            let mut total_cr = 0u64;
            let mut total_out = 0u64;
            let mut total_tokens_5m = 0u64;
            let mut active_secs_f = 0.0_f64;

            for (idx, ev) in evs.iter().enumerate() {
                let ev_tot = ev
                    .input_tokens
                    .saturating_add(ev.cache_read_tokens)
                    .saturating_add(ev.output_tokens);
                total_in = total_in.saturating_add(ev.input_tokens);
                total_cr = total_cr.saturating_add(ev.cache_read_tokens);
                total_out = total_out.saturating_add(ev.output_tokens);
                if ev.ts >= cutoff_5m {
                    total_tokens_5m = total_tokens_5m.saturating_add(ev_tot);
                }
                if ev_tot > 0 {
                    *task_pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                }
                if idx > 0 {
                    let dt = ev.ts - evs[idx - 1].ts;
                    if dt > 0.0 && dt <= ACTIVE_GAP_SECS {
                        active_secs_f += dt;
                    }
                }
                if ev.session_id == root_id {
                    root_turns = root_turns.saturating_add(1);
                    root_in = root_in.saturating_add(ev.input_tokens);
                    root_cr = root_cr.saturating_add(ev.cache_read_tokens);
                    root_out = root_out.saturating_add(ev.output_tokens);
                    if ev.ts >= cutoff_5m {
                        root_tokens_5m = root_tokens_5m.saturating_add(ev_tot);
                    }
                    if ev_tot > 0 {
                        *root_pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                    }
                    if ev.ts >= root_last_ts {
                        root_last_ts = ev.ts;
                    }
                    if root_last_ev.as_ref().is_none_or(|p| ev.ts >= p.0) {
                        root_last_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    if ev.model != "system-aux"
                        && ev.input_tokens.saturating_add(ev.cache_read_tokens) > 0
                        && root_last_real_ev.as_ref().is_none_or(|p| ev.ts >= p.0)
                    {
                        root_last_real_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    let s_agg = root_by_m.entry(ev.model.clone()).or_insert(SliceAgg {
                        usd: 0.,
                        turns: 0,
                        inp: 0,
                        cr: 0,
                        out: 0,
                        last_ctx: 0,
                        last_ts: 0.0,
                    });
                    s_agg.turns = s_agg.turns.saturating_add(1);
                    s_agg.usd += crate::pricing::estimate_event_usd_with_pricing(
                        self.pricing.at(ev.ts),
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                    s_agg.inp = s_agg.inp.saturating_add(ev.input_tokens);
                    s_agg.cr = s_agg.cr.saturating_add(ev.cache_read_tokens);
                    s_agg.out = s_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= s_agg.last_ts {
                        s_agg.last_ts = ev.ts;
                        s_agg.last_ctx = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    }
                } else {
                    let c_agg = child_by_sid
                        .entry(ev.session_id.clone())
                        .or_insert_with(|| ChildAgg {
                            turns: 0,
                            inp: 0,
                            cr: 0,
                            out: 0,
                            tokens_5m: 0,
                            last_ts: 0.0,
                            last_ev: None,
                            last_real_ev: None,
                            pool_tokens: HashMap::new(),
                            by_model: HashMap::new(),
                        });
                    c_agg.turns = c_agg.turns.saturating_add(1);
                    c_agg.inp = c_agg.inp.saturating_add(ev.input_tokens);
                    c_agg.cr = c_agg.cr.saturating_add(ev.cache_read_tokens);
                    c_agg.out = c_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= cutoff_5m {
                        c_agg.tokens_5m = c_agg.tokens_5m.saturating_add(ev_tot);
                    }
                    if ev_tot > 0 {
                        *c_agg.pool_tokens.entry(ev.pool.clone()).or_insert(0) += ev_tot;
                    }
                    if ev.ts >= c_agg.last_ts {
                        c_agg.last_ts = ev.ts;
                    }
                    if c_agg.last_ev.as_ref().is_none_or(|p| ev.ts >= p.0) {
                        c_agg.last_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    if ev.model != "system-aux"
                        && ev.input_tokens.saturating_add(ev.cache_read_tokens) > 0
                        && c_agg.last_real_ev.as_ref().is_none_or(|p| ev.ts >= p.0)
                    {
                        c_agg.last_real_ev = Some((
                            ev.ts,
                            ev.input_tokens,
                            ev.cache_read_tokens,
                            ev.model.clone(),
                        ));
                    }
                    let m_agg = c_agg.by_model.entry(ev.model.clone()).or_insert(SliceAgg {
                        usd: 0.,
                        turns: 0,
                        inp: 0,
                        cr: 0,
                        out: 0,
                        last_ctx: 0,
                        last_ts: 0.0,
                    });
                    m_agg.turns = m_agg.turns.saturating_add(1);
                    m_agg.usd += crate::pricing::estimate_event_usd_with_pricing(
                        self.pricing.at(ev.ts),
                        &ev.model,
                        ev.input_tokens,
                        ev.cache_read_tokens,
                        ev.output_tokens,
                    );
                    m_agg.inp = m_agg.inp.saturating_add(ev.input_tokens);
                    m_agg.cr = m_agg.cr.saturating_add(ev.cache_read_tokens);
                    m_agg.out = m_agg.out.saturating_add(ev.output_tokens);
                    if ev.ts >= m_agg.last_ts {
                        m_agg.last_ts = ev.ts;
                        m_agg.last_ctx = ev.input_tokens.saturating_add(ev.cache_read_tokens);
                    }
                }
            }

            let primary_model = root_by_m
                .iter()
                .max_by(|a, b| {
                    let a_real = a.0 != "system-aux";
                    let b_real = b.0 != "system-aux";
                    let ta = a.1.inp.saturating_add(a.1.cr).saturating_add(a.1.out);
                    let tb = b.1.inp.saturating_add(b.1.cr).saturating_add(b.1.out);
                    a_real.cmp(&b_real).then_with(|| ta.cmp(&tb))
                })
                .map(|(m, _)| m.clone())
                .or_else(|| {
                    child_by_sid
                        .values()
                        .flat_map(|c| c.by_model.iter())
                        .max_by_key(|(_, s)| s.inp.saturating_add(s.cr).saturating_add(s.out))
                        .map(|(m, _)| m.clone())
                })
                .or_else(|| self.session_last_model.get(&root_id).cloned())
                .unwrap_or_else(|| "system-aux".to_string());

            let pool = classify_model_pool(&primary_model).to_string();
            let mut pool_list: Vec<(String, u64)> = task_pool_tokens.into_iter().collect();
            pool_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let pools_used: Vec<String> = pool_list.into_iter().map(|(p, _)| p).collect();

            if norm_pool != "all" && pool != norm_pool && !pools_used.iter().any(|p| p == norm_pool)
            {
                continue;
            }

            let primary_ctx = root_by_m
                .get(&primary_model)
                .map(|s| s.last_ctx)
                .or_else(|| {
                    root_by_m
                        .values()
                        .max_by(|a, b| {
                            a.last_ts
                                .partial_cmp(&b.last_ts)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .map(|s| s.last_ctx)
                })
                .unwrap_or_else(|| {
                    last_ev
                        .input_tokens
                        .saturating_add(last_ev.cache_read_tokens)
                });
            let ctx_limit = infer_context_limit(&primary_model, &self.pricing);
            let ctx_pct =
                ((primary_ctx as f64 / ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);

            let subagent_count = child_by_sid.len() as u32;
            let mut breakdown: Vec<SessionModelSlice> = Vec::new();
            let mut instances: Vec<SessionInstanceNode> = Vec::new();

            let root_db = self.summary_cache.rows.get(&root_id);
            let root_rt = self.session_runtime.get(&root_id);
            let root_not_idle = root_db.map(|r| r.not_fully_idle).unwrap_or(false);
            let root_blocked = root_db.map(|r| r.is_blocked_for_user).unwrap_or(false);
            let root_active_cmd = assigned_cmds.get(&root_id).copied();
            let (mut root_state, mut root_action, mut root_state_secs) =
                derive_instance_work_state_with_proc(
                    root_rt,
                    root_not_idle,
                    root_blocked,
                    root_last_ts,
                    now,
                    root_active_cmd,
                );
            let root_is_cmd_tool = root_rt
                .map(|r| {
                    r.last_tool_names.iter().any(|t| {
                        matches!(
                            t.as_str(),
                            "run_command" | "send_command_input" | "command_status"
                        )
                    })
                })
                .unwrap_or(false);
            let root_action_detail = if root_state == "running" && root_is_cmd_tool {
                if let Some(ap) = root_active_cmd {
                    ap.exe_name.clone()
                } else {
                    root_rt
                        .and_then(|r| r.last_tool_hint.clone())
                        .unwrap_or_default()
                }
            } else {
                root_rt
                    .and_then(|r| r.last_tool_hint.clone())
                    .unwrap_or_default()
            };
            let root_err_streak = root_rt.map(|r| r.error_streak).unwrap_or(0);
            let root_cache_drop = root_rt
                .map(|r| {
                    r.last_cache_drop_ts > 0.0
                        && (now - r.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS
                })
                .unwrap_or(false);
            let root_tps = root_rt.and_then(|r| r.last_output_tps);
            let root_pool = root_pool_tokens
                .into_iter()
                .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                .map(|(p, _)| p)
                .unwrap_or_else(|| pool.clone());

            let mut root_slices: Vec<SessionModelSlice> = root_by_m
                .into_iter()
                .map(|(mid, s)| {
                    let tot = s.inp.saturating_add(s.cr).saturating_add(s.out);
                    let den = s.inp.saturating_add(s.cr);
                    let hit = if den > 0 {
                        (s.cr as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    let equiv_usd = s.usd;
                    SessionModelSlice {
                        display_name: format_model_display_name(&mid),
                        role_label: if mid == primary_model {
                            "主对话".to_string()
                        } else {
                            "主对话 · 辅助".to_string()
                        },
                        model_id: mid,
                        turns: s.turns,
                        input_tokens: s.inp,
                        cache_read_tokens: s.cr,
                        output_tokens: s.out,
                        total_tokens: tot,
                        cache_hit_pct: hit,
                        equiv_usd,
                    }
                })
                .collect();
            let root_equiv_usd: f64 = root_slices.iter().map(|m| m.equiv_usd).sum();
            let mut flow_equiv_usd: f64 = root_equiv_usd;
            root_slices.sort_by(|a, b| {
                let a_main = a.model_id == primary_model;
                let b_main = b.model_id == primary_model;
                b_main
                    .cmp(&a_main)
                    .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            });
            breakdown.extend(root_slices.clone());

            let short_raw: String = root_id.chars().take(4).collect();
            let short_id = format!("#{short_raw}");

            let mut child_nodes: Vec<SessionInstanceNode> = Vec::new();
            let mut child_slices: Vec<SessionModelSlice> = Vec::new();
            let mut any_child_busy = false;
            let mut max_err_streak = root_err_streak;
            let mut any_cache_drop = root_cache_drop;

            for (cid, c_agg) in child_by_sid {
                let c_db = self.summary_cache.rows.get(&cid);
                let c_rt = self.session_runtime.get(&cid);
                let c_not_idle = c_db.map(|r| r.not_fully_idle).unwrap_or(false);
                let c_blocked = c_db.map(|r| r.is_blocked_for_user).unwrap_or(false);
                let c_active_cmd = assigned_cmds.get(&cid).copied();
                let (c_state, mut c_action, c_state_secs) =
                    derive_instance_work_state_with_proc(
                        c_rt,
                        c_not_idle,
                        c_blocked,
                        c_agg.last_ts,
                        now,
                        c_active_cmd,
                    );
                let c_is_cmd_tool = c_rt
                    .map(|r| {
                        r.last_tool_names.iter().any(|t| {
                            matches!(
                                t.as_str(),
                                "run_command" | "send_command_input" | "command_status"
                            )
                        })
                    })
                    .unwrap_or(false);
                let c_action_detail = if c_state == "running" && c_is_cmd_tool {
                    if let Some(ap) = c_active_cmd {
                        ap.exe_name.clone()
                    } else {
                        c_rt.and_then(|r| r.last_tool_hint.clone())
                            .unwrap_or_default()
                    }
                } else {
                    c_rt.and_then(|r| r.last_tool_hint.clone())
                        .unwrap_or_default()
                };
                let c_active = is_busy_work_state(&c_state);
                if c_active {
                    any_child_busy = true;
                }
                let c_err = c_rt.map(|r| r.error_streak).unwrap_or(0);
                max_err_streak = max_err_streak.max(c_err);
                let c_drop = c_rt
                    .map(|r| {
                        r.last_cache_drop_ts > 0.0
                            && (now - r.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS
                    })
                    .unwrap_or(false);
                any_cache_drop = any_cache_drop || c_drop;
                let c_tps = c_rt.and_then(|r| r.last_output_tps);

                let c_short_raw: String = cid.chars().take(4).collect();
                let c_short = format!("#{c_short_raw}");
                let c_agent_type = self
                    .subagent_types
                    .get(&cid)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        c_db.and_then(|r| r.agent_name.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                if c_state == "running" && c_action == "思考输出" {
                    match c_agent_type.as_str() {
                        "browser" => c_action = "操控网页".to_string(),
                        "image-generator" => c_action = "生成图像".to_string(),
                        _ => {}
                    }
                }
                let c_label = self
                    .subagent_roles
                    .get(&cid)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        c_db.and_then(|r| r.title.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    })
                    .or_else(|| (!c_agent_type.is_empty()).then(|| c_agent_type.clone()))
                    .unwrap_or_else(|| "子代理".to_string());

                let mut c_models: Vec<SessionModelSlice> = c_agg
                    .by_model
                    .into_iter()
                    .map(|(mid, s)| {
                        let tot = s.inp.saturating_add(s.cr).saturating_add(s.out);
                        let den = s.inp.saturating_add(s.cr);
                        let hit = if den > 0 {
                            (s.cr as f64 / den as f64) * 100.0
                        } else {
                            0.0
                        };
                        let equiv_usd = s.usd;
                        SessionModelSlice {
                            display_name: format_model_display_name(&mid),
                            role_label: format!("{c_label} {c_short}"),
                            model_id: mid,
                            turns: s.turns,
                            input_tokens: s.inp,
                            cache_read_tokens: s.cr,
                            output_tokens: s.out,
                            total_tokens: tot,
                            cache_hit_pct: hit,
                            equiv_usd,
                        }
                    })
                    .collect();
                c_models.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));
                let c_equiv_usd: f64 = c_models.iter().map(|m| m.equiv_usd).sum();
                flow_equiv_usd += c_equiv_usd;

                if let Some(top_m) = c_models.first() {
                    let tot = c_agg.inp.saturating_add(c_agg.cr).saturating_add(c_agg.out);
                    let den = c_agg.inp.saturating_add(c_agg.cr);
                    let hit = if den > 0 {
                        (c_agg.cr as f64 / den as f64) * 100.0
                    } else {
                        0.0
                    };
                    child_slices.push(SessionModelSlice {
                        model_id: top_m.model_id.clone(),
                        display_name: top_m.display_name.clone(),
                        role_label: format!("{c_label} {c_short}"),
                        turns: c_agg.turns,
                        input_tokens: c_agg.inp,
                        cache_read_tokens: c_agg.cr,
                        output_tokens: c_agg.out,
                        total_tokens: tot,
                        cache_hit_pct: hit,
                        equiv_usd: c_equiv_usd,
                    });
                }

                let c_pool = c_agg
                    .pool_tokens
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(p, _)| p)
                    .or_else(|| {
                        c_models
                            .first()
                            .map(|m| classify_model_pool(&m.model_id).to_string())
                    })
                    .unwrap_or_else(|| pool.clone());

                let c_tot = c_agg.inp.saturating_add(c_agg.cr).saturating_add(c_agg.out);
                let c_den = c_agg.inp.saturating_add(c_agg.cr);
                let c_hit = if c_den > 0 {
                    (c_agg.cr as f64 / c_den as f64) * 100.0
                } else {
                    0.0
                };
                let c_pick = c_agg.last_real_ev.or(c_agg.last_ev);
                let c_last_turn_hit_pct = c_pick.as_ref().and_then(|(_, inp, cr, _)| {
                    let den = inp.saturating_add(*cr);
                    (den > 0).then(|| (*cr as f64 / den as f64) * 100.0)
                });
                let c_ctx_tokens = c_pick
                    .as_ref()
                    .map(|(_, inp, cr, _)| inp.saturating_add(*cr))
                    .unwrap_or(0);
                let c_ctx_limit = c_pick
                    .as_ref()
                    .map(|(_, _, _, m)| infer_context_limit(m, &self.pricing))
                    .unwrap_or_else(|| infer_context_limit(&primary_model, &self.pricing));
                let c_ctx_pct =
                    ((c_ctx_tokens as f64 / c_ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);
                let c_compact_count = self
                    .session_runtime
                    .get(&cid)
                    .map(|r| r.compact_count)
                    .unwrap_or(0);
                child_nodes.push(SessionInstanceNode {
                    kind: "subagent".to_string(),
                    label: c_label,
                    agent_type: c_agent_type,
                    session_id: cid,
                    short_id: c_short,
                    pool: c_pool,
                    is_active: c_active,
                    burn_rate_tpm: if c_state == "running" {
                        c_agg.tokens_5m as f64 / 5.0
                    } else {
                        0.0
                    },
                    work_state: c_state,
                    action_label: c_action,
                    action_detail: c_action_detail,
                    state_secs: c_state_secs,
                    last_output_tps: c_tps,
                    error_streak: c_err,
                    recent_cache_drop: c_drop,
                    turns: c_agg.turns,
                    total_tokens: c_tot,
                    cache_hit_pct: c_hit,
                    last_turn_hit_pct: c_last_turn_hit_pct,
                    context_tokens: c_ctx_tokens,
                    context_limit: c_ctx_limit,
                    context_pct: c_ctx_pct,
                    compact_count: c_compact_count,
                    equiv_usd: c_equiv_usd,
                    models: c_models,
                });
            }

            let active_children_refs: Vec<&SessionInstanceNode> = child_nodes
                .iter()
                .filter(|c| is_busy_work_state(&c.work_state))
                .collect();
            let active_subagent_count = active_children_refs.len() as u32;

            // 父子状态联动与多子代理冒泡：
            // 当存在活跃子代理且主会话在等待协同或处于 running/idle/just_done 时，冒泡子代理状态
            let root_waiting_sub = root_rt
                .map(|r| {
                    r.last_tool_names
                        .iter()
                        .any(|t| matches!(t.as_str(), "invoke_subagent" | "swarm" | "send_message"))
                })
                .unwrap_or(false);
            if active_subagent_count > 0
                && (root_waiting_sub
                    || matches!(root_state.as_str(), "running" | "idle" | "just_done"))
            {
                if let Some(top_child) = active_children_refs.iter().max_by(|a, b| {
                    work_state_priority(&a.work_state)
                        .cmp(&work_state_priority(&b.work_state))
                        .then_with(|| b.state_secs.cmp(&a.state_secs))
                }) {
                    if top_child.work_state != "running" {
                        root_state = top_child.work_state.clone();
                        root_action =
                            format!("子代理·{}", short_child_label(&top_child.action_label));
                        root_state_secs = top_child.state_secs;
                    } else if active_subagent_count == 1 {
                        root_state = "running".to_string();
                        root_action =
                            format!("子代理·{}", short_child_label(&top_child.action_label));
                        root_state_secs = top_child.state_secs;
                    } else {
                        let first_lbl = short_child_label(&active_children_refs[0].action_label);
                        let all_same = active_children_refs
                            .iter()
                            .all(|c| short_child_label(&c.action_label) == first_lbl);
                        root_state = "running".to_string();
                        if all_same {
                            root_action = format!("子代理×{}·{}", active_subagent_count, first_lbl);
                        } else {
                            root_action = format!("子代理×{}", active_subagent_count);
                        }
                        root_state_secs = top_child.state_secs;
                    }
                }
            }
            let root_is_active = is_busy_work_state(&root_state);

            let r_pick = root_last_real_ev.or(root_last_ev);
            let root_last_turn_hit_pct = r_pick.as_ref().and_then(|(_, inp, cr, _)| {
                let den = inp.saturating_add(*cr);
                (den > 0).then(|| (*cr as f64 / den as f64) * 100.0)
            });

            if root_turns > 0 {
                let r_tot = root_in.saturating_add(root_cr).saturating_add(root_out);
                let r_den = root_in.saturating_add(root_cr);
                let r_hit = if r_den > 0 {
                    (root_cr as f64 / r_den as f64) * 100.0
                } else {
                    0.0
                };
                let r_ctx_tokens = r_pick
                    .as_ref()
                    .map(|(_, inp, cr, _)| inp.saturating_add(*cr))
                    .unwrap_or(primary_ctx);
                let r_ctx_limit = r_pick
                    .as_ref()
                    .map(|(_, _, _, m)| infer_context_limit(m, &self.pricing))
                    .unwrap_or(ctx_limit);
                let r_ctx_pct =
                    ((r_ctx_tokens as f64 / r_ctx_limit.max(1) as f64) * 100.0).clamp(0.0, 100.0);
                instances.push(SessionInstanceNode {
                    kind: "main".to_string(),
                    label: "主对话".to_string(),
                    agent_type: String::new(),
                    session_id: root_id.clone(),
                    short_id: short_id.clone(),
                    pool: root_pool,
                    is_active: root_is_active,
                    burn_rate_tpm: if root_state == "running" {
                        root_tokens_5m as f64 / 5.0
                    } else {
                        0.0
                    },
                    work_state: root_state.clone(),
                    action_label: root_action.clone(),
                    action_detail: root_action_detail,
                    state_secs: root_state_secs,
                    last_output_tps: root_tps,
                    error_streak: root_err_streak,
                    recent_cache_drop: root_cache_drop,
                    turns: root_turns,
                    total_tokens: r_tot,
                    cache_hit_pct: r_hit,
                    last_turn_hit_pct: root_last_turn_hit_pct,
                    context_tokens: r_ctx_tokens,
                    context_limit: r_ctx_limit,
                    context_pct: r_ctx_pct,
                    compact_count: root_rt.map(|r| r.compact_count).unwrap_or(0),
                    equiv_usd: root_equiv_usd,
                    models: root_slices,
                });
            }

            child_slices.sort_by(|a, b| b.total_tokens.cmp(&a.total_tokens));
            breakdown.extend(child_slices);
            child_nodes.sort_by(|a, b| {
                work_state_priority(&b.work_state)
                    .cmp(&work_state_priority(&a.work_state))
                    .then_with(|| b.is_active.cmp(&a.is_active))
                    .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            });
            instances.extend(child_nodes);

            // 聚合主任务状态：waiting_input > waiting_approval > stalled > running > just_done > idle
            let mut flow_state = root_state.clone();
            let mut flow_action = root_action.clone();
            let mut flow_secs = root_state_secs;
            let mut flow_tps = root_tps;

            if let Some(best) = instances.iter().max_by(|a, b| {
                work_state_priority(&a.work_state)
                    .cmp(&work_state_priority(&b.work_state))
                    .then_with(|| {
                        // 同优先级下优先保留已冒泡子代理汇总文案的主对话节点
                        let a_bubbled = a.kind == "main" && active_subagent_count > 0;
                        let b_bubbled = b.kind == "main" && active_subagent_count > 0;
                        a_bubbled.cmp(&b_bubbled)
                    })
                    .then_with(|| b.state_secs.cmp(&a.state_secs))
            }) {
                flow_state = best.work_state.clone();
                flow_action = best.action_label.clone();
                flow_secs = best.state_secs;
                if best.last_output_tps.is_some() {
                    flow_tps = best.last_output_tps;
                }
            }

            let workspace_name = root_db.and_then(|r| r.workspace_name.clone());
            let title = root_db
                .and_then(|r| r.title.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| self.session_titles.get(&root_id).cloned())
                .unwrap_or_else(|| format!("任务 {short_id}"));
            let total_tokens = total_in.saturating_add(total_cr).saturating_add(total_out);
            let hit_denom = total_in.saturating_add(total_cr);
            let cache_hit_pct = if hit_denom > 0 {
                (total_cr as f64 / hit_denom as f64) * 100.0
            } else {
                0.0
            };

            let flow_last_turn_hit_pct = root_last_turn_hit_pct.or_else(|| {
                let d = last_ev
                    .input_tokens
                    .saturating_add(last_ev.cache_read_tokens);
                (d > 0).then(|| (last_ev.cache_read_tokens as f64 / d as f64) * 100.0)
            });

            rows.push(SessionFlowRow {
                session_id: root_id,
                short_id,
                title,
                workspace_name,
                last_ts: last_ev.ts,
                is_active: root_is_active || any_child_busy,
                pool,
                pools_used,
                burn_rate_tpm: if flow_state == "running" {
                    total_tokens_5m as f64 / 5.0
                } else {
                    0.0
                },
                work_state: flow_state,
                action_label: flow_action,
                state_secs: flow_secs,
                last_output_tps: flow_tps,
                error_streak: max_err_streak,
                recent_cache_drop: any_cache_drop,
                primary_display: format_model_display_name(&primary_model),
                thinking_level: extract_thinking_level(&primary_model),
                primary_model,
                subagent_count,
                active_subagent_count,
                turns: evs.len() as u32,
                active_secs: active_secs_f.round() as u64,
                input_tokens: total_in,
                cache_read_tokens: total_cr,
                output_tokens: total_out,
                total_tokens,
                cache_hit_pct,
                last_turn_hit_pct: flow_last_turn_hit_pct,
                context_tokens: primary_ctx,
                context_limit: ctx_limit,
                context_pct: ctx_pct,
                compact_count: root_rt.map(|r| r.compact_count).unwrap_or(0),
                equiv_usd: flow_equiv_usd,
                breakdown,
                instances,
            });
        }

        // 补充尚未产生首条 token 事件但已写入 USER_INPUT 且非 idle 的实时会话
        for (sid, rt) in &self.session_runtime {
            let root = self.resolve_root_session(sid);
            if seen_sids.contains(sid) || seen_sids.contains(root) {
                continue;
            }
            let db_row = self.summary_cache.rows.get(sid);
            if let Some(db) = db_row {
                if db.nesting_depth > 0 || db.parent_id.is_some() {
                    continue;
                }
            }
            let activity_ts = rt.last_ts.max(rt.last_file_mtime);
            if let Some(c) = cutoff_ts {
                if activity_ts > 0.0 && activity_ts < c {
                    continue;
                }
            }
            let not_fully_idle = db_row.map(|r| r.not_fully_idle).unwrap_or(false);
            let is_blocked_for_user = db_row.map(|r| r.is_blocked_for_user).unwrap_or(false);
            let rt_active_cmd = assigned_cmds.get(sid).copied();
            let (st, act, secs) = derive_instance_work_state_with_proc(
                Some(rt),
                not_fully_idle,
                is_blocked_for_user,
                0.0,
                now,
                rt_active_cmd,
            );
            if st == "idle" {
                continue;
            }
            let mid = self
                .session_last_model
                .get(sid)
                .cloned()
                .unwrap_or_default();
            let pool = if mid.is_empty() {
                "ag_gem".to_string()
            } else {
                classify_model_pool(&mid).to_string()
            };
            if norm_pool != "all" && pool != norm_pool {
                continue;
            }
            seen_sids.insert(sid.clone());

            let short_raw: String = sid.chars().take(4).collect();
            let short_id = format!("#{short_raw}");
            let title = db_row
                .and_then(|r| r.title.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| self.session_titles.get(sid).cloned())
                .unwrap_or_else(|| format!("任务 {short_id}"));
            let workspace_name = db_row.and_then(|r| r.workspace_name.clone());
            let is_active = is_busy_work_state(&st);
            let recent_cache_drop = rt.last_cache_drop_ts > 0.0
                && (now - rt.last_cache_drop_ts) <= RECENT_CACHE_DROP_SECS;
            let ctx_limit = if mid.is_empty() {
                infer_context_limit("system-aux", &self.pricing)
            } else {
                infer_context_limit(&mid, &self.pricing)
            };
            let primary_display = if mid.is_empty() {
                String::new()
            } else {
                format_model_display_name(&mid)
            };
            let thinking_level = if mid.is_empty() {
                String::new()
            } else {
                extract_thinking_level(&mid)
            };
            let last_ts = if activity_ts > 0.0 { activity_ts } else { now };

            let inst = SessionInstanceNode {
                kind: "main".to_string(),
                label: "主对话".to_string(),
                agent_type: String::new(),
                session_id: sid.clone(),
                short_id: short_id.clone(),
                pool: pool.clone(),
                is_active,
                work_state: st.clone(),
                action_label: act.clone(),
                action_detail: rt.last_tool_hint.clone().unwrap_or_default(),
                state_secs: secs,
                last_output_tps: rt.last_output_tps,
                burn_rate_tpm: 0.0,
                error_streak: rt.error_streak,
                recent_cache_drop,
                turns: 0,
                total_tokens: 0,
                cache_hit_pct: 0.0,
                last_turn_hit_pct: None,
                context_tokens: 0,
                context_limit: ctx_limit,
                context_pct: 0.0,
                compact_count: rt.compact_count,
                equiv_usd: 0.0,
                models: Vec::new(),
            };

            rows.push(SessionFlowRow {
                session_id: sid.clone(),
                short_id,
                title,
                workspace_name,
                last_ts,
                is_active,
                pool: pool.clone(),
                pools_used: vec![pool],
                work_state: st,
                action_label: act,
                state_secs: secs,
                last_output_tps: rt.last_output_tps,
                burn_rate_tpm: 0.0,
                error_streak: rt.error_streak,
                recent_cache_drop,
                primary_model: mid,
                primary_display,
                thinking_level,
                subagent_count: 0,
                active_subagent_count: 0,
                turns: 0,
                active_secs: 0,
                input_tokens: 0,
                cache_read_tokens: 0,
                output_tokens: 0,
                total_tokens: 0,
                cache_hit_pct: 0.0,
                last_turn_hit_pct: None,
                context_tokens: 0,
                context_limit: ctx_limit,
                context_pct: 0.0,
                compact_count: rt.compact_count,
                equiv_usd: 0.0,
                breakdown: Vec::new(),
                instances: vec![inst],
            });
        }

        rows.sort_by(|a, b| {
            b.last_ts
                .partial_cmp(&a.last_ts)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        rows.truncate(24);
        rows
    }
}
