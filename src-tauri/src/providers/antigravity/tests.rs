use super::session_flow::{
    derive_instance_work_state, simplify_model_short_name, work_state_priority,
};
use super::telemetry::{load_calib, load_history};
use super::*;
use crate::analytics::{solve_three_weights, STANDARD_WEIGHTED_PER_REAL};
use crate::config::atomic_write_json;
use crate::pricing::{
    builtin_fallback_pricing, classify_model_pool, default_model_rates, infer_context_limit,
    is_dated_snapshot_suffix, model_rates_with_pricing,
};
use crate::turn_log;
use rusqlite::Connection;
use std::fs::{self, File};
use std::io::Write;

#[test]
fn test_classify_model_pool() {
    assert_eq!(classify_model_pool("claude-sonnet-4-5"), "ag_cg");
    assert_eq!(classify_model_pool("models/claude-3-7-opus"), "ag_cg");
    assert_eq!(classify_model_pool("gpt-4o"), "ag_cg");
    assert_eq!(classify_model_pool("o3-mini"), "ag_cg");
    assert_eq!(classify_model_pool("gemini-2.5-pro"), "ag_gem");
    assert_eq!(classify_model_pool("4-neon"), "ag_gem");
}

#[test]
fn test_incremental_scan_and_strict_threshold() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_tel_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    let brain_dir = tmp_root.join("brain");
    let log_dir = brain_dir.join("sess-1").join(".system_generated").join("logs");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    let t_path = log_dir.join("transcript.jsonl");
    let now = now_unix_secs();
    let u1 = serde_json::json!({
        "type": "USER_INPUT",
        "content": "<USER_REQUEST>测试第一句标题提取</USER_REQUEST>"
    });
    let l1 = serde_json::json!({
        "type": "PLANNER_RESPONSE",
        "model": "claude-sonnet-4-5",
        "created_at": now - 60.0,
        "input_tokens": 25000,
        "cache_read_tokens": 0,
        "output_tokens": 1000
    });
    {
        let mut f = File::create(&t_path).unwrap();
        writeln!(f, "{}", u1).unwrap();
        writeln!(f, "{}", l1).unwrap();
    }

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir.clone()));
    let d1 = tel.scan_incremental();
    assert_eq!(d1.new_turns, 1);
    assert!(d1.had_cache_drop);

    tel.record_quota_observation(&data_dir, "ag_cg", 10.0, None, now - 100.0);
    let recorded = tel.record_quota_observation(&data_dir, "ag_cg", 11.25, None, now);
    assert!(recorded);

    let ins = tel.build_insights("ag_cg", "5h", "auto");
    assert!(ins.has_data);
    assert_eq!(ins.models[0].sample_count, 1);
    assert_eq!(ins.models[0].est_multiplier, None);
    assert_eq!(ins.sessions[0].title, "测试第一句标题提取");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_dual_track_calib_and_snapshot_filter() {
    assert!(is_calib_ready(5, 3.0));
    assert!(!is_calib_ready(4, 3.0));
    assert!(is_calib_ready(3, 5.0));
    assert!(!is_calib_ready(3, 4.9));
    assert!(!is_calib_ready(2, 10.0));

    assert!(is_dated_snapshot_suffix("claude-3-5-sonnet-20240229"));
    assert!(is_dated_snapshot_suffix("gpt-4o-20250101"));
    assert!(is_dated_snapshot_suffix("gpt-4-0125"));
    assert!(is_dated_snapshot_suffix("gpt-4-0613"));
    assert!(is_dated_snapshot_suffix("gemini-2.5-pro-preview-05-06"));
    assert!(is_dated_snapshot_suffix("gpt-4o-2024-08-06"));
    assert!(!is_dated_snapshot_suffix("gemini-2.5-pro"));
    assert!(!is_dated_snapshot_suffix("claude-sonnet-4"));
    assert!(!is_dated_snapshot_suffix("gpt-4.1"));
    assert!(!is_dated_snapshot_suffix("o4-mini"));
}

#[test]
fn test_work_state_derivation_and_error_streak() {
    let now = now_unix_secs();
    let mut rt = SessionRuntimeState {
        last_event_type: "PLANNER_RESPONSE".to_string(),
        last_tool_names: vec!["ask_question".to_string()],
        last_ts: now - 30.0,
        last_file_mtime: now - 30.0,
        ..Default::default()
    };
    let (st, act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(st, "waiting_input");
    assert_eq!(act, "等待答复");
    // is_blocked_for_user = true -> 0 秒直接判为 waiting_approval
    let mut rt_now = rt.clone();
    rt_now.last_ts = now;
    rt_now.last_file_mtime = now;
    assert_eq!(
        derive_instance_work_state(Some(&rt_now), true, true, 0.0, now).0,
        "waiting_approval"
    );
    // 超过 15 分钟僵尸锁降级为 idle
    rt.last_ts = now - 950.0;
    rt.last_file_mtime = now - 950.0;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "idle"
    );

    // 终端命令工具 (run_command) 无活跃子进程时 >= 5s -> waiting_approval ("等命令审批")；< 5s 为 running
    rt.last_tool_names = vec!["run_command".to_string()];
    rt.last_tool_bypass_sandbox = false;
    rt.last_ts = now - 3.5;
    rt.last_file_mtime = now - 3.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "running"
    );
    rt.last_ts = now - 5.5;
    rt.last_file_mtime = now - 5.5;
    let (cmd_wait_st, cmd_wait_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(cmd_wait_st, "waiting_approval");
    assert_eq!(cmd_wait_act, "等命令审批");

    // run_command 携带 BypassSandbox: true/"true" 时，2 秒即判 waiting_approval ("等授权确认")
    let parsed_bypass: RawTranscriptLine = serde_json::from_str(
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"BypassSandbox":"true","CommandLine":"echo hi"}}]}"#,
    )
    .unwrap();
    assert_eq!(parsed_bypass.tool_calls.names, vec!["run_command".to_string()]);
    assert!(parsed_bypass.tool_calls.has_bypass);
    let parsed_bypass_bool: RawTranscriptLine = serde_json::from_str(
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"BypassSandbox":true}}]}"#,
    )
    .unwrap();
    assert!(parsed_bypass_bool.tool_calls.has_bypass);
    rt.last_tool_bypass_sandbox = true;
    rt.last_ts = now - 1.5;
    rt.last_file_mtime = now - 1.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "running"
    );
    rt.last_ts = now - 2.1;
    rt.last_file_mtime = now - 2.1;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "waiting_approval"
    );
    rt.last_tool_bypass_sandbox = false;

    rt.last_tool_names = vec!["browser".to_string()];
    rt.last_ts = now - 12.0;
    rt.last_file_mtime = now - 12.0;
    let (br_st, br_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(br_st, "running");
    assert_eq!(br_act, "操控网页");
    rt.last_ts = now - 15.5;
    rt.last_file_mtime = now - 15.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "waiting_approval"
    );

    rt.last_tool_names = vec!["call_mcp_tool".to_string()];
    rt.last_ts = now - 12.0;
    rt.last_file_mtime = now - 12.0;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "running"
    );
    rt.last_ts = now - 15.5;
    rt.last_file_mtime = now - 15.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "waiting_approval"
    );

    // 纯瞬间本地文件工具 >= 4s -> waiting_approval (< 4s 为 running)
    rt.last_tool_names = vec!["read_file".to_string()];
    rt.last_ts = now - 3.5;
    rt.last_file_mtime = now - 3.5;
    let (rf_st, rf_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(rf_st, "running");
    assert_eq!(rf_act, "检索代码");
    rt.last_ts = now - 4.5;
    rt.last_file_mtime = now - 4.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "waiting_approval"
    );

    // 连续审批：GENERIC 扣减 pending_tool_count，未清零前仍可触发审批，清零后转思考输出
    rt.last_event_type = "GENERIC".to_string();
    rt.last_tool_names = vec!["read_file".to_string(), "edit_file".to_string()];
    rt.pending_tool_count = 1;
    rt.last_ts = now - 4.5;
    rt.last_file_mtime = now - 4.5;
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).0,
        "waiting_approval"
    );
    rt.pending_tool_count = 0;
    let (clr_st, clr_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(clr_st, "running");
    assert_eq!(clr_act, "思考输出");

    // 卡顿分级：0~59s running("思考输出")，60~119s possibly_stalled("可能卡顿")，>=120s stalled("响应卡顿")
    rt.last_event_type = "USER_INPUT".to_string();
    rt.last_tool_names.clear();
    rt.last_ts = now - 30.0;
    rt.last_file_mtime = now - 30.0;
    let (t0_st, t0_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(t0_st, "running");
    assert_eq!(t0_act, "思考输出");

    rt.last_ts = now - 65.0;
    rt.last_file_mtime = now - 65.0;
    let (t1_st, t1_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(t1_st, "possibly_stalled");
    assert_eq!(t1_act, "可能断流");

    rt.last_ts = now - 125.0;
    rt.last_file_mtime = now - 125.0;
    let (t2_st, t2_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(t2_st, "stalled");
    assert_eq!(t2_act, "响应超时");

    // PLANNER_RESPONSE 无工具且 <= 60s -> 即使 not_fully_idle=true 也判 just_done ("已完成")
    rt.last_event_type = "PLANNER_RESPONSE".to_string();
    rt.last_ts = now - 30.0;
    rt.last_file_mtime = now - 30.0;
    let (done_st, done_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(done_st, "just_done");
    assert_eq!(done_act, "已完成");

    // > 60s 回到 idle
    rt.last_ts = now - 65.0;
    rt.last_file_mtime = now - 65.0;
    assert_eq!(
        derive_instance_work_state(Some(&rt), false, false, 0.0, now).0,
        "idle"
    );

    // stalled 优先级高于 waiting_input
    assert!(work_state_priority("stalled") > work_state_priority("waiting_input"));
    assert!(work_state_priority("waiting_input") > work_state_priority("waiting_approval"));
    assert!(work_state_priority("waiting_approval") > work_state_priority("running"));
    assert_eq!(simplify_model_short_name("claude-sonnet-4-5"), "Sonnet");
    assert_eq!(simplify_model_short_name("4-neon"), "Neon");
}

#[test]
fn test_pool_live_state_active_only_burn_rate_and_badges() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_pool_live_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    let brain_dir = tmp_root.join("brain");
    let log_dir = brain_dir.join("sess-gem").join(".system_generated").join("logs");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    let now = now_unix_secs();
    let t_path = log_dir.join("transcript.jsonl");
    let l1 = serde_json::json!({
        "type": "PLANNER_RESPONSE",
        "model": "gemini-4-neon",
        "created_at": now - 20.0,
        "input_tokens": 5000,
        "cache_read_tokens": 5000,
        "output_tokens": 500
    });
    {
        let mut f = File::create(&t_path).unwrap();
        writeln!(f, "{}", l1).unwrap();
    }

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir));
    tel.scan_incremental();

    // PLANNER_RESPONSE 无工具且 not_fully_idle=false -> just_done，running_count=0 => 烧速必须为 0
    let summary = tel.live_work_summary();
    assert_eq!(summary.running_count, 0);
    assert_eq!(summary.just_done_count, 1);
    assert_eq!(summary.total_burn_rate_tpm, 0.0);
    let gem_live = summary.by_source.get("ag_gem").unwrap();
    assert_eq!(gem_live.top_state, "just_done");
    assert_eq!(gem_live.top_action, "已完成");
    assert_eq!(gem_live.burn_rate_tpm, 0.0);
    assert_eq!(gem_live.active_model, "");

    let badges = tel.build_pool_badges_for_window("5h");
    assert_eq!(badges["ag_gem"].total_tokens, 10500);
    assert_eq!(badges["ag_gem"].burn_rate_tpm, 0.0);
    assert_eq!(badges["ag_cg"].total_tokens, 0);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_weekly_pool_capacity_multi_model_composite() {
    assert!(is_weekly_calib_ready(5, 1.5));
    assert!(!is_weekly_calib_ready(4, 1.5));
    assert!(is_weekly_calib_ready(3, 2.5));
    assert!(!is_weekly_calib_ready(3, 2.4));

    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_weekly_cap_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    // 5 次跳变分散在 2 个模型上，累计仅 2.0%，单模型均未达 7d 准入门槛
    tel.calib.weekly_models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 120_000.0,
            sum_usd: 0.0,
            sum_pct: 1.2,
            sum_pct_usd: 0.0,
            samples: 3,
            raw_obs: Vec::new(),
        },
    );
    tel.calib.weekly_models.insert(
        "gemini-2.5-flash".to_string(),
        ModelCalibEntry {
            sum_weighted: 80_000.0,
            sum_usd: 0.0,
            sum_pct: 0.8,
            sum_pct_usd: 0.0,
            samples: 2,
            raw_obs: Vec::new(),
        },
    );

    let caps = tel.build_pool_caps_map(true);
    let gem = caps.get("ag_gem").unwrap();
    assert_eq!(gem.total_samples, 5);
    assert_eq!(gem.baseline_model.as_deref(), Some("多模型综合估算"));
    let est = gem.est_capacity_tokens.expect("should estimate weekly pool capacity");
    assert!((est - 10_000_000.0).abs() < 1e-6);
    // 无事件/记录时，多模型综合估算兜底按 ag_gem 默认单价 $1.25/M 估值
    let usd = gem.est_capacity_usd.expect("should fallback usd estimate for composite");
    assert!((usd - 12.5).abs() < 1e-6);

    // 5h 轨道在同样样本数下（< 3.0%）仍不放行
    let gem_5h = &tel.build_pool_caps_map(false)["ag_gem"];
    assert!(gem_5h.est_capacity_tokens.is_none());
    assert!(gem_5h.est_capacity_usd.is_none());

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_pool_capacity_usd_single_and_composite() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_cap_usd_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    // 1) 单模型基准：claude-sonnet-4 ($3.00/M input)，cap = 5_000_000 -> $15.00
    tel.calib.models.insert(
        "claude-sonnet-4-6".to_string(),
        ModelCalibEntry {
            sum_weighted: 250_000.0,
            sum_usd: 0.0,
            sum_pct: 5.0,
            sum_pct_usd: 0.0,
            samples: 4,
            raw_obs: Vec::new(),
        },
    );
    // 2) 多模型综合估算（ag_gem 5h）：总样本=5, 总跳变=4.0% 达标，但单模型均未达 5h 门槛；cap = 10_000_000
    tel.calib.models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 200_000.0,
            sum_usd: 0.0,
            sum_pct: 2.0,
            sum_pct_usd: 0.0,
            samples: 3,
            raw_obs: Vec::new(),
        },
    );
    tel.calib.models.insert(
        "gemini-2.5-flash".to_string(),
        ModelCalibEntry {
            sum_weighted: 200_000.0,
            sum_usd: 0.0,
            sum_pct: 2.0,
            sum_pct_usd: 0.0,
            samples: 2,
            raw_obs: Vec::new(),
        },
    );
    // 添加 2 条近期事件：1M pro ($1.25) + 1M flash ($0.15) => 平均 $0.70 / 1M weighted tokens
    tel.events.push(TokenEvent {
        ts: now_unix_secs() - 60.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        session_id: "s1".to_string(),
        input_tokens: 1_000_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now_unix_secs() - 30.0,
        model: "gemini-2.5-flash".to_string(),
        pool: "ag_gem".to_string(),
        session_id: "s2".to_string(),
        input_tokens: 1_000_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        is_cache_drop: false,
    });

    let caps = tel.build_pool_caps_map(false);
    let cg = &caps["ag_cg"];
    assert!((cg.est_capacity_tokens.unwrap() - 5_000_000.0).abs() < 1e-6);
    assert!((cg.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

    let gem = &caps["ag_gem"];
    assert_eq!(gem.baseline_model.as_deref(), Some("多模型综合估算"));
    assert!((gem.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);
    assert!((gem.est_capacity_usd.unwrap() - 7.0).abs() < 1e-6);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_summary_db_blocked_column_pragma_probe() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_db_probe_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root).unwrap();
    let db_path = tmp_root.join("conversation_summaries.db");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                workspace_uris TEXT,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                agent_name TEXT,
                not_fully_idle INTEGER,
                waiting_for_approval INTEGER
            );
            INSERT INTO conversation_summaries VALUES ('s1', '测试', '', '', 0, '', 1, 1);
            INSERT INTO conversation_summaries VALUES ('s2', '测试2', '', '', 0, '', 1, 0);",
        )
        .unwrap();
    }

    let mut cache = SummaryMetaCache::new(Some(tmp_root.clone()));
    assert!(cache.refresh_if_needed());
    assert_eq!(cache.blocked_col, Some(Some("waiting_for_approval".to_string())));
    assert!(cache.rows.get("s1").unwrap().is_blocked_for_user);
    assert!(!cache.rows.get("s2").unwrap().is_blocked_for_user);

    let now = now_unix_secs();
    let (st, act, _) = derive_instance_work_state(None, true, true, now, now);
    assert_eq!(st, "waiting_approval");
    assert_eq!(act, "等待审批");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_hydrogen_pricing_and_quota_anchor_outlier_rejection() {
    assert_eq!(classify_model_pool("gemini-4-hydrogen"), "ag_gem");
    assert_eq!(simplify_model_short_name("gemini-4-hydrogen"), "Hydrogen");
    let fallback = builtin_fallback_pricing();
    assert_eq!(
        model_rates_with_pricing(&fallback, "gemini-4-hydrogen"),
        (1.50, 0.075, 7.50)
    );
    assert_eq!(default_model_rates("4-hydrogen"), (1.50, 0.075, 7.50));
    assert_eq!(infer_context_limit("gemini-4-neon", &fallback), 512_000);
    assert_eq!(infer_context_limit("gemini-4-hydrogen", &fallback), 512_000);
    assert_eq!(infer_context_limit("gemini-4-helium", &fallback), 512_000);
    assert_eq!(infer_context_limit("gemini-4-carbon", &fallback), 512_000);
    assert_eq!(infer_context_limit("gemini-2.5-flash", &fallback), 1_000_000);

    let tmp_root = std::env::temp_dir()
        .join(format!("gem_quota_anchor_outlier_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let push_ev = |tel: &mut LocalTelemetry, ts: f64, in_tok: u64| {
        tel.events.push(TokenEvent {
            ts,
            model: "claude-sonnet-4".to_string(),
            pool: "ag_cg".to_string(),
            input_tokens: in_tok,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-anchor".to_string(),
            is_cache_drop: false,
        });
    };

    // 1) 冷启动整数跳变过滤：10.0 -> 11.0 跳过，清除 cold_anchor 后 11.0 -> 12.0 才入账
    let reset_a = now + 10_000.0;
    assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 10.0, Some(reset_a), now - 500.0));
    push_ev(&mut tel, now - 490.0, 50_000);
    assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 11.0, Some(reset_a), now - 480.0));
    assert!(!tel.calib.pool_anchors["ag_cg"].cold_anchor);

    // 连续 3 个正常样本：每 1% 对应 50k input ($0.15) => 满池 $15.00
    push_ev(&mut tel, now - 400.0, 50_000);
    assert!(tel.record_quota_observation(&data_dir, "ag_cg", 12.0, Some(reset_a), now - 390.0));
    push_ev(&mut tel, now - 300.0, 100_000);
    assert!(tel.record_quota_observation(&data_dir, "ag_cg", 14.0, Some(reset_a), now - 290.0));
    push_ev(&mut tel, now - 200.0, 150_000);
    assert!(tel.record_quota_observation(&data_dir, "ag_cg", 17.0, Some(reset_a), now - 190.0));

    // 2) 离群剔除（> 中位数 3.5 倍）：0.5% 对应 500k ($1.50 -> 推算 $300 >> $15*3.5) 应被剔除
    push_ev(&mut tel, now - 100.0, 500_000);
    assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 17.5, Some(reset_a), now - 90.0));
    assert_eq!(tel.calib.recent_samples["ag_cg"].len(), 3);

    // 3) reset_ts 变化 (>120s) 视为新一轮重置，重建 cold_anchor 并跳过计入
    let reset_b = reset_a + 18_000.0;
    push_ev(&mut tel, now - 50.0, 50_000);
    assert!(!tel.record_quota_observation(&data_dir, "ag_cg", 18.5, Some(reset_b), now - 40.0));
    assert!(tel.calib.pool_anchors["ag_cg"].cold_anchor);
    assert_eq!(tel.calib.pool_anchors["ag_cg"].reset_ts, Some(reset_b));

    // 验证美元容量直推：$15.00
    let caps = tel.build_pool_caps_map(false);
    let cg = &caps["ag_cg"];
    assert!((cg.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_insights_cycle_aligned_with_reset_ts() {
    let tmp_root = std::env::temp_dir()
        .join(format!("gem_quota_cycle_align_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    // 7d 测试：reset_ts = now + 2d => 周期起点 = now - 5d
    // now - 6d 的事件在滑动 7d 内但在本重置周期外；now - 1d 在本周期内
    tel.events.push(TokenEvent {
        ts: now - 6.0 * 86_400.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 100_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-old".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 1.0 * 86_400.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 40_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-cur".to_string(),
        is_cache_drop: false,
    });
    // 5h 测试：reset_ts = now + 2h => 周期起点 = now - 3h
    // now - 4h 的事件在滑动 5h 内但在 5h 重置周期外；now - 1h 在本周期内
    tel.events.push(TokenEvent {
        ts: now - 4.0 * 3_600.0,
        model: "claude-sonnet-4".to_string(),
        pool: "ag_cg".to_string(),
        input_tokens: 25_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "cg-old".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 1.0 * 3_600.0,
        model: "claude-sonnet-4".to_string(),
        pool: "ag_cg".to_string(),
        input_tokens: 12_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "cg-cur".to_string(),
        is_cache_drop: false,
    });

    let resets = HashMap::from([
        ("ag_gem", (Some(now + 3_600.0), Some(now + 2.0 * 86_400.0))),
        ("ag_cg", (Some(now + 2.0 * 3_600.0), Some(now + 4.0 * 86_400.0))),
    ]);

    // 单池 cycle_7d：按 reset_ts - 7d 截断，cycle_aligned = true
    let gem_cyc_7d = tel.build_insights_payload("ag_gem", "cycle_7d", "auto", &resets);
    assert!(gem_cyc_7d.cycle_aligned);
    assert_eq!(gem_cyc_7d.window, "cycle_7d");
    assert_eq!(gem_cyc_7d.input_tokens, 40_000);
    assert_eq!(gem_cyc_7d.pool_badges["ag_gem"].total_tokens, 40_000);

    // 单池 7d / week：始终滑动近 7 天，cycle_aligned = false，包含 6 天前事件
    let gem_slide_7d = tel.build_insights_payload("ag_gem", "7d", "auto", &resets);
    assert!(!gem_slide_7d.cycle_aligned);
    assert_eq!(gem_slide_7d.window, "week");
    assert_eq!(gem_slide_7d.input_tokens, 140_000);

    // 单池 cycle_5h：按 reset_ts - 5h 截断，cycle_aligned = true
    let cg_cyc_5h = tel.build_insights_payload("ag_cg", "cycle_5h", "auto", &resets);
    assert!(cg_cyc_5h.cycle_aligned);
    assert_eq!(cg_cyc_5h.window, "cycle_5h");
    assert_eq!(cg_cyc_5h.input_tokens, 12_000);
    assert_eq!(cg_cyc_5h.pool_badges["ag_cg"].total_tokens, 12_000);

    // 单池 5h：始终滑动近 5 小时，cycle_aligned = false，包含 4 小时前事件
    let cg_slide_5h = tel.build_insights_payload("ag_cg", "5h", "auto", &resets);
    assert!(!cg_slide_5h.cycle_aligned);
    assert_eq!(cg_slide_5h.window, "5h");
    assert_eq!(cg_slide_5h.input_tokens, 37_000);

    // all 视图即便传入 cycle_7d 也回退滑动 7d，cycle_aligned = false，包含全部事件
    let all_7d = tel.build_insights_payload("all", "cycle_7d", "auto", &resets);
    assert!(!all_7d.cycle_aligned);
    assert_eq!(all_7d.input_tokens, 177_000);

    // 已过期 reset_ts <= now 时 cycle_7d 回退滑动窗口，cycle_aligned = false
    let expired_resets = HashMap::from([("ag_gem", (None, Some(now - 60.0)))]);
    let gem_fallback = tel.build_insights_payload("ag_gem", "cycle_7d", "auto", &expired_resets);
    assert!(!gem_fallback.cycle_aligned);
    assert_eq!(gem_fallback.input_tokens, 140_000);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_quota_step_threshold_trimmed_cap_and_huber_irls() {
    let tmp_root = std::env::temp_dir()
        .join(format!("gem_quota_robust_upgrade_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    // 1) 5h >= 0.5% 与 7d >= 0.3% 最小步长门槛 + 小步长不推进锚点累积
    assert!(!tel.record_quota_observation(&data_dir, "ag_gem", 10.0, None, now - 500.0));
    tel.events.push(TokenEvent {
        ts: now - 490.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 40_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-step".to_string(),
        is_cache_drop: false,
    });
    // +0.4% < 0.5% -> 拒绝且锚点停留在 10.0
    assert!(!tel.record_quota_observation(&data_dir, "ag_gem", 10.4, None, now - 480.0));
    assert!((tel.calib.pool_anchors["ag_gem"].pct - 10.0).abs() < 1e-6);
    // 累积跨过 0.5% (10.0 -> 10.6) -> 采纳并推进锚点至 10.6
    tel.events.push(TokenEvent {
        ts: now - 470.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 20_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-step".to_string(),
        is_cache_drop: false,
    });
    assert!(tel.record_quota_observation(&data_dir, "ag_gem", 10.6, None, now - 460.0));
    assert!((tel.calib.pool_anchors["ag_gem"].pct - 10.6).abs() < 1e-6);

    // 7d (_wk) 门槛 0.3%: +0.2% 拒绝不推进锚点，+0.35% 采纳
    assert!(!tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.0, None, now - 450.0));
    tel.events.push(TokenEvent {
        ts: now - 440.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 100_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-step".to_string(),
        is_cache_drop: false,
    });
    assert!(!tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.2, None, now - 430.0));
    assert!((tel.calib.pool_anchors["ag_gem_wk"].pct - 20.0).abs() < 1e-6);
    assert!(tel.record_quota_observation(&data_dir, "ag_gem_wk", 20.35, None, now - 420.0));

    // 混模型窗口：保留池级 recent_samples 与 daily_pool_caps，但不写入单模型校准
    let prev_recent_len = tel.calib.recent_samples.get("ag_gem").map(|v| v.len()).unwrap_or(0);
    let prev_pro_samples = tel.calib.models.get("gemini-2.5-pro").map(|m| m.samples).unwrap_or(0);
    tel.events.push(TokenEvent {
        ts: now - 410.0,
        model: "gemini-2.5-pro".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 30_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-mix".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 405.0,
        model: "gemini-2.5-flash".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 30_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s-mix".to_string(),
        is_cache_drop: false,
    });
    assert!(tel.record_quota_observation(&data_dir, "ag_gem", 11.2, None, now - 400.0));
    assert_eq!(
        tel.calib.recent_samples["ag_gem"].len(),
        prev_recent_len + 1
    );
    assert_eq!(
        tel.calib.models.get("gemini-2.5-pro").map(|m| m.samples).unwrap_or(0),
        prev_pro_samples
    );
    assert!(!tel.calib.models.contains_key("gemini-2.5-flash"));

    // 2) recent_samples 未满 (samples >= 3 && sum_pct >= 2.0) 时回退沿用 weekly_models 多天基准
    let mut tel_cap = LocalTelemetry::with_brain_dir(&data_dir, None);
    tel_cap.calib.weekly_models.insert(
        "claude-sonnet-4-6".to_string(),
        ModelCalibEntry {
            sum_weighted: 500_000.0,
            sum_usd: 1.5,
            sum_pct: 5.0,
            sum_pct_usd: 5.0,
            samples: 5,
            raw_obs: Vec::new(),
        },
    );
    // 只有 1 条 recent_samples（估算成 $500）不应覆盖老的 $30 基准
    tel_cap.calib.recent_samples.insert(
        "ag_cg_wk".to_string(),
        vec![PoolCapSample {
            ts: now - 60.0,
            date_ymd: unix_secs_to_ymd(now),
            delta_pct: 0.5,
            delta_usd: 2.5,
            delta_weighted: 800_000.0,
            plan: String::new(),
        }],
    );
    let fallback_cap = &tel_cap.build_pool_caps_map(true)["ag_cg"];
    assert!((fallback_cap.est_capacity_usd.unwrap() - 30.0).abs() < 1e-6);

    // 3) 截尾加权抗离群：5 条正常 ($20) + 1 条极端偏低 ($4) + 1 条极端偏高 ($90) -> 剔除高低各 1 条后精确落在 $20
    let today = unix_secs_to_ymd(now);
    let d1 = unix_secs_to_ymd(now - 2.0 * 86_400.0);
    let d2 = unix_secs_to_ymd(now - 1.0 * 86_400.0);
    tel_cap.calib.recent_samples.insert(
        "ag_cg_wk".to_string(),
        vec![
            PoolCapSample { ts: now - 700.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.04, delta_weighted: 13_333.0, plan: String::new() },
            PoolCapSample { ts: now - 600.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
            PoolCapSample { ts: now - 500.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
            PoolCapSample { ts: now - 400.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
            PoolCapSample { ts: now - 300.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
            PoolCapSample { ts: now - 200.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.20, delta_weighted: 66_667.0, plan: String::new() },
            PoolCapSample { ts: now - 100.0, date_ymd: today.clone(), delta_pct: 1.0, delta_usd: 0.90, delta_weighted: 300_000.0, plan: String::new() },
        ],
    );
    // 历史有效天保留：2 天历史 + 今天 1 条稀疏 (samples=1, sum_pct=0.2 < 0.3) -> 历史 2 天必须完整保留
    tel_cap.history.daily_pool_caps = vec![
        DailyPoolCap { date_ymd: d1.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 20_000.0, sum_usd: 0.06, sum_pct: 0.3, samples: 1, plan: String::new() },
        DailyPoolCap { date_ymd: d2.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 40_000.0, sum_usd: 0.12, sum_pct: 0.6, samples: 2, plan: String::new() },
        DailyPoolCap { date_ymd: today.clone(), pool: "ag_cg_wk".to_string(), sum_weighted: 15_000.0, sum_usd: 0.05, sum_pct: 0.2, samples: 1, plan: String::new() },
    ];
    let trimmed_cap = &tel_cap.build_pool_caps_map(true)["ag_cg"];
    assert!((trimmed_cap.est_capacity_usd.unwrap() - 20.0).abs() < 1e-6);
    assert!(trimmed_cap.daily_series.iter().any(|p| p.date_ymd == d1));
    assert!(trimmed_cap.daily_series.iter().any(|p| p.date_ymd == d2));

    // 4) Huber IRLS 对极端异常 raw_obs 的鲁棒性：真实权重 (in=1.0, cr=0.1, out=4.0)
    let mut obs = Vec::new();
    for i in 0..16 {
        let d_in = (100_000 + (i % 4) * 50_000) as f64;
        let d_cr = (500_000 + ((i * 3) % 5) * 200_000) as f64;
        let d_out = (20_000 + ((i * 2) % 3) * 15_000) as f64;
        let d_pct = (d_in * 1.0 + d_cr * 0.1 + d_out * 4.0) / 100_000.0;
        obs.push(RawCalibObs { d_in, d_cr, d_out, d_pct, ts: 0.0 });
    }
    // 注入 2 条异常污染观测（普通 OLS 会被拉偏，Huber IRLS 应自动降权保持贴近 0.1 / 4.0）
    obs.push(RawCalibObs { d_in: 50_000.0, d_cr: 100_000.0, d_out: 30_000.0, d_pct: 6.5, ts: 0.0 });
    obs.push(RawCalibObs { d_in: 80_000.0, d_cr: 1_200_000.0, d_out: 10_000.0, d_pct: 5.5, ts: 0.0 });
    let (_, cr_w, out_w) = solve_three_weights(&obs).expect("Huber IRLS should solve");
    assert!((cr_w - 0.1).abs() < 0.05, "cr_w={}", cr_w);
    assert!((out_w - 4.0).abs() < 0.25, "out_w={}", out_w);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_weekly_usd_dilution_guard() {
    let tmp_root = std::env::temp_dir()
        .join(format!("gem_quota_usd_dilution_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    // 老样本含大量 sum_pct=10.0 但 sum_usd=0.0，新样本仅 1.0% 带 sum_usd=0.125 (<2.0%)
    let mut tel_dil = LocalTelemetry::with_brain_dir(&data_dir, None);
    tel_dil.calib.weekly_models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 1_100_000.0,
            sum_usd: 0.125,
            sum_pct: 11.0,
            sum_pct_usd: 1.0,
            samples: 11,
            raw_obs: Vec::new(),
        },
    );
    let dil_cap = &tel_dil.build_pool_caps_map(true)["ag_gem"];
    // sum_pct_usd=1.0 < 2.0，回退用 cap_tok (10M) * $1.25/M = $12.50，绝不被稀释成 0.125/11*100=$1.14
    assert!((dil_cap.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);
    assert!((dil_cap.est_capacity_usd.unwrap() - 12.5).abs() < 1e-6);

    // 当 sum_pct_usd >= 2.0 时按 total_sum_usd / total_sum_pct_usd 直推（不被老 10% 稀释）
    let mut tel_usd_ready = LocalTelemetry::with_brain_dir(&data_dir, None);
    tel_usd_ready.calib.weekly_models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 1_200_000.0,
            sum_usd: 0.30,
            sum_pct: 12.0,
            sum_pct_usd: 2.0,
            samples: 12,
            raw_obs: Vec::new(),
        },
    );
    let usd_ready_cap = &tel_usd_ready.build_pool_caps_map(true)["ag_gem"];
    assert!((usd_ready_cap.est_capacity_usd.unwrap() - 15.0).abs() < 1e-6);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_plan_epoch_change_resets_calibration_and_tags_series() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_plan_epoch_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let reset = now + 10_000.0;

    let push_pro_ev = |tel: &mut LocalTelemetry, ts: f64| {
        tel.events.push(TokenEvent {
            ts,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 50_000,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-plan".to_string(),
            is_cache_drop: false,
        });
    };
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 10.0, Some(reset), now - 500.0, "Pro"
    ));
    push_pro_ev(&mut tel, now - 495.0);
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 11.0, Some(reset), now - 490.0, "PRO"
    ));
    push_pro_ev(&mut tel, now - 450.0);
    assert!(tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 12.0, Some(reset), now - 400.0, "Pro"
    ));
    let pro_epoch = tel.calib.pool_plans.get("ag_gem").cloned().unwrap();
    assert_eq!(pro_epoch.plan, "PRO");
    assert_eq!(pro_epoch.epoch, 1);
    assert!(!tel.calib.recent_samples.get("ag_gem").unwrap().is_empty());
    assert!(tel.calib.pool_anchors.contains_key("ag_gem"));
    // 预置一份模型倍率校准，验证套餐切换后历史倍率仍保留展示
    tel.calib.models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 100_000.0,
            sum_usd: 0.125,
            sum_pct: 1.0,
            sum_pct_usd: 1.0,
            samples: 3,
            raw_obs: Vec::new(),
        },
    );

    // 切到 Ultra：开启新纪元，清空额度锚点与容量样本；模型倍率校准保留
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 5.0, Some(reset), now - 300.0, "Ultra"
    ));
    let ultra_epoch = tel.calib.pool_plans.get("ag_gem").cloned().unwrap();
    assert_eq!(ultra_epoch.plan, "ULTRA");
    assert_eq!(ultra_epoch.epoch, 2);
    assert!(ultra_epoch.history.len() == 1);
    assert!(tel.calib.recent_samples.get("ag_gem").is_none());
    assert!(tel.calib.models.contains_key("gemini-2.5-pro"));
    assert_eq!(tel.calib.models["gemini-2.5-pro"].samples, 3);
    assert!(tel.calib.pool_anchors.get("ag_gem").unwrap().cold_anchor);
    // 新纪元尚未采够样本时：当前容量显示采集中，但旧套餐历史额度线必须仍然返回并可绘制
    let caps_mid = tel.build_pool_caps_map(false);
    let cap_mid = caps_mid.get("ag_gem").unwrap();
    assert!(cap_mid.est_capacity_tokens.is_none());
    assert_eq!(cap_mid.plan, "ULTRA");
    assert!(cap_mid.daily_series.iter().any(|p| p.plan == "PRO"));
    push_pro_ev(&mut tel, now - 250.0);
    // 新纪元首跳为整数跳变，按冷启动过滤仅推进锚点
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 6.0, Some(reset), now - 200.0, "Ultra"
    ));
    push_pro_ev(&mut tel, now - 150.0);
    assert!(tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 7.0, Some(reset), now - 100.0, "Ultra"
    ));
    push_pro_ev(&mut tel, now - 75.0);
    assert!(tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 9.0, Some(reset), now - 50.0, "Ultra"
    ));
    push_pro_ev(&mut tel, now - 30.0);
    assert!(tel.record_quota_observation_with_plan(
        &data_dir, "ag_gem", 11.0, Some(reset), now - 10.0, "Ultra"
    ));

    let caps = tel.build_pool_caps_map(false);
    let cap = caps.get("ag_gem").unwrap();
    assert_eq!(cap.plan, "ULTRA");
    assert_eq!(cap.plan_epoch, 2);
    assert_eq!(cap.plan_history.len(), 1);
    let last = cap.daily_series.last().unwrap();
    assert_eq!(last.plan, "ULTRA");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_startup_backfills_empty_plan_records_to_disk() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_startup_backfill_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let now = now_unix_secs();
    let d1 = unix_secs_to_ymd(now - 2.0 * 86_400.0);

    let mut calib = TelemetryCalib::default();
    calib.pool_plans.insert(
        "ag_gem".to_string(),
        PoolPlanEpoch {
            plan: "PRO".to_string(),
            epoch: 1,
            since_ts: now - 10_000.0,
            history: Vec::new(),
        },
    );
    calib.recent_samples.insert(
        "ag_gem".to_string(),
        vec![PoolCapSample {
            ts: now - 500.0,
            date_ymd: d1.clone(),
            delta_pct: 1.0,
            delta_usd: 0.1,
            delta_weighted: 100_000.0,
            plan: String::new(),
        }],
    );
    calib.recent_samples.insert(
        "ag_gem_wk".to_string(),
        vec![PoolCapSample {
            ts: now - 500.0,
            date_ymd: d1.clone(),
            delta_pct: 0.5,
            delta_usd: 0.1,
            delta_weighted: 100_000.0,
            plan: " ".to_string(),
        }],
    );
    calib.recent_samples.insert(
        "ag_cg".to_string(),
        vec![PoolCapSample {
            ts: now - 500.0,
            date_ymd: d1.clone(),
            delta_pct: 1.0,
            delta_usd: 0.1,
            delta_weighted: 100_000.0,
            plan: String::new(),
        }],
    );
    atomic_write_json(&data_dir.join("telemetry_calib.json"), &calib).unwrap();

    let history = TelemetryHistory {
        daily_pool_caps: vec![
            DailyPoolCap {
                date_ymd: d1.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 100_000.0,
                sum_usd: 0.1,
                sum_pct: 1.0,
                samples: 1,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d1.clone(),
                pool: "ag_gem_wk".to_string(),
                sum_weighted: 100_000.0,
                sum_usd: 0.1,
                sum_pct: 0.5,
                samples: 1,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d1.clone(),
                pool: "ag_cg".to_string(),
                sum_weighted: 50_000.0,
                sum_usd: 0.15,
                sum_pct: 1.0,
                samples: 1,
                plan: String::new(),
            },
        ],
        ..Default::default()
    };
    atomic_write_json(&data_dir.join("telemetry_history.json"), &history).unwrap();

    // 启动加载即自清洗并落盘
    let mut tel = LocalTelemetry::new(&data_dir);
    assert_eq!(tel.calib.recent_samples["ag_gem"][0].plan, "PRO");
    assert_eq!(tel.calib.recent_samples["ag_gem_wk"][0].plan, "PRO");
    assert_eq!(tel.calib.recent_samples["ag_cg"][0].plan, "");
    assert_eq!(tel.history.daily_pool_caps[0].plan, "PRO");
    assert_eq!(tel.history.daily_pool_caps[1].plan, "PRO");
    assert_eq!(tel.history.daily_pool_caps[2].plan, "");

    let disk_calib = load_calib(&data_dir);
    let disk_hist = load_history(&data_dir);
    assert_eq!(disk_calib.recent_samples["ag_gem"][0].plan, "PRO");
    assert_eq!(disk_calib.recent_samples["ag_gem_wk"][0].plan, "PRO");
    assert_eq!(disk_hist.daily_pool_caps[0].plan, "PRO");
    assert_eq!(disk_hist.daily_pool_caps[1].plan, "PRO");
    assert_eq!(disk_hist.daily_pool_caps[2].plan, "");

    // 即使 ag_cg 首次观测在冷锚点提前返回，也必须把档案与历史空 plan 回填落盘
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir,
        "ag_cg",
        10.0,
        None,
        now - 10.0,
        "Pro"
    ));
    let disk_calib2 = load_calib(&data_dir);
    let disk_hist2 = load_history(&data_dir);
    assert_eq!(disk_calib2.pool_plans["ag_cg"].plan, "PRO");
    assert_eq!(disk_calib2.pool_plans["ag_cg"].epoch, 1);
    assert_eq!(disk_calib2.recent_samples["ag_cg"][0].plan, "PRO");
    assert_eq!(disk_hist2.daily_pool_caps[2].plan, "PRO");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_backfill_merges_same_day_empty_and_pro_caps_without_loss() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_merge_backfill_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let now = now_unix_secs();
    let d_same = unix_secs_to_ymd(now - 86_400.0);
    let d_old = unix_secs_to_ymd(now - 2.0 * 86_400.0);

    let history = TelemetryHistory {
        daily_pool_caps: vec![
            DailyPoolCap {
                date_ymd: d_old.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 80_000.0,
                sum_usd: 0.10,
                sum_pct: 1.0,
                samples: 1,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d_same.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 100_000.0,
                sum_usd: 0.12,
                sum_pct: 1.0,
                samples: 2,
                plan: String::new(),
            },
            DailyPoolCap {
                date_ymd: d_same.clone(),
                pool: "ag_gem".to_string(),
                sum_weighted: 200_000.0,
                sum_usd: 0.24,
                sum_pct: 2.0,
                samples: 3,
                plan: "PRO".to_string(),
            },
        ],
        ..Default::default()
    };
    atomic_write_json(&data_dir.join("telemetry_history.json"), &history).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    // 先建立冷锚点再紧接着以 dt < 5s 触发提前返回，仍应触发同日合并与落盘
    assert!(!tel.record_quota_observation_with_plan(
        &data_dir,
        "ag_gem",
        10.0,
        None,
        now - 10.0,
        "PRO"
    ));
    let disk_hist = load_history(&data_dir);
    let same_day_caps: Vec<&DailyPoolCap> = disk_hist
        .daily_pool_caps
        .iter()
        .filter(|c| c.pool == "ag_gem" && c.date_ymd == d_same)
        .collect();
    assert_eq!(same_day_caps.len(), 1);
    assert_eq!(same_day_caps[0].plan, "PRO");
    assert_eq!(same_day_caps[0].samples, 5);
    assert!((same_day_caps[0].sum_weighted - 300_000.0).abs() < 1e-6);
    assert!((same_day_caps[0].sum_usd - 0.36).abs() < 1e-6);
    assert!((same_day_caps[0].sum_pct - 3.0).abs() < 1e-6);

    let caps = tel.build_pool_caps_map(false);
    let pt_same = caps["ag_gem"]
        .daily_series
        .iter()
        .find(|p| p.date_ymd == d_same)
        .unwrap();
    assert_eq!(pt_same.plan, "PRO");
    assert_eq!(pt_same.samples, 5);
    // 7 天滚动窗口内聚合 d_old (80k/1%) 与 d_same (300k/3%) => 380k/4% * 100 = 9_500_000.0，samples 仍为当日合并样本数 5
    assert!((pt_same.est_capacity_tokens.unwrap() - 9_500_000.0).abs() < 1e-6);
    assert!((pt_same.est_capacity_usd.unwrap() - 11.5).abs() < 1e-6);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_epoch2_ultra_never_absorbs_legacy_empty_plan_samples_or_days() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_epoch2_guard_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let now = now_unix_secs();
    let d_legacy = unix_secs_to_ymd(now - 3.0 * 86_400.0);
    let d_pro = unix_secs_to_ymd(now - 2.0 * 86_400.0);

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    tel.calib.pool_plans.insert(
        "ag_gem".to_string(),
        PoolPlanEpoch {
            plan: "ULTRA".to_string(),
            epoch: 2,
            since_ts: now - 500.0,
            history: vec![PlanChangePoint {
                ts: now - 500.0,
                plan: "ULTRA".to_string(),
            }],
        },
    );
    // 故意注入残余空 plan 样本（甚至时间戳在 since_ts 之后）与 2 条 ULTRA 样本（不足 3 条）
    tel.calib.recent_samples.insert(
        "ag_gem".to_string(),
        vec![
            PoolCapSample {
                ts: now - 300.0,
                date_ymd: d_legacy.clone(),
                delta_pct: 2.0,
                delta_usd: 0.2,
                delta_weighted: 200_000.0,
                plan: String::new(),
            },
            PoolCapSample {
                ts: now - 200.0,
                date_ymd: unix_secs_to_ymd(now),
                delta_pct: 1.0,
                delta_usd: 0.5,
                delta_weighted: 500_000.0,
                plan: "ULTRA".to_string(),
            },
            PoolCapSample {
                ts: now - 100.0,
                date_ymd: unix_secs_to_ymd(now),
                delta_pct: 1.0,
                delta_usd: 0.5,
                delta_weighted: 500_000.0,
                plan: "ULTRA".to_string(),
            },
        ],
    );
    // 历史日点中意外残留的空 plan 与旧 PRO 记录（且 d_legacy 有两条同日空 plan 应累加）
    tel.history.daily_pool_caps = vec![
        DailyPoolCap {
            date_ymd: d_legacy.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 100_000.0,
            sum_usd: 0.1,
            sum_pct: 1.0,
            samples: 1,
            plan: String::new(),
        },
        DailyPoolCap {
            date_ymd: d_legacy.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 200_000.0,
            sum_usd: 0.2,
            sum_pct: 2.0,
            samples: 2,
            plan: String::new(),
        },
        DailyPoolCap {
            date_ymd: d_pro.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 150_000.0,
            sum_usd: 0.15,
            sum_pct: 1.5,
            samples: 2,
            plan: "PRO".to_string(),
        },
    ];

    // epoch >= 2 时 backfill_empty_plan_for_pool 绝不把空 plan 改成 ULTRA
    assert!(!tel.backfill_empty_plan_for_pool(&data_dir, "ag_gem", "ULTRA"));
    assert_eq!(tel.calib.recent_samples["ag_gem"][0].plan, "");

    let caps = tel.build_pool_caps_map(false);
    let cap = &caps["ag_gem"];
    // 空 plan 样本被排除，仅 2 条 ULTRA 样本 -> 采集中（None），绝不混入空 plan 凑满 3 条
    assert_eq!(cap.total_samples, 2);
    assert!(cap.est_capacity_tokens.is_none());

    // 历史日点中的空 plan 归为 "历史" 且同日累加，绝不归入 "ULTRA"
    assert!(cap.daily_series.iter().all(|p| p.plan != "ULTRA"));
    let legacy_pt = cap
        .daily_series
        .iter()
        .find(|p| p.date_ymd == d_legacy)
        .unwrap();
    assert_eq!(legacy_pt.plan, "历史");
    assert_eq!(legacy_pt.samples, 3);
    assert!((legacy_pt.est_capacity_tokens.unwrap() - 10_000_000.0).abs() < 1e-6);

    let pro_pt = cap
        .daily_series
        .iter()
        .find(|p| p.date_ymd == d_pro)
        .unwrap();
    assert_eq!(pro_pt.plan, "PRO");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_5h_7d_ratio_fusion_and_model_three_rate_fit() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_5h7d_fusion_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let reset_5h = now + 10_000.0;
    let reset_7d = now + 500_000.0;

    // 5h 与 7d 初始锚点 + 越过冷启整点跳变（0.0 -> 1.0）清除 cold_anchor
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_5h), now - 5_200.0, "PRO"));
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 1.0, Some(reset_5h), now - 5_000.0, "PRO"));
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 0.0, Some(reset_7d), now - 5_000.0, "PRO"));

    // 注入 6 条带线性可解关系的事件并同步推进 5h 与 7d (d5 / d7 = 10.0) => K = 10.0
    let mut p5 = 1.0_f64;
    let mut p7 = 0.0_f64;
    for i in 0..6 {
        let t0 = now - 4_500.0 + (i as f64) * 600.0;
        let in_tok = 40_000 + (i % 3) * 20_000;
        let cr_tok = 200_000 + ((i * 2) % 4) * 100_000;
        let out_tok = 5_000 + (i % 2) * 5_000;
        tel.events.push(TokenEvent {
            ts: t0 + 10.0,
            model: "gemini-4-neon".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: in_tok,
            cache_read_tokens: cr_tok,
            output_tokens: out_tok,
            session_id: "s-fit".to_string(),
            is_cache_drop: false,
        });
        let d5 = (in_tok as f64 * 40.0 + cr_tok as f64 * 4.0 + out_tok as f64 * 200.0)
            / 1_000_000.0;
        p5 += d5;
        p7 += d5 / 10.0;
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", p5, Some(reset_5h), t0 + 100.0, "PRO"));
        assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", p7, Some(reset_7d), t0 + 100.0, "PRO"));
    }

    let caps_wk = tel.build_pool_caps_map(true);
    let gem_wk = &caps_wk["ag_gem"];
    assert!(gem_wk.ratio_5h_7d_k.is_some());
    assert!((gem_wk.ratio_5h_7d_k.unwrap() - 10.0).abs() < 0.2, "k={:?}", gem_wk.ratio_5h_7d_k);
    assert!(gem_wk.est_capacity_tokens.is_some());

    let ins = tel.build_insights("ag_gem", "5h", "auto");
    let row = ins.models.iter().find(|m| m.model_id == "gemini-4-neon").unwrap();
    assert_eq!(row.fit_mode, "three_rate");
    assert!(row.in_per_m.is_some());
    assert!(row.cache_per_m.is_some());
    assert!(row.out_per_m.is_some());
    assert!(row.composite_per_m.is_some());
    assert!(row.r_squared.is_some());
    assert_eq!(row.fit_samples, 6);
    let expected_cap_5h_tok = (100.0 / row.composite_per_m.unwrap()) * 1_000_000.0;
    assert!(
        (row.cap_5h_tokens.unwrap() - expected_cap_5h_tok).abs() < 1.0,
        "cap_5h_tokens={:?} expected={expected_cap_5h_tok}",
        row.cap_5h_tokens
    );
    let calib_5h = tel
        .get_model_calib("ag_gem", "gemini-4-neon", false)
        .expect("PRO plan 5h model calib should exist");
    assert!(tel.calib.plan_models["PRO"].contains_key("gemini-4-neon"));
    assert!(tel.calib.plan_weekly_models["PRO"].contains_key("gemini-4-neon"));
    let expected_cap_5h_usd = (calib_5h.sum_usd / calib_5h.sum_pct_usd) * 100.0;
    assert!(
        (row.cap_5h_usd.unwrap() - expected_cap_5h_usd).abs() < 1e-4,
        "cap_5h_usd={:?} expected={expected_cap_5h_usd}",
        row.cap_5h_usd
    );
    assert!(row.cap_7d_tokens.unwrap() > row.cap_5h_tokens.unwrap() * 5.0);
    assert!(row.cap_7d_usd.unwrap() > row.cap_5h_usd.unwrap() * 5.0);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_rolling_7d_pool_cap_and_daily_series_sync() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_rolling_7d_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let today = unix_secs_to_ymd(now);
    let d_ago_2 = unix_secs_to_ymd(now - 2.0 * 86_400.0);
    let d_ago_9 = unix_secs_to_ymd(now - 9.0 * 86_400.0);

    let mut samples = Vec::new();
    // 9 天前的老样本（估值 $100），不应进入近 7 天窗口
    for i in 0..4 {
        samples.push(PoolCapSample {
            ts: now - 9.0 * 86_400.0 + (i as f64) * 60.0,
            date_ymd: d_ago_9.clone(),
            delta_pct: 1.0,
            delta_usd: 1.0,
            delta_weighted: 100_000.0,
            plan: "PRO".to_string(),
        });
    }
    // 近 2 天前共 25 条样本（超过原 20 条上限，全部保留，每条估值 $20 -> 500k tok）
    for i in 0..25 {
        samples.push(PoolCapSample {
            ts: now - 2.0 * 86_400.0 + (i as f64) * 60.0,
            date_ymd: d_ago_2.clone(),
            delta_pct: 1.0,
            delta_usd: 0.20,
            delta_weighted: 50_000.0,
            plan: "PRO".to_string(),
        });
    }
    // 今天 2 条样本：1 条正常 ($20)，1 条极端离群 ($90 -> 被 15% 修剪剔除)
    samples.push(PoolCapSample {
        ts: now - 120.0,
        date_ymd: today.clone(),
        delta_pct: 1.0,
        delta_usd: 0.20,
        delta_weighted: 50_000.0,
        plan: "PRO".to_string(),
    });
    samples.push(PoolCapSample {
        ts: now - 60.0,
        date_ymd: today.clone(),
        delta_pct: 1.0,
        delta_usd: 0.90,
        delta_weighted: 300_000.0,
        plan: "PRO".to_string(),
    });
    tel.calib.recent_samples.insert("ag_gem".to_string(), samples);
    tel.calib.pool_plans.insert(
        "ag_gem".to_string(),
        PoolPlanEpoch {
            plan: "PRO".to_string(),
            epoch: 1,
            since_ts: now - 10.0 * 86_400.0,
            history: Vec::new(),
        },
    );
    tel.history.daily_pool_caps = vec![
        DailyPoolCap {
            date_ymd: d_ago_9.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 400_000.0,
            sum_usd: 4.0,
            sum_pct: 4.0,
            samples: 4,
            plan: "PRO".to_string(),
        },
        DailyPoolCap {
            date_ymd: d_ago_2.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 1_250_000.0,
            sum_usd: 5.0,
            sum_pct: 25.0,
            samples: 25,
            plan: "PRO".to_string(),
        },
        DailyPoolCap {
            date_ymd: today.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 350_000.0,
            sum_usd: 1.1,
            sum_pct: 2.0,
            samples: 2,
            plan: "PRO".to_string(),
        },
    ];

    let caps = tel.build_pool_caps_map(false);
    let cap = &caps["ag_gem"];
    // 取消 7 天硬截断后，9 天前的有效样本也纳入连续 tau=5d 衰减窗口，window_start_ymd 与 window_samples(31) 对齐
    assert_eq!(cap.window_start_ymd.as_deref(), Some(d_ago_9.as_str()));
    assert_eq!(cap.window_samples, 31);
    // 15% 截尾剔除 4 条 $100 旧样本，加 tau=5d 衰减使得估值向近期 $20 样本收敛（仅受 1 条未截掉的 $90 轻微上拉）
    let cap_usd = cap.est_capacity_usd.unwrap();
    let cap_tok = cap.est_capacity_tokens.unwrap();
    assert!(cap_usd > 20.0 && cap_usd < 26.0, "usd={:?}", cap_usd);
    assert!(cap_tok > 5_000_000.0 && cap_tok < 7_000_000.0, "tok={:?}", cap_tok);

    // 今天点与顶部估计 100% 一致，且 samples 仍记录当日新增样本数 2、window_samples 为全窗口有效样本数 31
    let pt_today = cap.daily_series.iter().find(|p| p.date_ymd == today).unwrap();
    assert_eq!(pt_today.samples, 2);
    assert_eq!(pt_today.window_samples, 31);
    let pt_d2 = cap.daily_series.iter().find(|p| p.date_ymd == d_ago_2).unwrap();
    assert_eq!(pt_d2.samples, 25);
    assert_eq!(pt_d2.window_samples, 29);
    let pt_d9 = cap.daily_series.iter().find(|p| p.date_ymd == d_ago_9).unwrap();
    assert_eq!(pt_d9.samples, 4);
    assert_eq!(pt_d9.window_samples, 4);
    assert!((pt_today.est_capacity_usd.unwrap() - cap.est_capacity_usd.unwrap()).abs() < 1e-6);
    assert!((pt_today.est_capacity_tokens.unwrap() - cap.est_capacity_tokens.unwrap()).abs() < 1e-6);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_pool_caps_pair_and_daily_window_samples_fallback() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_caps_pair_fallback_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let today = unix_secs_to_ymd(now);
    let d_ago_3 = unix_secs_to_ymd(now - 3.0 * 86_400.0);

    tel.calib.models.insert(
        "gemini-3-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 500_000.0,
            sum_usd: 2.0,
            sum_pct: 10.0,
            sum_pct_usd: 10.0,
            samples: 5,
            raw_obs: Vec::new(),
        },
    );
    tel.calib
        .ratio_5h_7d_samples
        .insert("ag_gem".to_string(), vec![(10.0, 1.0, now - 100.0), (20.0, 2.0, now - 50.0)]);
    tel.history.daily_pool_caps = vec![
        DailyPoolCap {
            date_ymd: d_ago_3.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 300_000.0,
            sum_usd: 1.2,
            sum_pct: 6.0,
            samples: 3,
            plan: String::new(),
        },
        DailyPoolCap {
            date_ymd: today.clone(),
            pool: "ag_gem".to_string(),
            sum_weighted: 200_000.0,
            sum_usd: 0.8,
            sum_pct: 4.0,
            samples: 2,
            plan: String::new(),
        },
    ];

    let (pair_5h, pair_wk) = tel.build_pool_caps_pair();
    let legacy_5h = tel.build_pool_caps_map(false);
    let legacy_wk = tel.build_pool_caps_map(true);

    assert_eq!(
        pair_5h["ag_gem"].est_capacity_tokens,
        legacy_5h["ag_gem"].est_capacity_tokens
    );
    assert_eq!(
        pair_wk["ag_gem"].est_capacity_tokens,
        legacy_wk["ag_gem"].est_capacity_tokens
    );
    let pt_d3 = pair_5h["ag_gem"]
        .daily_series
        .iter()
        .find(|p| p.date_ymd == d_ago_3)
        .unwrap();
    assert_eq!(pt_d3.samples, 3);
    assert_eq!(pt_d3.window_samples, 3);
    let pt_today = pair_5h["ag_gem"]
        .daily_series
        .iter()
        .find(|p| p.date_ymd == today)
        .unwrap();
    assert_eq!(pt_today.samples, 2);
    assert_eq!(pt_today.window_samples, 5);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_collinear_model_fit_degrades_honestly_without_fake_three_rates() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_collinear_honest_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    // 注入 1 条当前事件使模型进入主表
    tel.events.push(TokenEvent {
        ts: now - 60.0,
        model: "claude-opus-4-6-thinking".to_string(),
        pool: "ag_cg".to_string(),
        input_tokens: 50_000,
        cache_read_tokens: 200_000,
        output_tokens: 10_000,
        session_id: "sess-col".to_string(),
        is_cache_drop: false,
    });

    // 注入三元 R² < 0.50 的共线/固定步长观测 -> 方法 2 采用官方比例先验中心岭回归，产出 prior_ratio 正三项且拟合度不为 0
    let raw_obs: Vec<RawCalibObs> = (0..6)
        .map(|i| RawCalibObs {
            d_in: (40_000 + (i % 3) * 20_000) as f64,
            d_cr: (200_000 + ((i * 2) % 4) * 100_000) as f64,
            d_out: (5_000 + (i % 2) * 5_000) as f64,
            d_pct: 2.0,
            ts: 0.0,
        })
        .collect();
    tel.calib.models.insert(
        "claude-opus-4-6-thinking".to_string(),
        ModelCalibEntry {
            sum_weighted: 500_000.0,
            sum_usd: 1.5,
            sum_pct: 12.0,
            sum_pct_usd: 12.0,
            samples: 6,
            raw_obs,
        },
    );

    let ins = tel.build_insights("ag_cg", "5h", "auto");
    let row = ins
        .models
        .iter()
        .find(|m| m.model_id == "claude-opus-4-6-thinking")
        .unwrap();
    assert_eq!(row.fit_mode, "prior_ratio");
    assert!(row.in_per_m.unwrap_or(0.0) > 0.0);
    assert!(row.cache_per_m.unwrap_or(-1.0) >= 0.0);
    assert!(row.out_per_m.unwrap_or(0.0) > 0.0);
    assert!(row.display_r_squared.unwrap_or(0.0) > 0.5);
    assert!(row.composite_per_m.is_some());
    assert!(row.cap_5h_tokens.is_some());
    assert!(row.cap_5h_usd.is_some());

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_turns_db_backfill_and_turn_details_no_missing_or_truncation() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_turns_db_backfill_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    let brain_dir = tmp_root.join("brain");
    fs::create_dir_all(&data_dir).unwrap();

    let sess_id = "sess-backfill-1234";
    let log_dir = brain_dir
        .join(sess_id)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&log_dir).unwrap();
    let now = now_unix_secs();

    // 写入 650 轮历史记录（包含 20 天前的历史轮次，验证既不被 600 截断也不受 14 天 events 裁剪影响）
    let mut transcript = String::new();
    for i in 0..650_u64 {
        let ts = if i < 14 {
            now - 20.0 * 86_400.0 + (i as f64) * 10.0
        } else {
            now - 3600.0 + (i as f64) * 2.0
        };
        let model = if i < 14 {
            "gemini-3-pro"
        } else {
            "gemini-4-neon"
        };
        let line = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "model": model,
            "input_tokens": 100 + i,
            "cache_read_tokens": 500,
            "output_tokens": 20,
            "created_at": ts,
        });
        transcript.push_str(&line.to_string());
        transcript.push('\n');
    }
    fs::write(log_dir.join("transcript.jsonl"), transcript).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir.clone()));
    tel.scan_incremental();
    // 再次扫描幂等，不产生重复行
    tel.scan_incremental();

    let db_all = turn_log::query_unified_turns(&data_dir, None, Some("ag_gem"));
    assert_eq!(db_all.len(), 650);

    // 即使内存 events 清空，all 窗口下 turn_details 依然完整返回全部 650 轮（含 20 天前那 14 轮）
    tel.events.clear();
    let ins_all = tel.build_insights("ag_gem", "all", "auto");
    assert_eq!(ins_all.turn_details.len(), 650);
    let old_model_turns = ins_all
        .turn_details
        .iter()
        .filter(|t| t.model_id == "gemini-3-pro")
        .count();
    assert_eq!(old_model_turns, 14);
    assert!(ins_all
        .turn_details
        .iter()
        .all(|t| t.session_short == "#sess"));

    // 如果有仅存在于内存 events 的新轮次，也会兜底合并且去重
    tel.events.push(TokenEvent {
        ts: now - 10.0,
        model: "gemini-4-neon".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 999,
        cache_read_tokens: 1000,
        output_tokens: 50,
        session_id: sess_id.to_string(),
        is_cache_drop: false,
    });
    let ins_5h = tel.build_insights("ag_gem", "5h", "auto");
    assert!(ins_5h.turn_details.iter().any(|t| t.input_tokens == 999));

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_window_ratio_samples_and_antidistortion_safeguards() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_window_ratio_safeguard_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();
    let reset_w1 = now - 20_000.0;
    let reset_w2 = now + 10_000.0;
    let reset_7d = now + 500_000.0;

    let push_ev = |tel: &mut LocalTelemetry, ts: f64, in_tok: u64| {
        tel.events.push(TokenEvent {
            ts,
            model: "gemini-4-neon".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: in_tok,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-win".to_string(),
            is_cache_drop: false,
        });
    };

    // 注入一条早期的失真小步长样本（k = 30x），验证窗口样本达 2 条后优先使用窗口样本而非它
    tel.calib
        .ratio_5h_7d_samples
        .entry("ag_gem".to_string())
        .or_default()
        .push((30.0, 1.0, now - 40_000.0));

    // 窗口 1（5h = 0 -> 11.2 -> 16.0 -> 24.0，7d = 0 -> 1.12 -> 1.6 -> 2.4，真实倍率 K = 10）
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_w1), now - 35_000.0, "PRO"));
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 0.0, Some(reset_7d), now - 35_000.0, "PRO"));
    push_ev(&mut tel, now - 34_500.0, 100_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 11.2, Some(reset_w1), now - 34_000.0, "PRO"));
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.12, Some(reset_7d), now - 34_000.0, "PRO"));
    assert!(tel.calib.ratio_window_samples.get("ag_gem").map_or(0, |v| v.len()) == 0);

    // 同一 5h 窗口内两次跨过 15% 门槛，应持续刷新最后一条记录而非重复追加
    push_ev(&mut tel, now - 33_500.0, 100_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 16.0, Some(reset_w1), now - 33_000.0, "PRO"));
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.6, Some(reset_7d), now - 33_000.0, "PRO"));
    assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 1);

    push_ev(&mut tel, now - 32_500.0, 100_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 24.0, Some(reset_w1), now - 32_000.0, "PRO"));
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 2.4, Some(reset_7d), now - 32_000.0, "PRO"));
    assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 1);
    assert!((tel.calib.ratio_window_samples["ag_gem"][0].0 - 24.0).abs() < 1e-6);

    // 轻微短暂回弹（24.0 -> 22.5 <= 2.0，reset_ts 未变）保持单调最大包络，不重置锚点
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 22.5, Some(reset_w1), now - 31_000.0, "PRO"));
    assert!((tel.calib.pool_anchors["ag_gem"].pct - 24.0).abs() < 1e-6);
    assert!(!tel.calib.pool_anchors["ag_gem"].cold_anchor);

    // 仅有 1 条窗口样本时，回退使用小步长样本（此时受失真小步长样本影响）
    let caps_1 = tel.build_pool_caps_map(true);
    assert!(caps_1["ag_gem"].ratio_5h_7d_k.is_some());

    // 窗口 2（reset_ts 切换为 reset_w2，5h = 0 -> 20.2，7d = 2.4 -> 4.42，真实倍率 K = 10）
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(reset_w2), now - 5_000.0, "PRO"));
    push_ev(&mut tel, now - 4_500.0, 200_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 20.2, Some(reset_w2), now - 4_000.0, "PRO"));
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 4.42, Some(reset_7d), now - 4_000.0, "PRO"));
    assert_eq!(tel.calib.ratio_window_samples["ag_gem"].len(), 2);

    // >= 2 条窗口样本时，优先使用高精度窗口样本，精准收敛到 K = 10.0
    let caps_2 = tel.build_pool_caps_map(true);
    let k2 = caps_2["ag_gem"].ratio_5h_7d_k.unwrap();
    assert!((k2 - 10.0).abs() < 0.1, "expected k≈10.0, got {k2}");

    // 额度耗尽 >= 99.9%：更新锚点后停止该周期后续样本累计
    let samples_before_exh = tel.calib.recent_samples["ag_gem"].len();
    push_ev(&mut tel, now - 3_500.0, 5_000_000);
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 100.0, Some(reset_w2), now - 3_000.0, "PRO"));
    assert!((tel.calib.pool_anchors["ag_gem"].pct - 100.0).abs() < 1e-6);
    assert!(!tel.calib.pool_anchors["ag_gem"].cold_anchor);
    assert_eq!(tel.calib.recent_samples["ag_gem"].len(), samples_before_exh);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_model_7d_direct_priority_and_pool_ratio_fallback() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_model_7d_direct_vs_pool_ratio_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    // 注入两个 ag_gem 模型近期事件，使其出现在 build_insights("ag_gem", "5h", "auto").models 中
    for (mid, ts_off) in [("gemini-4-neon", -600.0), ("gemini-3-pro", -300.0)] {
        tel.events.push(TokenEvent {
            ts: now + ts_off,
            model: mid.to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 100_000,
            cache_read_tokens: 200_000,
            output_tokens: 5_000,
            session_id: "s-7d-prio".to_string(),
            is_cache_drop: false,
        });
    }

    // 5h 模型实测校准（均具备 sum_usd > 0 && sum_pct_usd >= 2.0）
    tel.calib.models.insert(
        "gemini-4-neon".to_string(),
        ModelCalibEntry {
            sum_weighted: 500_000.0, // 5h = 10M tok
            sum_usd: 1.0,            // 5h = $20.00
            sum_pct: 5.0,
            sum_pct_usd: 5.0,
            samples: 5,
            raw_obs: vec![],
        },
    );
    tel.calib.models.insert(
        "gemini-3-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 250_000.0, // 5h = 5M tok
            sum_usd: 0.75,           // 5h = $15.00
            sum_pct: 5.0,
            sum_pct_usd: 5.0,
            samples: 5,
            raw_obs: vec![],
        },
    );

    // 仅 gemini-4-neon 有足够 7d 实测直推数据（7d = 60M tok, $90.00）
    tel.calib.weekly_models.insert(
        "gemini-4-neon".to_string(),
        ModelCalibEntry {
            sum_weighted: 3_000_000.0,
            sum_usd: 4.5,
            sum_pct: 5.0,
            sum_pct_usd: 5.0,
            samples: 4,
            raw_obs: vec![],
        },
    );

    // 池级 5h / 7d 独立样本：pool_5h_usd = $20, pool_7d_usd = $100 => pool_7d / pool_5h = 5.0
    // ag_gem_wk 提供 15 条样本（达到 >=15 自洽门槛，不触发 <15 融合），同时注入脱节的同步掉电 K = 12.0，验证不会被 K 抢占或误乘
    let today = unix_secs_to_ymd(now);
    for i in 0..4 {
        tel.calib
            .recent_samples
            .entry("ag_gem".to_string())
            .or_default()
            .push(PoolCapSample {
                ts: now - 1_000.0 + i as f64 * 10.0,
                date_ymd: today.clone(),
                delta_weighted: 200_000.0,
                delta_usd: 0.4, // 0.4 / 2.0 * 100 = $20
                delta_pct: 2.0,
                plan: "PRO".to_string(),
            });
    }
    for i in 0..15 {
        tel.calib
            .recent_samples
            .entry("ag_gem_wk".to_string())
            .or_default()
            .push(PoolCapSample {
                ts: now - 1_000.0 + i as f64 * 10.0,
                date_ymd: today.clone(),
                delta_weighted: 1_000_000.0,
                delta_usd: 2.0, // 2.0 / 2.0 * 100 = $100
                delta_pct: 2.0,
                plan: "PRO".to_string(),
            });
    }
    tel.calib
        .ratio_5h_7d_samples
        .entry("ag_gem".to_string())
        .or_default()
        .push((24.0, 2.0, now - 500.0));

    let ins = tel.build_insights("ag_gem", "5h", "auto");
    let neon = ins
        .models
        .iter()
        .find(|m| m.model_id == "gemini-4-neon")
        .unwrap();
    assert_eq!(neon.cap_7d_source.as_deref(), Some("direct"));
    assert_eq!(neon.cap_7d_samples, 4);
    let direct_neon_tok7 = 60_000_000.0 / STANDARD_WEIGHTED_PER_REAL;
    let prior_neon_tok7 = neon.cap_5h_tokens.unwrap() * 5.0;
    let expected_neon_tok7 = (4.0 * direct_neon_tok7 + 8.0 * prior_neon_tok7) / 12.0;
    assert!(
        (neon.cap_7d_tokens.unwrap() - expected_neon_tok7).abs() < 1e-2,
        "tok7={:?} expected={expected_neon_tok7}",
        neon.cap_7d_tokens
    );
    let prior_neon_usd7 = neon.cap_5h_usd.unwrap() * 5.0;
    let expected_neon_usd7 = (4.0 * 90.0 + 8.0 * prior_neon_usd7) / 12.0;
    assert!(
        (neon.cap_7d_usd.unwrap() - expected_neon_usd7).abs() < 1e-4,
        "usd7={:?} expected={expected_neon_usd7}",
        neon.cap_7d_usd
    );

    let pro = ins
        .models
        .iter()
        .find(|m| m.model_id == "gemini-3-pro")
        .unwrap();
    assert_eq!(pro.cap_7d_source.as_deref(), Some("pool_ratio"));
    assert_eq!(pro.cap_7d_samples, 0);
    // 兜底优先乘 pool_7d_usd / pool_5h_usd = 100 / 20 = 5.0（而非脱节的 K = 12.0）
    assert!((pro.cap_5h_usd.unwrap() - 15.0).abs() < 1e-4);
    assert!((pro.cap_7d_usd.unwrap() - 75.0).abs() < 1e-4);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_plan_isolated_model_calib_and_backfill_migration() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_plan_model_isolation_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    // 1) 预置旧版无套餐遗留校准（含 ag_gem 与 ag_cg），验证首次识别 PRO 时仅迁移 ag_gem 到 plan_models["PRO"]
    tel.calib.models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 100_000.0,
            sum_usd: 0.25,
            sum_pct: 2.0,
            sum_pct_usd: 2.0,
            samples: 2,
            raw_obs: vec![],
        },
    );
    tel.calib.models.insert(
        "claude-sonnet-4-6".to_string(),
        ModelCalibEntry {
            sum_weighted: 120_000.0,
            sum_usd: 0.36,
            sum_pct: 3.0,
            sum_pct_usd: 3.0,
            samples: 3,
            raw_obs: vec![],
        },
    );
    tel.calib.weekly_models.insert(
        "gemini-2.5-pro".to_string(),
        ModelCalibEntry {
            sum_weighted: 500_000.0,
            sum_usd: 1.0,
            sum_pct: 2.0,
            sum_pct_usd: 2.0,
            samples: 2,
            raw_obs: vec![],
        },
    );

    // PRO 阶段写入 gemini-2.5-pro 5h & 7d 观测
    let r_pro = now + 10_000.0;
    let r_7d = now + 500_000.0;
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 10.0, Some(r_pro), now - 5_000.0, "PRO"));
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 11.0, Some(r_pro), now - 4_900.0, "PRO"));
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.0, Some(r_7d), now - 4_900.0, "PRO"));
    // 迁移后旧 models 中 ag_gem 已移入 plan_models["PRO"]，ag_cg 仍保留在 legacy models
    assert!(!tel.calib.models.contains_key("gemini-2.5-pro"));
    assert!(tel.calib.models.contains_key("claude-sonnet-4-6"));
    assert_eq!(tel.calib.plan_models["PRO"]["gemini-2.5-pro"].samples, 2);
    assert_eq!(tel.calib.plan_weekly_models["PRO"]["gemini-2.5-pro"].samples, 2);

    let push_gem = |tel: &mut LocalTelemetry, ts: f64, in_tok: u64| {
        tel.events.push(TokenEvent {
            ts,
            model: "gemini-2.5-pro".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: in_tok,
            cache_read_tokens: 0,
            output_tokens: 0,
            session_id: "s-plan-iso".to_string(),
            is_cache_drop: false,
        });
    };
    push_gem(&mut tel, now - 4_500.0, 200_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 14.0, Some(r_pro), now - 4_400.0, "PRO"));
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem_wk", 1.5, Some(r_7d), now - 4_400.0, "PRO"));
    assert_eq!(tel.calib.plan_models["PRO"]["gemini-2.5-pro"].samples, 3);
    assert_eq!(tel.calib.plan_weekly_models["PRO"]["gemini-2.5-pro"].samples, 3);
    let pro_sum_pct = tel.calib.plan_models["PRO"]["gemini-2.5-pro"].sum_pct;

    // 2) 切换到 ULTRA：绝不清空 PRO 的 plan_models / plan_weekly_models；且在 ULTRA 下读取不到 PRO 模型校准
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 0.0, Some(r_pro), now - 3_000.0, "ULTRA"));
    assert_eq!(tel.calib.plan_models["PRO"]["gemini-2.5-pro"].samples, 3);
    assert_eq!(tel.calib.plan_weekly_models["PRO"]["gemini-2.5-pro"].samples, 3);
    assert!(tel.get_model_calib("ag_gem", "gemini-2.5-pro", false).is_none());
    assert!(tel.get_model_calib("ag_gem", "gemini-2.5-pro", true).is_none());

    // ULTRA 下写入独立观测
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 1.0, Some(r_pro), now - 2_900.0, "ULTRA"));
    push_gem(&mut tel, now - 2_500.0, 400_000);
    assert!(tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 2.0, Some(r_pro), now - 2_400.0, "ULTRA"));
    assert_eq!(tel.calib.plan_models["ULTRA"]["gemini-2.5-pro"].samples, 1);
    assert_eq!(tel.calib.plan_models["PRO"]["gemini-2.5-pro"].samples, 3);
    assert!((tel.calib.plan_models["PRO"]["gemini-2.5-pro"].sum_pct - pro_sum_pct).abs() < 1e-9);

    // 3) 切回 PRO：原 PRO 校准完好保留且不混入 ULTRA 数据
    assert!(!tel.record_quota_observation_with_plan(&data_dir, "ag_gem", 14.0, Some(r_pro), now - 1_000.0, "PRO"));
    let restored = tel.get_model_calib("ag_gem", "gemini-2.5-pro", false).unwrap();
    assert_eq!(restored.samples, 3);
    assert!((restored.sum_pct - pro_sum_pct).abs() < 1e-9);
    assert_eq!(tel.calib.plan_models["ULTRA"]["gemini-2.5-pro"].samples, 1);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_live_user_input_session_enters_session_flows_immediately() {
    let tmp_root = std::env::temp_dir().join(format!(
        "gem_quota_live_user_input_flow_test_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    let brain_dir = tmp_root.join("brain");
    let sid = "sess-first-turn-input";
    let log_dir = brain_dir.join(sid).join(".system_generated").join("logs");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    let now = now_unix_secs();
    let t_path = log_dir.join("transcript.jsonl");
    let l1 = serde_json::json!({
        "type": "USER_INPUT",
        "created_at": now - 2.0
    });
    {
        let mut f = File::create(&t_path).unwrap();
        writeln!(f, "{}", l1).unwrap();
    }

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir));
    tel.scan_incremental();
    tel.session_titles
        .insert(sid.to_string(), "首轮实时对话".to_string());

    let flows = tel.build_session_flows("all", Some(now - FIVE_HOURS_SECS));
    assert_eq!(flows.len(), 1);
    let flow = &flows[0];
    assert_eq!(flow.session_id, sid);
    assert_eq!(flow.work_state, "running");
    assert_eq!(flow.turns, 0);
    assert_eq!(flow.total_tokens, 0);
    assert_eq!(flow.title, "首轮实时对话");
    assert_eq!(flow.pool, "ag_gem");
    assert_eq!(flow.instances.len(), 1);
    assert_eq!(flow.instances[0].work_state, "running");

    // live_work_summary 复用 build_session_flows 结果，不应重复计数
    let summary = tel.live_work_summary();
    assert_eq!(summary.running_count, 1);
    assert_eq!(summary.by_source["ag_gem"].running_count, 1);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_crossed_prev_reset_and_time_weighted_trim() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_cross_rst_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let t0 = 1_750_000_000.0;
    // 上一周期锚点在 t0 + 1000.0 到期
    tel.record_quota_observation(&data_dir, "ag_gem", 20.0, Some(t0 + 1000.0), t0);
    // 跨过 prev.reset_ts + 120s 后才收到新观测，且新接口恰好没给 reset_ts (None) 且 pct 更高 (25%)
    // 必须识别 crossed_prev_reset 并重建冷锚点，不能产生跨周期样本
    let recorded = tel.record_quota_observation(&data_dir, "ag_gem", 25.0, None, t0 + 1200.0);
    assert!(!recorded);
    let caps = tel.build_pool_caps_map(false);
    assert_eq!(caps.get("ag_gem").map(|c| c.total_samples).unwrap_or(0), 0);

    // 验证时间加权 15% 修剪：10 条 100 天前的低容量旧样本 + 2 条当前高容量新样本
    // 新样本权重=1.0 远超总权重的 15%，绝不会被旧样本挤出修剪边界
    let old_ts = t0 - 100.0 * 86_400.0;
    let mut owned: Vec<PoolCapSample> = (0..10)
        .map(|i| PoolCapSample {
            ts: old_ts + (i as f64) * 10.0,
            date_ymd: "2025-01-01".to_string(),
            delta_pct: 2.0,
            delta_weighted: 200_000.0,
            delta_usd: 2.0, // 100%/cap = $100
            plan: "PRO".to_string(),
        })
        .collect();
    for i in 0..2 {
        owned.push(PoolCapSample {
            ts: t0 + (i as f64) * 10.0,
            date_ymd: "2025-04-11".to_string(),
            delta_pct: 2.0,
            delta_weighted: 600_000.0,
            delta_usd: 6.0, // 100%/cap = $300
            plan: "PRO".to_string(),
        });
    }
    let refs: Vec<&PoolCapSample> = owned.iter().collect();
    let (est_tok, est_usd) = estimate_trimmed_pool_cap(&refs, false);
    assert!(est_tok.unwrap_or(0.0) > 25_000_000.0, "est_tok={:?}", est_tok);
    assert!(est_usd.unwrap_or(0.0) > 280.0, "est_usd={:?}", est_usd);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_context_summary_compact_count_accuracy() {
    let real_1 = br#"{"type":"CONTEXT_SUMMARY","content":"<CONTEXT_SUMMARY>compressed 1</CONTEXT_SUMMARY>"}"#;
    let real_2 = br#"{"type":"SYSTEM_MESSAGE","content":"  <CONTEXT_SUMMARY>\nsummary body\n</CONTEXT_SUMMARY>"}"#;
    let real_3 = br#"{"type":"CHECKPOINT","summary":"<CONTEXT_SUMMARY>ckpt</CONTEXT_SUMMARY>"}"#;
    let real_4 = br##"{"type":"CHECKPOINT","source":"SYSTEM","content":"# Resuming from a compaction\n\nYou are continuing work on the task described above."}"##;

    let prose_planner = br#"{"type":"PLANNER_RESPONSE","content":"<CONTEXT_SUMMARY> should not count in assistant text"}"#;
    let prose_tool = br#"{"type":"TOOL_RESPONSE","content":"<CONTEXT_SUMMARY> quoted from file"}"#;
    let prose_user_mid = br#"{"type":"USER_INPUT","content":"please avoid miscounting <CONTEXT_SUMMARY> in prose"}"#;
    let unrelated = br#"{"type":"PLANNER_RESPONSE","content":"normal reply"}"#;

    assert!(telemetry::is_context_summary_compact_line(real_1));
    assert!(telemetry::is_context_summary_compact_line(real_2));
    assert!(telemetry::is_context_summary_compact_line(real_3));
    assert!(telemetry::is_context_summary_compact_line(real_4));

    assert!(!telemetry::is_context_summary_compact_line(prose_planner));
    assert!(!telemetry::is_context_summary_compact_line(prose_tool));
    assert!(!telemetry::is_context_summary_compact_line(prose_user_mid));
    assert!(!telemetry::is_context_summary_compact_line(unrelated));
}

#[test]
fn test_infer_context_limit_agy_internal_ignores_1m_cache_and_subagent_cost() {
    let mut cached = builtin_fallback_pricing();
    cached.prices.push(crate::pricing::ModelPriceEntry {
        model_key: "gemini-4-neon-medium".to_string(),
        display_name: "Gemini 4 Neon Medium".to_string(),
        pool: "ag_gem".to_string(),
        input_per_m: 1.25,
        cache_read_per_m: 0.125,
        output_per_m: 10.0,
        max_input_tokens: Some(1_048_576),
    });
    assert_eq!(infer_context_limit("gemini-4-neon-medium", &cached), 512_000);
    assert_eq!(infer_context_limit("gemini-4-hydrogen", &cached), 512_000);

    let tmp_root = std::env::temp_dir().join(format!("agy_subagent_title_cost_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    tel.summary_cache.rows.insert(
        "root-1".to_string(),
        SummaryDbRow {
            title: Some("主任务".to_string()),
            workspace_name: Some("LiquidQuota".to_string()),
            parent_id: None,
            nesting_depth: 0,
            agent_name: None,
            not_fully_idle: false,
            is_blocked_for_user: false,
        },
    );
    tel.summary_cache.rows.insert(
        "child-1".to_string(),
        SummaryDbRow {
            title: Some("排查构建报错".to_string()),
            workspace_name: Some("LiquidQuota".to_string()),
            parent_id: Some("root-1".to_string()),
            nesting_depth: 1,
            agent_name: Some("self".to_string()),
            not_fully_idle: false,
            is_blocked_for_user: false,
        },
    );
    tel.child_to_parent.insert("child-1".to_string(), "root-1".to_string());

    tel.events.push(TokenEvent {
        ts: now - 20.0,
        model: "claude-sonnet-4".to_string(),
        pool: "ag_cg".to_string(),
        input_tokens: 1_000_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "root-1".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 10.0,
        model: "claude-sonnet-4".to_string(),
        pool: "ag_cg".to_string(),
        input_tokens: 500_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "child-1".to_string(),
        is_cache_drop: false,
    });

    let flows = tel.build_session_flows("all", None);
    let flow = flows.iter().find(|f| f.session_id == "root-1").expect("root flow");
    // claude-sonnet-4: $3.00 / 1M input -> root=$3.00, child=$1.50, total=$4.50
    assert!((flow.equiv_usd - 4.5).abs() < 1e-6, "flow.equiv_usd={}", flow.equiv_usd);

    let sub = flow
        .instances
        .iter()
        .find(|i| i.session_id == "child-1")
        .expect("child instance");
    assert_eq!(sub.label, "排查构建报错");
    assert_eq!(sub.agent_type, "self");
    assert!((sub.equiv_usd - 1.5).abs() < 1e-6, "sub.equiv_usd={}", sub.equiv_usd);

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_subagent_role_extraction_from_invoke_and_generic() {
    let invoke_line = br#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent","args":{"Role":"\"WB Telemetry & Sync Maintainer\"","TypeName":"self"}}]}"#;
    let generic_line = br#"{"type":"GENERIC","content":"Created the following subagent:\n{\"conversationId\":\"08f041a0-171d-4126-9ab6-5674e295b065\",\"role\":\"WB Telemetry & Sync Maintainer\"}"}"#;

    let roles = telemetry::extract_invoke_subagent_roles(invoke_line);
    assert_eq!(roles, vec!["WB Telemetry & Sync Maintainer".to_string()]);
    let cid = telemetry::extract_created_subagent_cid(generic_line);
    assert_eq!(
        cid.as_deref(),
        Some("08f041a0-171d-4126-9ab6-5674e295b065")
    );
}

#[test]
fn test_cap_5h_usd_recomputes_from_raw_obs_on_pricing_change() {
    let tmp_root =
        std::env::temp_dir().join(format!("agy_cap_usd_recalc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, None);
    let now = now_unix_secs();

    let mut obs = Vec::new();
    for i in 0..6 {
        obs.push(RawCalibObs {
            ts: now - (i as f64) * 60.0,
            d_in: 100_000.0,
            d_cr: 0.0,
            d_out: 0.0,
            d_pct: 1.0,
        });
    }
    tel.calib.models.insert(
        "gemini-4-helium".to_string(),
        ModelCalibEntry {
            samples: 6,
            sum_pct: 6.0,
            sum_weighted: 600_000.0,
            sum_usd: 0.18, // 模拟旧价 $0.30/M 写入的历史缓存
            sum_pct_usd: 6.0,
            raw_obs: obs,
        },
    );
    tel.events.push(TokenEvent {
        ts: now - 30.0,
        model: "gemini-4-helium".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 100_000,
        cache_read_tokens: 0,
        output_tokens: 0,
        session_id: "s1".to_string(),
        is_cache_drop: false,
    });

    // 当前内置新价 gemini-4-helium: $1.50/M -> 6 * $0.15 / 6% * 100% = $15.0 (绝非旧缓存 $3.0)
    let p1 = tel.build_insights_payload("ag_gem", "5h", "auto", &HashMap::new());
    let m1 = p1
        .models
        .iter()
        .find(|m| m.model_id == "gemini-4-helium")
        .expect("helium model");
    let u1 = m1.cap_5h_usd.expect("cap_5h_usd present");
    assert!((u1 - 15.0).abs() < 0.05, "expected ~15.0, got {u1}");

    // 修改 pricing 单价翻倍到 $3.00/M -> cap_5h_usd 立即翻倍为 ~$30.0
    for entry in &mut tel.pricing.prices {
        if entry.model_key == "gemini-4-helium" || entry.model_key == "gemini-helium" {
            entry.input_per_m = 3.00;
        }
    }
    let p2 = tel.build_insights_payload("ag_gem", "5h", "auto", &HashMap::new());
    let m2 = p2
        .models
        .iter()
        .find(|m| m.model_id == "gemini-4-helium")
        .expect("helium model updated");
    let u2 = m2.cap_5h_usd.expect("cap_5h_usd updated");
    assert!((u2 - 30.0).abs() < 0.05, "expected ~30.0, got {u2}");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_v251b_cmd_approval_vs_active_build_and_bypass_released() {
    use super::proc_tree::ActiveCommandProc;
    use super::session_flow::derive_instance_work_state_with_proc;

    let now = now_unix_secs();
    let mut rt = SessionRuntimeState {
        last_event_type: "PLANNER_RESPONSE".to_string(),
        last_tool_names: vec!["run_command".to_string()],
        last_ts: now - 8.0,
        last_file_mtime: now - 8.0,
        ..Default::default()
    };

    // 无活跃子进程 -> >= 5s 快响等命令审批
    let (st, act, _) = derive_instance_work_state_with_proc(Some(&rt), true, false, 0.0, now, None);
    assert_eq!(st, "waiting_approval");
    assert_eq!(act, "等命令审批");

    // 检测到 cargo 构建子进程 -> 保持绿灯 "构建中(cargo)"
    let cargo_proc = ActiveCommandProc {
        exe_name: "cargo".to_string(),
        is_build_tool: true,
        created_unix_secs: Some(now - 6.0),
    };
    let (st2, act2, _) =
        derive_instance_work_state_with_proc(Some(&rt), true, false, 0.0, now, Some(&cargo_proc));
    assert_eq!(st2, "running");
    assert_eq!(act2, "构建中(cargo)");

    // BypassSandbox 已放行（检测到子进程）-> 也走绿灯构建，不误报等授权确认
    rt.last_tool_bypass_sandbox = true;
    let (st3, act3, _) =
        derive_instance_work_state_with_proc(Some(&rt), true, false, 0.0, now, Some(&cargo_proc));
    assert_eq!(st3, "running");
    assert_eq!(act3, "构建中(cargo)");

    // 有构建子进程但超过 600s -> 真卡死兜底 stalled / 工具卡顿
    rt.last_ts = now - 610.0;
    rt.last_file_mtime = now - 610.0;
    let (st4, act4, _) =
        derive_instance_work_state_with_proc(Some(&rt), true, false, 0.0, now, Some(&cargo_proc));
    assert_eq!(st4, "stalled");
    assert_eq!(act4, "工具卡顿");
}

#[test]
fn test_v251b_non_approval_tools_and_error_classification_and_compact() {
    use super::telemetry::classify_error_kind;

    let now = now_unix_secs();

    // 免审批工具 search_web: <60 running, 60..120 possibly_stalled/耗时较长, >=120 stalled/工具卡顿
    let mut rt = SessionRuntimeState {
        last_event_type: "PLANNER_RESPONSE".to_string(),
        last_tool_names: vec!["search_web".to_string()],
        last_ts: now - 20.0,
        last_file_mtime: now - 20.0,
        ..Default::default()
    };
    assert_eq!(
        derive_instance_work_state(Some(&rt), true, false, 0.0, now).1,
        "联网搜索"
    );
    rt.last_ts = now - 70.0;
    rt.last_file_mtime = now - 70.0;
    let (ps_st, ps_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(ps_st, "possibly_stalled");
    assert_eq!(ps_act, "耗时较长");
    rt.last_ts = now - 130.0;
    rt.last_file_mtime = now - 130.0;
    let (st_st, st_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(st_st, "stalled");
    assert_eq!(st_act, "工具卡顿");

    // schedule 等待不报卡顿，保持 running / 定时等待
    rt.last_tool_names = vec!["schedule".to_string()];
    rt.last_ts = now - 180.0;
    rt.last_file_mtime = now - 180.0;
    let (sch_st, sch_act, _) = derive_instance_work_state(Some(&rt), true, false, 0.0, now);
    assert_eq!(sch_st, "running");
    assert_eq!(sch_act, "定时等待");

    // 错误行分类（不保留原文）
    assert_eq!(
        classify_error_kind(br#"{"status":"ERROR","error":"HTTP 429 resource_exhausted"}"#, "PLANNER_RESPONSE", false),
        ErrorKind::RateLimited
    );
    assert_eq!(
        classify_error_kind(br#"{"status":"ERROR","message":"stream EOF broken pipe"}"#, "PLANNER_RESPONSE", false),
        ErrorKind::StreamRetry
    );
    assert_eq!(
        classify_error_kind(br#"{"status":"ERROR","message":"request timed out network"}"#, "PLANNER_RESPONSE", false),
        ErrorKind::NetworkRetry
    );
    assert_eq!(
        classify_error_kind(br#"{"status":"ERROR","message":"503 service overloaded"}"#, "PLANNER_RESPONSE", false),
        ErrorKind::ServiceRetry
    );
    assert_eq!(
        classify_error_kind(br#"{"status":"ERROR","message":"user cancelled request"}"#, "PLANNER_RESPONSE", false),
        ErrorKind::Aborted
    );

    // 上下文压缩：<=12s 且晚于等于 last_ts -> 整理上下文
    let rt_compact = SessionRuntimeState {
        last_event_type: "CHECKPOINT".to_string(),
        last_ts: now - 5.0,
        last_file_mtime: now - 5.0,
        last_compact_ts: now - 5.0,
        ..Default::default()
    };
    let (c_st, c_act, _) = derive_instance_work_state(Some(&rt_compact), true, false, 0.0, now);
    assert_eq!(c_st, "running");
    assert_eq!(c_act, "整理上下文");

    // 隐私安全短提示：路径只保留 basename，含 secret/token 过滤
    let parsed_file: RawTranscriptLine = serde_json::from_str(
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"read_file","args":{"Path":"D:\\AI\\plugin\\LiquidQuota\\src\\pricing.rs"}}]}"#,
    )
    .unwrap();
    assert_eq!(parsed_file.tool_calls.hint.as_deref(), Some("pricing.rs"));

    let parsed_secret: RawTranscriptLine = serde_json::from_str(
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"run_command","args":{"toolSummary":"copy api_key token secret"}}]}"#,
    )
    .unwrap();
    assert_eq!(parsed_secret.tool_calls.hint, None);
}

#[test]
fn test_v251b_subagent_bubbling_single_multi_and_alert() {
    let tmp_root =
        std::env::temp_dir().join(format!("gem_quota_v251b_sub_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let data_dir = tmp_root.join("data");
    let brain_dir = tmp_root.join("brain");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&brain_dir).unwrap();

    let now = now_unix_secs();
    let mut tel = LocalTelemetry::with_brain_dir(&data_dir, Some(brain_dir));
    tel.child_to_parent
        .insert("child-1".to_string(), "root-1".to_string());
    tel.child_to_parent
        .insert("child-2".to_string(), "root-1".to_string());
    tel.subagent_roles
        .insert("child-1".to_string(), "调研员A".to_string());
    tel.subagent_roles
        .insert("child-2".to_string(), "调研员B".to_string());

    tel.events.push(TokenEvent {
        ts: now - 30.0,
        model: "gemini-4-neon".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 1000,
        cache_read_tokens: 1000,
        output_tokens: 200,
        session_id: "root-1".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 10.0,
        model: "gemini-4-neon".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 500,
        cache_read_tokens: 500,
        output_tokens: 100,
        session_id: "child-1".to_string(),
        is_cache_drop: false,
    });
    tel.events.push(TokenEvent {
        ts: now - 10.0,
        model: "gemini-4-neon".to_string(),
        pool: "ag_gem".to_string(),
        input_tokens: 500,
        cache_read_tokens: 500,
        output_tokens: 100,
        session_id: "child-2".to_string(),
        is_cache_drop: false,
    });

    tel.session_runtime.insert(
        "root-1".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["invoke_subagent".to_string()],
            last_ts: now - 8.0,
            last_file_mtime: now - 8.0,
            ..Default::default()
        },
    );
    // 两个活跃子代理同动作 "检索代码" -> 主会话 "子代理×2·检索代码"
    tel.session_runtime.insert(
        "child-1".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["read_file".to_string()],
            last_tool_hint: Some("pricing.rs".to_string()),
            last_ts: now - 2.0,
            last_file_mtime: now - 2.0,
            ..Default::default()
        },
    );
    tel.session_runtime.insert(
        "child-2".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["grep_search".to_string()],
            last_ts: now - 2.0,
            last_file_mtime: now - 2.0,
            ..Default::default()
        },
    );

    let flows = tel.build_session_flows("all", None);
    let root = flows.iter().find(|f| f.session_id == "root-1").unwrap();
    assert_eq!(root.active_subagent_count, 2);
    assert_eq!(root.work_state, "running");
    assert_eq!(root.action_label, "子代理×2·检索代码");

    let summary = tel.live_work_summary();
    assert!(summary.tooltip_lines.iter().any(|l| l.contains("调研员A") && l.contains("pricing.rs")));

    // 其中一个子代理触发等命令审批 -> 高优先级告警冒泡至主会话
    if let Some(c1) = tel.session_runtime.get_mut("child-1") {
        c1.last_tool_names = vec!["run_command".to_string()];
        c1.last_ts = now - 8.0;
        c1.last_file_mtime = now - 8.0;
    }
    let flows2 = tel.build_session_flows("all", None);
    let root2 = flows2.iter().find(|f| f.session_id == "root-1").unwrap();
    assert_eq!(root2.work_state, "waiting_approval");
    assert_eq!(root2.action_label, "子代理·等命令审批");
    // 主会话空闲 215s，子代理等了 26s -> 冒泡后主会话秒数必须同步为 26
    if let Some(rt) = tel.session_runtime.get_mut("root-1") {
        rt.last_ts = now - 215.0;
        rt.last_file_mtime = now - 215.0;
    }
    if let Some(ev) = tel.events.iter_mut().find(|e| e.session_id == "child-1") {
        ev.ts = now - 26.0;
    }
    tel.summary_cache.rows.insert(
        "child-1".to_string(),
        SummaryDbRow {
            not_fully_idle: true,
            ..Default::default()
        },
    );
    if let Some(c1) = tel.session_runtime.get_mut("child-1") {
        c1.last_ts = now - 26.0;
        c1.last_file_mtime = now - 26.0;
    }
    let flows3 = tel.build_session_flows("all", None);
    let root3 = flows3.iter().find(|f| f.session_id == "root-1").unwrap();
    assert_eq!(root3.action_label, "子代理·等命令审批");
    assert!(root3.state_secs >= 25 && root3.state_secs <= 27, "expected ~26, got {}", root3.state_secs);

    // 单轮多工具：高优阻塞工具 hint 覆盖低优文件工具 hint
    let multi_tc: RawTranscriptLine = serde_json::from_str(
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"name":"edit_file","args":{"Path":"ui/styles/insights.css"}},{"name":"run_command","args":{"toolSummary":"Check release build","CommandLine":"cargo check --release --locked --offline"}}]}"#,
    )
    .unwrap();
    assert_eq!(multi_tc.tool_calls.hint.as_deref(), Some("Check release build"));

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_scan_incremental_in_memory_and_flush_order() {
    let base = std::env::temp_dir().join(format!(
        "lq_scan_split_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&base);
    let data_a = base.join("data_a");
    let data_b = base.join("data_b");
    let brain = base.join("brain");
    let log_dir = brain.join("sess-1").join(".system_generated").join("logs");
    fs::create_dir_all(&data_a).unwrap();
    fs::create_dir_all(&data_b).unwrap();
    fs::create_dir_all(&log_dir).unwrap();

    let ts_str = "2026-12-28T10:00:00Z";
    let line = format!(
        r#"{{"type":"PLANNER_RESPONSE","model":"gemini-4-neon","created_at":"{ts_str}","input_tokens":1000,"cache_read_tokens":200,"output_tokens":300}}"#
    );
    fs::write(log_dir.join("transcript.jsonl"), format!("{line}\n")).unwrap();

    // 1) Two-phase path: in-memory scan produces full delta/state without disk writes yet.
    let mut tel_a = LocalTelemetry::with_brain_dir(&data_a, Some(brain.clone()));
    let (delta_a, pending_a) = tel_a.scan_incremental_in_memory();
    assert_eq!(delta_a.new_turns, 1);
    assert!(pending_a.needs_flush());
    assert!(!data_a.join("turns.db").exists());
    assert!(!data_a.join("telemetry_history.json").exists());

    // Flushing persists both turns.db and telemetry_history.json in order.
    tel_a.flush_persistence(pending_a);
    assert!(data_a.join("turns.db").exists());
    assert!(data_a.join("telemetry_history.json").exists());

    // 2) Wrapper path: scan_incremental() yields identical state and artifacts.
    let mut tel_b = LocalTelemetry::with_brain_dir(&data_b, Some(brain));
    let delta_b = tel_b.scan_incremental();
    assert_eq!(delta_a.new_turns, delta_b.new_turns);
    assert_eq!(delta_a.touched_pools, delta_b.touched_pools);
    assert_eq!(tel_a.events.len(), tel_b.events.len());
    assert_eq!(
        tel_a.history.daily_records.len(),
        tel_b.history.daily_records.len()
    );
    assert_eq!(
        tel_a.history.processed_file_offsets.len(),
        tel_b.history.processed_file_offsets.len()
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn test_dual_subagent_bare_shell_does_not_mask_bypass_wait() {
    use super::proc_tree::ActiveCommandProc;
    use super::session_flow::{derive_instance_work_state_with_proc, select_active_cmd_for_record};

    let tmp_root = std::env::temp_dir().join(format!(
        "lq_dual_subagent_bypass_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root).unwrap();

    let now = now_unix_secs();
    let mut tel = LocalTelemetry::with_brain_dir(&tmp_root, None);
    tel.child_to_parent
        .insert("long-runner".to_string(), "root-1".to_string());
    tel.child_to_parent
        .insert("auth-waiter".to_string(), "root-1".to_string());

    for (sid, ts) in [
        ("root-1", now - 20.0),
        ("long-runner", now - 13.0),
        ("auth-waiter", now - 3.0),
    ] {
        tel.events.push(TokenEvent {
            ts,
            model: "gemini-4-neon".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 100,
            cache_read_tokens: 0,
            output_tokens: 20,
            session_id: sid.to_string(),
            is_cache_drop: false,
        });
    }

    tel.session_runtime.insert(
        "root-1".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["invoke_subagent".to_string()],
            last_ts: now - 20.0,
            last_file_mtime: now - 20.0,
            ..Default::default()
        },
    );
    tel.session_runtime.insert(
        "long-runner".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["run_command".to_string()],
            last_ts: now - 13.0,
            last_file_mtime: now - 13.0,
            ..Default::default()
        },
    );
    let auth_rt = SessionRuntimeState {
        last_event_type: "PLANNER_RESPONSE".to_string(),
        last_tool_names: vec!["run_command".to_string()],
        last_tool_bypass_sandbox: true,
        last_ts: now - 3.0,
        last_file_mtime: now - 3.0,
        ..Default::default()
    };
    tel.session_runtime
        .insert("auth-waiter".to_string(), auth_rt.clone());

    // 场景 1：Long Runner 在 t=now-13.0 拉起并残留 powershell (created=now-12.8)；
    // Auth Waiter 在 t=now-3.0 发起 BypassSandbox: true 等授权（idle=3s）。
    let stale_ps = ActiveCommandProc {
        exe_name: "powershell".to_string(),
        is_build_tool: false,
        created_unix_secs: Some(now - 12.8),
    };
    let flows = tel.build_session_flows_with_proc("all", None, &[stale_ps]);
    let root = flows.iter().find(|f| f.session_id == "root-1").unwrap();
    let auth_node = root
        .instances
        .iter()
        .find(|n| n.session_id == "auth-waiter")
        .unwrap();
    assert_eq!(auth_node.work_state, "waiting_approval");
    assert_eq!(auth_node.action_label, "等授权确认");
    assert_eq!(root.work_state, "waiting_approval");

    // 场景 2：即使同一时刻存在新鲜纯裸壳 powershell (!is_build_tool)，
    // BypassSandbox: true (idle >= 2.0s) 依然保持 waiting_approval / 等授权确认；
    // 一旦真实构建/子命令进程 (cargo) 出现，立刻识别为 running / 构建中(cargo)。
    let fresh_ps = ActiveCommandProc {
        exe_name: "powershell".to_string(),
        is_build_tool: false,
        created_unix_secs: Some(now - 2.8),
    };
    let bare_procs = [fresh_ps.clone()];
    let selected_bare = select_active_cmd_for_record(Some(&auth_rt), now, &bare_procs);
    assert_eq!(selected_bare, None);
    let (st_bare, act_bare, _) =
        derive_instance_work_state_with_proc(Some(&auth_rt), true, false, 0.0, now, Some(&fresh_ps));
    assert_eq!(st_bare, "waiting_approval");
    assert_eq!(act_bare, "等授权确认");

    let cargo_proc = ActiveCommandProc {
        exe_name: "cargo".to_string(),
        is_build_tool: true,
        created_unix_secs: Some(now - 2.5),
    };
    let mixed_procs = [fresh_ps, cargo_proc.clone()];
    let selected_cargo =
        select_active_cmd_for_record(Some(&auth_rt), now, &mixed_procs);
    assert_eq!(selected_cargo, Some(&cargo_proc));
    let (st_cargo, act_cargo, _) = derive_instance_work_state_with_proc(
        Some(&auth_rt),
        true,
        false,
        0.0,
        now,
        selected_cargo,
    );
    assert_eq!(st_cargo, "running");
    assert_eq!(act_cargo, "构建中(cargo)");

    let _ = fs::remove_dir_all(&tmp_root);
}

#[test]
fn test_background_task_wait_state_after_final_reply() {
    use super::proc_tree::ActiveCommandProc;
    use super::session_flow::derive_instance_work_state_with_proc;

    let now = 1_800_000_200.0;
    let mk_rt = |idle: f64, bg_task_active: bool| SessionRuntimeState {
        last_ts: now - idle,
        last_file_mtime: now - idle,
        last_event_type: "PLANNER_RESPONSE".to_string(),
        last_tool_names: vec![],
        bg_task_active,
        ..Default::default()
    };

    // 1) 普通对话结束（bg_task_active=false），即使 DB 的 not_fully_idle 滞留为 true 也直接显示已完成，不闪烁
    let rt_plain = mk_rt(12.0, false);
    let (st1, act1, _) =
        derive_instance_work_state_with_proc(Some(&rt_plain), true, false, 0.0, now, None);
    assert_eq!(st1, "just_done");
    assert_eq!(act1, "已完成");

    // 2) 明确存在后台任务（bg_task_active=true）且 DB not_fully_idle=true -> 识别为等待后台任务
    let rt_bg = mk_rt(12.0, true);
    let (st2, act2, _) =
        derive_instance_work_state_with_proc(Some(&rt_bg), true, false, 0.0, now, None);
    assert_eq!(st2, "running");
    assert_eq!(act2, "等待后台任务");

    // 3) 若同时命中活跃构建进程，细化显示后台构建(cargo)
    let cargo_proc = ActiveCommandProc {
        exe_name: "cargo".to_string(),
        is_build_tool: true,
        created_unix_secs: Some(now - 10.0),
    };
    let (st3, act3, _) = derive_instance_work_state_with_proc(
        Some(&rt_bg),
        true,
        false,
        0.0,
        now,
        Some(&cargo_proc),
    );
    assert_eq!(st3, "running");
    assert_eq!(act3, "后台构建(cargo)");

    // 4) 后台任务结束后 DB 的 not_fully_idle 归 false -> 恢复已完成
    let (st4, act4, _) =
        derive_instance_work_state_with_proc(Some(&rt_bg), false, false, 0.0, now, None);
    assert_eq!(st4, "just_done");
    assert_eq!(act4, "已完成");
}

#[test]
fn test_dual_subagent_same_second_node_does_not_mask_bypass_wait() {
    use super::proc_tree::{detect_active_commands_from_procs, ProcInfo};

    let tmp_root = std::env::temp_dir().join(format!(
        "lq_dual_subagent_exclusive_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root).unwrap();

    let now = now_unix_secs();

    // 1) 终端子树去重：antigravity -> powershell(now-6.9) -> node(now-6.8) 严格只产出 1 个槽位 (node)
    let procs = vec![
        ProcInfo {
            pid: 10,
            ppid: 1,
            exe_lower: "antigravity.exe".to_string(),
            created_unix_secs: Some(now - 3600.0),
        },
        ProcInfo {
            pid: 20,
            ppid: 10,
            exe_lower: "powershell.exe".to_string(),
            created_unix_secs: Some(now - 6.9),
        },
        ProcInfo {
            pid: 30,
            ppid: 20,
            exe_lower: "node.exe".to_string(),
            created_unix_secs: Some(now - 6.8),
        },
    ];
    let detected = detect_active_commands_from_procs(&procs, 999, now - 7.0);
    assert_eq!(detected.len(), 1, "expected 1 slot, got {detected:?}");
    assert_eq!(detected[0].exe_name, "node");
    assert!(detected[0].is_build_tool);

    // 2) 非 BypassSandbox 优先 1 对 1 独占分配：
    // Long Runner (bypass=false, last_ts=now-7.0) 与 Auth Waiter (bypass=true, last_ts=now-5.0)
    let mut tel = LocalTelemetry::with_brain_dir(&tmp_root, None);
    tel.child_to_parent
        .insert("long-runner".to_string(), "root-1".to_string());
    tel.child_to_parent
        .insert("auth-waiter".to_string(), "root-1".to_string());

    for (sid, ts) in [
        ("root-1", now - 10.0),
        ("long-runner", now - 7.0),
        ("auth-waiter", now - 5.0),
    ] {
        tel.events.push(TokenEvent {
            ts,
            model: "gemini-4-neon".to_string(),
            pool: "ag_gem".to_string(),
            input_tokens: 100,
            cache_read_tokens: 0,
            output_tokens: 20,
            session_id: sid.to_string(),
            is_cache_drop: false,
        });
    }

    tel.session_runtime.insert(
        "root-1".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["invoke_subagent".to_string()],
            last_ts: now - 10.0,
            last_file_mtime: now - 10.0,
            ..Default::default()
        },
    );
    tel.session_runtime.insert(
        "long-runner".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["run_command".to_string()],
            last_tool_bypass_sandbox: false,
            last_ts: now - 7.0,
            last_file_mtime: now - 7.0,
            ..Default::default()
        },
    );
    tel.session_runtime.insert(
        "auth-waiter".to_string(),
        SessionRuntimeState {
            last_event_type: "PLANNER_RESPONSE".to_string(),
            last_tool_names: vec!["run_command".to_string()],
            last_tool_bypass_sandbox: true,
            last_ts: now - 5.0,
            last_file_mtime: now - 5.0,
            ..Default::default()
        },
    );

    let flows = tel.build_session_flows_with_proc("all", None, &detected);
    let root = flows.iter().find(|f| f.session_id == "root-1").unwrap();
    let runner_node = root
        .instances
        .iter()
        .find(|n| n.session_id == "long-runner")
        .unwrap();
    let auth_node = root
        .instances
        .iter()
        .find(|n| n.session_id == "auth-waiter")
        .unwrap();

    assert_eq!(runner_node.work_state, "running");
    assert_eq!(runner_node.action_label, "构建中(node)");
    assert_eq!(auth_node.work_state, "waiting_approval");
    assert_eq!(auth_node.action_label, "等授权确认");
    assert_eq!(root.work_state, "waiting_approval");

    let summary = tel.live_work_summary_with_proc(&detected);
    assert_eq!(summary.top_state, "waiting_approval");

    let _ = fs::remove_dir_all(&tmp_root);
}
