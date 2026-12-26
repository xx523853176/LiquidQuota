use super::*;
use super::db::{clean_session_title, normalize_workspace_name, parse_credit_value};
use std::fs::{self, File};
use std::io::Write;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = File::create(path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    #[test]
    fn credit_multiplier_parse() {
        assert_eq!(parse_credit_multiplier("x0.11"), Some(0.11));
        assert_eq!(parse_credit_multiplier(" X1.00 "), Some(1.0));
        assert_eq!(parse_credit_multiplier("x0.00"), Some(0.0));
        assert_eq!(parse_credit_multiplier("0x"), Some(0.0));
        assert_eq!(parse_credit_multiplier("1.5x"), Some(1.5));
        assert_eq!(parse_credit_multiplier("x2"), Some(2.0));
        assert_eq!(parse_credit_multiplier("0"), Some(0.0));
        assert_eq!(parse_credit_multiplier("*0.25"), Some(0.25));
        assert_eq!(parse_credit_multiplier("2.5*"), Some(2.5));
        assert_eq!(parse_credit_multiplier(""), None);
        assert_eq!(parse_credit_multiplier("abc"), None);
        assert_eq!(parse_credit_value(&serde_json::json!(0)), Some(0.0));
        assert_eq!(parse_credit_value(&serde_json::json!(1.5)), Some(1.5));
        assert_eq!(parse_credit_value(&serde_json::json!("0x")), Some(0.0));
        assert_eq!(parse_credit_value(&serde_json::json!("1.5x")), Some(1.5));
    }

    #[test]
    fn scans_local_fixture_readonly() {
        let root = std::env::temp_dir().join(format!("wb_tel_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 会话 JSONL：两个请求，其一已终态
        let line1 = format!(
            r#"{{"type":"message","timestamp":{},"providerData":{{"conversationRequestId":"req-a"}}}}"#,
            now_ms - 5000
        );
        let line2 = format!(
            r#"{{"type":"reasoning","timestamp":{},"providerData":{{"conversationRequestId":"req-a","model":"deepseek-v4.1-flash"}}}}"#,
            now_ms - 4500
        );
        let line3 = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-1","providerData":{{"conversationRequestId":"req-a","model":"deepseek-v4.1-flash","finishReason":"end_turn","rawUsage":{{"prompt_tokens":1000,"prompt_cache_hit_tokens":800,"completion_tokens":200,"credit":1.18}}}}}}"#,
            now_ms - 1000
        );
        let line4 = format!(
            r#"{{"type":"reasoning","timestamp":{},"providerData":{{"conversationRequestId":"req-b","model":"deepseek-v4.1-flash"}}}}"#,
            now_ms - 2000
        );
        let jsonl = format!("{}\n{}\n{}\n{}\n", line1, line2, line3, line4);
        write_file(&root.join("projects").join("ws").join("s.jsonl"), &jsonl);

        // 产品配置
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[{"id":"deepseek-v4.1-flash","name":"DeepSeek-V4.1-Flash","vendor":"f","credits":"x0.11"}]}}}"#,
        );

        // SQLite 数据库（测试自建临时库，不含真实数据）
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-1','working',?1,?1,0,'deepseek-v4.1-flash')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-1',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-a":1.18,"req-b":0.43}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(s.available);
        assert_eq!(s.total_requests, 2);
        assert!((s.total_credits - 1.61).abs() < 1e-6, "total {}", s.total_credits);
        assert_eq!(s.working_sessions, 1);
        assert_eq!(s.active_session_ids, vec!["sess-1".to_string()]);
        assert_eq!(
            s.session_states.get("sess-1").map(String::as_str),
            Some("working")
        );
        assert_eq!(s.latest_status, "working");
        assert_eq!(s.models.len(), 1);
        assert_eq!(s.models[0].model, "deepseek-v4.1-flash");
        assert_eq!(s.models[0].nominal_multiplier, Some(0.11));
        assert_eq!(s.models[0].display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(s.models[0].requests, 2);
        assert!((s.models[0].avg_credits - 0.81).abs() < 1e-6);
        assert_eq!(s.daily.len(), 1);
        assert!((s.daily[0].by_model.get("deepseek-v4.1-flash").copied().unwrap_or(0.0) - 1.61).abs() < 1e-6);
        assert_eq!(s.total_prompt_tokens, 1000);
        assert_eq!(s.cache_hit_tokens, 800);
        assert_eq!(s.completion_tokens, 200);
        assert_eq!(s.total_tokens, 1200);
        assert!((s.cache_hit_pct - 80.0).abs() < 1e-6);
        assert_eq!(s.requests.len(), 2);
        let req_a = s.requests.iter().find(|r| r.request_id == "req-a").unwrap();
        assert_eq!(req_a.session_id, "sess-1");
        assert_eq!(req_a.steps, 1);
        assert_eq!(req_a.cache_hit_tokens, 800);
        assert_eq!(s.models[0].steps, 1);
        assert_eq!(s.models[0].cache_hit_tokens, 800);

        // 公开单价换算：800 命中 / 200 未命中 / 200 输出
        let pricing = crate::pricing::PricingCache {
            prices: vec![crate::pricing::ModelPriceEntry {
                model_key: "deepseek-v4.1-flash".to_string(),
                display_name: "DeepSeek-V4.1-Flash".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 1.0,
                cache_read_per_m: 0.1,
                output_per_m: 4.0,
                max_input_tokens: None,
            }],
            ..Default::default()
        };
        let mut s_priced = s.clone();
        apply_pricing(&mut s_priced, &pricing);
        assert!(s_priced.models[0].usd_per_credit.unwrap() > 0.0);
        assert!(s_priced.models[0].api_equiv_usd > 0.0);

        let unified = tel.to_unified_turns();
        assert_eq!(unified.len(), 2);
        let u_a = unified.iter().find(|u| u.credits == Some(1.18)).unwrap();
        assert_eq!(u_a.source, "workbuddy");
        assert_eq!(u_a.pool, "workbuddy");
        assert_eq!(u_a.model_id, "deepseek-v4.1-flash");
        assert_eq!(u_a.display_name, "DeepSeek-V4.1-Flash");
        assert_eq!(u_a.input_tokens, 200);
        assert_eq!(u_a.cache_read_tokens, 800);
        assert_eq!(u_a.output_tokens, 200);
        assert_eq!(u_a.steps, 1);
        assert_eq!(u_a.nominal_multiplier, Some(0.11));

        // 增量追加：只读取新增行
        let extra = format!(
            "{}\n",
            r#"{"type":"reasoning","timestamp":NOW,"providerData":{"conversationRequestId":"req-c","model":"deepseek-v4.1-flash"}}"#.replace("NOW", &(now_ms - 500).to_string())
        );
        {
            let mut f = fs::OpenOptions::new().append(true).open(root.join("projects").join("ws").join("s.jsonl")).unwrap();
            f.write_all(extra.as_bytes()).unwrap();
        }
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "UPDATE session_usage SET credit_json = ?1 WHERE session_id = 'sess-1'",
                [r#"{"req-a":1.18,"req-b":0.43,"req-c":2.00}"#],
            )
            .unwrap();
        }
        tel.scan();
        let s2 = tel.summary();
        assert_eq!(s2.total_requests, 3);
        assert!((s2.total_credits - 3.61).abs() < 1e-6, "total2 {}", s2.total_credits);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_session_title_and_workspace_name() {
        assert_eq!(normalize_workspace_name(r"D:\AI\plugin\gemini_quota"), "gemini_quota");
        assert_eq!(normalize_workspace_name("/Users/alice/dev/my-app/"), "my-app");
        assert_eq!(normalize_workspace_name("d--AI-plugin-gemini_quota"), "gemini_quota");
        assert_eq!(normalize_workspace_name("file:///d:/work/demo_repo"), "demo_repo");
        assert_eq!(clean_session_title("  修复\n登录\t会话  "), "修复 登录 会话");

        let root = std::env::temp_dir().join(format!("wb_tel_meta_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl_a = format!(
            "{}\n",
            r#"{"type":"acp-terminal-state","timestamp":NOW,"sessionId":"sess-db","providerData":{"conversationRequestId":"req-db","model":"claude-sonnet-4","rawUsage":{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}"#.replace("NOW", &(now_ms - 1000).to_string())
        );
        write_file(&root.join("projects").join("ws").join("a.jsonl"), &jsonl_a);

        // 另一条会话无 DB 元数据时回退到编码目录名 d--AI-plugin-gemini_quota
        let jsonl_b = format!(
            "{}\n",
            r#"{"type":"acp-terminal-state","timestamp":NOW,"sessionId":"sess-dir","providerData":{"conversationRequestId":"req-dir","model":"claude-sonnet-4","rawUsage":{"prompt_tokens":80,"prompt_cache_hit_tokens":20,"completion_tokens":10}}}"#.replace("NOW", &(now_ms - 500).to_string())
        );
        write_file(
            &root.join("projects").join("d--AI-plugin-gemini_quota").join("b.jsonl"),
            &jsonl_b,
        );

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT, title TEXT, workspace_path TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-db','completed',?1,?1,0,'claude-sonnet-4','修复登录\n与余额','D:\\AI\\plugin\\my_workspace')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-db',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-db":2.50}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-dir',?1,?2)",
                rusqlite::params![now_ms, r#"{"req-dir":1.25}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();

        let s = tel.summary();
        let req_db = s.requests.iter().find(|r| r.request_id == "req-db").unwrap();
        assert_eq!(req_db.title, "修复登录 与余额");
        assert_eq!(req_db.workspace_name, "my_workspace");

        let req_dir = s.requests.iter().find(|r| r.request_id == "req-dir").unwrap();
        assert_eq!(req_dir.title, "");
        assert_eq!(req_dir.workspace_name, "gemini_quota");

        let turns = tel.to_unified_turns();
        let t_db = turns.iter().find(|t| t.session_id == "sess-db").unwrap();
        assert_eq!(t_db.session_title, "修复登录 与余额");
        assert_eq!(t_db.workspace_name, "my_workspace");
        let t_dir = turns.iter().find(|t| t.session_id == "sess-dir").unwrap();
        assert_eq!(t_dir.workspace_name, "gemini_quota");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fits_wb_three_rates_empirical_mult_daily_rates_and_active_secs() {
        let root = std::env::temp_dir().join(format!("wb_tel_fit_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 构造两个模型：flash (x0.11 准确) 与 mid (标称 x0.50 但实际消耗按 x0.65，偏高 +30%)
        // 时间戳：前 8 条集中在同一簇（每条间隔 30s -> 7*30 = 210s），最后 1 条隔离（+600s -> 30s），共 240s（或各模型）
        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for i in 0..8_i64 {
            let rid = format!("f-{i}");
            let ts = now_ms - 1_200_000 + i * 30_000;
            let miss = 20_000 + (i % 4) * 10_000;
            let hit = 200_000 + ((i * 3) % 5) * 80_000;
            let comp = 5_000 + (i % 3) * 3_000;
            let prompt = miss + hit;
            let cr = (miss as f64 * 0.22 + hit as f64 * 0.022 + comp as f64 * 0.88) / 1_000_000.0
                * 10.0; // wait: let's scale cleanly so composite ~ 0.22? Let's compute directly:
            // 让 in=0.22*10=2.2? 不如直接用 exact 率：in=2.2, hit=0.11, out=4.4 => composite = 2.2*0.0495 + 0.11*0.9405 + 4.4*0.01 = 0.256355
            // 更简单直观：in=0.22, hit=0.22, out=0.22 => composite 严格 = 0.22！
            let _ = cr;
            let cr_exact = (miss as f64 * 0.22 + hit as f64 * 0.22 + comp as f64 * 0.22) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-flash","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // mid 模型 8 条，率 = 1.30 (标称 x0.50，实测 1.30 / 2.0 = 0.65 -> +30%)，且集中在另一簇（间隔 20s -> 7*20=140s）
        for i in 0..8_i64 {
            let rid = format!("m-{i}");
            let ts = now_ms - 500_000 + i * 20_000;
            let miss = 30_000 + (i % 3) * 15_000;
            let hit = 150_000 + ((i * 2) % 4) * 60_000;
            let comp = 8_000 + (i % 2) * 4_000;
            let prompt = miss + hit;
            let cr_exact = (miss as f64 * 1.30 + hit as f64 * 1.30 + comp as f64 * 1.30) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-mid","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // pro 模型 8 条，率 = 2.00 (标称 x1.00 -> k_i = 2.00)，落在第三簇（间隔 20s -> 7*20=140s）
        for i in 0..8_i64 {
            let rid = format!("p-{i}");
            let ts = now_ms - 800_000 + i * 20_000;
            let miss = 25_000 + (i % 4) * 12_000;
            let hit = 180_000 + ((i * 2) % 5) * 70_000;
            let comp = 6_000 + (i % 2) * 4_000;
            let prompt = miss + hit;
            let cr_exact = (miss as f64 * 2.00 + hit as f64 * 2.00 + comp as f64 * 2.00) / 1_000_000.0;
            credit_map.insert(rid.clone(), serde_json::json!(cr_exact));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"{}","model":"model-pro","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                ts, rid, prompt, hit, comp
            ));
            jsonl.push('\n');
        }
        // 额外 1 条孤立请求（仅有 1 条的 model-solo，落在当前 +30s）
        let ts_solo = now_ms - 10_000;
        credit_map.insert("solo-1".to_string(), serde_json::json!(0.40));
        jsonl.push_str(&format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-fit","providerData":{{"conversationRequestId":"solo-1","model":"model-solo","rawUsage":{{"prompt_tokens":100000,"prompt_cache_hit_tokens":90000,"completion_tokens":5000}}}}}}"#,
            ts_solo
        ));
        jsonl.push('\n');

        write_file(&root.join("projects").join("ws").join("fit.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"model-flash","name":"Model Flash","vendor":"ds","credits":"x0.11"},
                {"id":"model-mid","name":"Model Mid","vendor":"ant","credits":"x0.50"},
                {"id":"model-pro","name":"Model Pro","vendor":"ant","credits":"x1.00"},
                {"id":"model-solo","name":"Model Solo","vendor":"oai","credits":"x1.00"}
            ]}}}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-fit',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        let mf = s.models.iter().find(|m| m.model == "model-flash").unwrap();
        assert!((mf.composite_per_m.unwrap() - 0.22).abs() < 0.01, "mf={:?}", mf.composite_per_m);
        assert_eq!(mf.fit_samples, 8);
        assert!(mf.r_squared.unwrap() >= 0.99);

        let mm = s.models.iter().find(|m| m.model == "model-mid").unwrap();
        assert!((mm.composite_per_m.unwrap() - 1.30).abs() < 0.02, "mm={:?}", mm.composite_per_m);

        // k_i: flash=0.22/0.11=2.0, pro=2.00/1.00=2.0, mid=1.30/0.50=2.6 => median=2.0
        assert!((s.empirical_base_credits_per_m.unwrap() - 2.0).abs() < 0.02);
        assert!((mm.est_multiplier.unwrap() - 0.65).abs() < 0.02);
        assert!((mm.multiplier_dev_pct.unwrap() - 30.0).abs() < 2.0);

        // active_secs: flash (-1200s..-990s)、pro (-800s..-660s，间隔190s<=300s)、mid (-500s..-360s，间隔160s<=300s) 合并为 840s，solo (-10s，间隔350s>300s) 为 30s => 870s
        assert_eq!(s.active_secs, 870);
        // tier_presets
        assert_eq!(s.tier_presets.len(), 4);
        assert_eq!(s.tier_presets[0].name, "体验版");
        assert!((s.tier_presets[0].credits - 500.0).abs() < 1e-6);
        assert_eq!(s.tier_presets[3].name, "旗舰版");
        assert!((s.tier_presets[3].credits - 50000.0).abs() < 1e-6);
        // daily_model_rates 包含 model-flash（跨零点运行单测时可能分落两天，按总样本数断言）, model-mid, model-solo
        let flash_total: u32 = s
            .daily_model_rates
            .iter()
            .filter(|d| d.model == "model-flash")
            .map(|d| d.sample_count)
            .sum();
        assert_eq!(flash_total, 8);
        assert!(s.daily_model_rates.iter().any(|d| d.model == "model-solo" && d.sample_count == 1 && d.composite_per_m > 0.0));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn skips_wb_empirical_multipliers_when_fewer_than_three_qualified_models() {
        let root = std::env::temp_dir().join(format!("wb_tel_two_mod_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for (prefix, mid, rate, base_ts) in [
            ("a", "model-a", 0.22_f64, now_ms - 900_000),
            ("b", "model-b", 1.80_f64, now_ms - 400_000),
        ] {
            for i in 0..8_i64 {
                let rid = format!("{prefix}-{i}");
                let ts = base_ts + i * 20_000;
                let miss = 20_000 + (i % 4) * 10_000;
                let hit = 150_000 + ((i * 3) % 4) * 60_000;
                let comp = 5_000 + (i % 3) * 3_000;
                let prompt = miss + hit;
                let cr = (miss as f64 + hit as f64 + comp as f64) * rate / 1_000_000.0;
                credit_map.insert(rid.clone(), serde_json::json!(cr));
                jsonl.push_str(&format!(
                    r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-two","providerData":{{"conversationRequestId":"{}","model":"{}","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                    ts, rid, mid, prompt, hit, comp
                ));
                jsonl.push('\n');
            }
        }
        // 非终态活跃请求应将对应 sessionId 标记为 working（即使 sessions 表无 id 列）
        jsonl.push_str(&format!(
            r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-live-req","providerData":{{"conversationRequestId":"req-live","model":"model-a"}}}}"#,
            now_ms - 5_000
        ));
        jsonl.push('\n');

        write_file(&root.join("projects").join("ws").join("two.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"model-a","name":"Model A","vendor":"ds","credits":"x0.11"},
                {"id":"model-b","name":"Model B","vendor":"ant","credits":"x0.50"}
            ]}}}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('completed',?1,?1,0,'model-a')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-two',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(s.empirical_base_credits_per_m.is_none());
        for m in &s.models {
            assert!(m.est_multiplier.is_none(), "model={} est={:?}", m.model, m.est_multiplier);
            assert!(m.multiplier_dev_pct.is_none(), "model={} dev={:?}", m.model, m.multiplier_dev_pct);
        }
        assert!(s.active_session_ids.contains(&"s-live-req".to_string()));
        assert_eq!(
            s.session_states.get("s-live-req").map(String::as_str),
            Some("working")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wb_working_state_respects_db_credits_and_25s_timeout() {
        let root = std::env::temp_dir().join(format!("wb_tel_work_gate_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl = format!(
            "{}\n{}\n{}\n{}\n",
            // 1) DB 已标记 completed，即使 2s 前有非终态 JSONL 也必须空闲
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-db-done","providerData":{{"conversationRequestId":"r-db-done","model":"m1"}}}}"#,
                now_ms - 2_000
            ),
            // 2) 无 DB 行但已在 session_usage.credit_json 扣费，必须空闲
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-billed","providerData":{{"conversationRequestId":"r-billed","model":"m1"}}}}"#,
                now_ms - 2_000
            ),
            // 3) 无 DB 行、未扣费，但已超过 25s（30s 前）-> 必须退出 working
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-stale","providerData":{{"conversationRequestId":"r-stale","model":"m1"}}}}"#,
                now_ms - 30_000
            ),
            // 4) 无 DB 行、未扣费，且在 25s 内（10s 前）-> working
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-fresh","providerData":{{"conversationRequestId":"r-fresh","model":"m1"}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("gate.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s-db-done','completed',?1,?1,0,'m1')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-billed',?1,?2)",
                rusqlite::params![now_ms, r#"{"r-billed":1.25}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(!s.active_session_ids.contains(&"s-db-done".to_string()));
        assert!(!s.active_session_ids.contains(&"s-billed".to_string()));
        assert!(!s.active_session_ids.contains(&"s-stale".to_string()));
        assert_eq!(s.active_session_ids, vec!["s-fresh".to_string()]);
        assert_eq!(
            s.session_states.get("s-fresh").map(String::as_str),
            Some("working")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_db_treasure_fields_and_splits_thought_level_models() {
        let root = std::env::temp_dir().join(format!("wb_tel_treasure_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // sess-high: thought_level = high, custom_title 优先于 title, interrupted = true, automation = true
        // sess-none: thought_level = none -> 不拆分后缀
        // sess-collinear: 6 条固定步长共线样本，验证 fit_mode == "composite_only" 且三项单价为 None
        let mut jsonl = String::new();
        let mut credit_col = serde_json::Map::new();
        for i in 0..6_i64 {
            let rid = format!("r-col-{i}");
            credit_col.insert(rid.clone(), serde_json::json!(1.0));
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-collinear","providerData":{{"conversationRequestId":"{}","model":"claude-sonnet-4","thoughtLevel":"high","rawUsage":{{"prompt_tokens":{},"prompt_cache_hit_tokens":{},"completion_tokens":{}}}}}}}"#,
                now_ms - 60_000 + i * 5_000,
                rid,
                20_000 + (i % 3) * 10_000,
                15_000 + (i % 3) * 5_000,
                500 + (i % 2) * 200
            ));
            jsonl.push('\n');
        }
        jsonl.push_str(&format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"sess-none","providerData":{{"conversationRequestId":"r-none","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000,"prompt_cache_hit_tokens":800,"completion_tokens":100}}}}}}"#,
            now_ms - 5_000
        ));
        jsonl.push('\n');
        write_file(&root.join("projects").join("ws").join("treasure.jsonl"), &jsonl);

        write_file(
            &root.join("storage").join("u").join("scoped").join("c").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[{"id":"claude-sonnet-4","name":"Claude Sonnet 4","vendor":"ant","credits":"x1.00"}]}}}"#,
        );

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (
                    id TEXT PRIMARY KEY,
                    status TEXT,
                    last_activity_at INTEGER,
                    updated_at INTEGER,
                    deleted_at INTEGER,
                    model TEXT,
                    title TEXT,
                    custom_title TEXT,
                    cwd TEXT,
                    context_window INTEGER,
                    thought_level TEXT,
                    is_background_automation INTEGER
                 );
                 CREATE TABLE session_usage (
                    session_id TEXT PRIMARY KEY,
                    updated_at INTEGER,
                    credit_json TEXT,
                    used INTEGER,
                    size INTEGER
                 );
                 CREATE TABLE session_turn_interruptions (
                    id INTEGER PRIMARY KEY,
                    session_id TEXT
                 );",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-collinear','completed',?1,?1,0,'claude-sonnet-4','旧标题','自定义置顶标题','D:\\\\AI\\\\plugin\\\\my_proj',200000,'high',1)",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('sess-none','completed',?1,?1,0,'claude-sonnet-4','默认思考会话','','D:\\\\AI\\\\plugin\\\\other_proj',128000,'none',0)",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-collinear',?1,?2,45000,200000)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_col).to_string()],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('sess-none',?1,?2,12000,0)",
                rusqlite::params![now_ms, r#"{"r-none":0.5}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id) VALUES ('sess-collinear')",
                [],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let mut s = tel.summary();

        let pricing = crate::pricing::PricingCache {
            prices: vec![crate::pricing::ModelPriceEntry {
                model_key: "claude-sonnet-4".to_string(),
                display_name: "Claude Sonnet 4".to_string(),
                pool: "ag_cg".to_string(),
                input_per_m: 3.0,
                cache_read_per_m: 0.3,
                output_per_m: 15.0,
                max_input_tokens: None,
            }],
            ..Default::default()
        };
        apply_pricing(&mut s, &pricing);

        // thought_level 拆分：claude-sonnet-4::high 与 claude-sonnet-4 各自独立统计，且均能匹配公开单价与标称倍率
        let m_high = s.models.iter().find(|m| m.model == "claude-sonnet-4::high").unwrap();
        assert_eq!(m_high.display_name, "Claude Sonnet 4 (high)");
        assert_eq!(m_high.nominal_multiplier, Some(1.0));
        assert_eq!(m_high.requests, 6);
        assert!(m_high.api_equiv_usd > 0.0);
        assert_eq!(m_high.fit_mode, "prior_ratio");
        assert!(m_high.in_per_m.unwrap_or(0.0) > 0.0);
        assert!(m_high.cache_per_m.unwrap_or(-1.0) >= 0.0);
        assert!(m_high.out_per_m.unwrap_or(0.0) > 0.0);
        assert!(m_high.display_r_squared.unwrap_or(0.0) > 0.5);
        assert!(m_high.composite_per_m.is_some());

        let m_none = s.models.iter().find(|m| m.model == "claude-sonnet-4").unwrap();
        assert_eq!(m_none.display_name, "Claude Sonnet 4");
        assert_eq!(m_none.nominal_multiplier, Some(1.0));
        assert_eq!(m_none.requests, 1);
        assert!(m_none.api_equiv_usd > 0.0);

        // session_meta_map 校验：custom_title 优先、used/size、context_window 回退、thought_level、interrupted、is_automation
        let sm_col = s.session_meta_map.get("sess-collinear").unwrap();
        assert_eq!(sm_col.title, "自定义置顶标题");
        assert_eq!(sm_col.workspace_name, "my_proj");
        assert_eq!(sm_col.context_used, 45_000);
        assert_eq!(sm_col.context_limit, 200_000);
        assert_eq!(sm_col.thought_level, "high");
        assert!(!sm_col.interrupted); // 表无时间戳列且已 completed，绝不误标已中断
        assert!(sm_col.is_automation);
        assert_eq!(sm_col.status, "completed");

        let sm_none = s.session_meta_map.get("sess-none").unwrap();
        assert_eq!(sm_none.title, "默认思考会话");
        assert_eq!(sm_none.workspace_name, "other_proj");
        assert_eq!(sm_none.context_used, 12_000);
        assert_eq!(sm_none.context_limit, 128_000); // size=0 时回退至 sessions.context_window
        assert_eq!(sm_none.thought_level, "");
        assert!(!sm_none.interrupted);
        assert!(!sm_none.is_automation);

        // turns.db 中写入的 model_id 也已按 thought_level 拆分
        let db_turns = turn_log::query_unified_turns(&root.join("_data"), None, Some("workbuddy"));
        assert_eq!(db_turns.len(), 7);
        assert_eq!(
            db_turns.iter().filter(|t| t.model_id == "claude-sonnet-4::high").count(),
            6
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wb_interrupted_flag_ignores_recovered_completed_sessions() {
        let root = std::env::temp_dir().join(format!("wb_tel_intr_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s-billed-done","providerData":{{"conversationRequestId":"r-billed-done","model":"m1"}}}}"#,
                now_ms - 5_000
            ),
            format!(
                r#"{{"type":"reasoning","timestamp":{},"sessionId":"s-unbilled-intr","providerData":{{"conversationRequestId":"r-unbilled-intr","model":"m1"}}}}"#,
                now_ms - 40_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("intr.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);
                 CREATE TABLE session_turn_interruptions (id INTEGER PRIMARY KEY, session_id TEXT, created_at INTEGER);",
            )
            .unwrap();
            // 1) 历史上中断过（created_at < last_activity_at），后来恢复并 completed -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-hist-recovered','completed',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-hist-recovered', ?1)",
                [now_ms - 60_000],
            )
            .unwrap();
            // 2) 中断时间戳 >= session.updated_at，但 completed 且最新请求已正常落入 credits -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-billed-done','completed',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-billed-done', ?1)",
                [now_ms - 5_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-billed-done',?1,?2)",
                rusqlite::params![now_ms - 4_000, r#"{"r-billed-done":0.8}"#],
            )
            .unwrap();
            // 3) 中断时间戳 >= session.updated_at，completed 但最新请求未落入 credits -> true
            con.execute(
                "INSERT INTO sessions VALUES ('s-unbilled-intr','completed',?1,?1,0,'m1')",
                [now_ms - 30_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-unbilled-intr', ?1)",
                [now_ms - 20_000],
            )
            .unwrap();
            // 4) 非 working 且非 completed -> true
            con.execute(
                "INSERT INTO sessions VALUES ('s-status-intr','interrupted',?1,?1,0,'m1')",
                [now_ms - 10_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-status-intr', ?1)",
                [now_ms - 50_000],
            )
            .unwrap();
            // 5) 正在 working -> false
            con.execute(
                "INSERT INTO sessions VALUES ('s-working','working',?1,?1,0,'m1')",
                [now_ms - 2_000],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_turn_interruptions (session_id, created_at) VALUES ('s-working', ?1)",
                [now_ms - 10_000],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        assert!(!s.session_meta_map["s-hist-recovered"].interrupted);
        assert!(!s.session_meta_map["s-billed-done"].interrupted);
        assert!(s.session_meta_map["s-unbilled-intr"].interrupted);
        assert!(s.session_meta_map["s-status-intr"].interrupted);
        assert!(!s.session_meta_map["s-working"].interrupted);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn merges_multiple_product_configs_resolves_aliases_zero_credits_and_caches_summary() {
        let root = std::env::temp_dir().join(format!("wb_tel_cfg_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 旧配置（non-scoped 路径）：包含 hy4 与 hy4-flash-free (credits=0)
        write_file(
            &root.join("storage").join("u1").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"hy4","name":"HY 4","vendor":"tencent","credits":0.5},
                {"id":"hy4-flash-free","name":"HY4 Flash Free","vendor":"tencent","credits":0,"aliases":["hy4-free","tencent/hy4-flash-free"]}
            ]}}}"#,
        );
        // 稍微拉开 mtime，确保新 scoped 文件排在后面合并
        std::thread::sleep(std::time::Duration::from_millis(20));
        // 新配置（scoped 路径）：只包含 deepseek-v4.1-flash（1.5x）和更新后的 hy4（"2x"）
        write_file(
            &root.join("storage").join("u1").join("scoped").join("c1").join("wb-product-config.json"),
            r#"{"product-config-snapshot":{"data":{"models":[
                {"id":"hy4","name":"HY 4 Pro","vendor":"tencent","credits":"2x"},
                {"id":"deepseek-v4.1-flash","modelId":"ds-flash","name":"DeepSeek V4.1 Flash","vendor":"ds","credits":"1.5x"}
            ]}}}"#,
        );

        let jsonl = format!(
            "{}\n{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"HY4","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 30_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"models/hy4-free","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r3","model":"DS-FLASH","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":50,"completion_tokens":20}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("cfg.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'HY4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":2.0,"r2":0.0,"r3":1.5}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s1 = tel.summary();
        // 缓存已填充
        assert!(tel.cached_summary.lock().unwrap().is_some());

        let m_hy4 = s1.models.iter().find(|m| m.model == "HY4").unwrap();
        assert_eq!(m_hy4.display_name, "HY 4 Pro");
        assert_eq!(m_hy4.nominal_multiplier, Some(2.0));

        let m_free = s1.models.iter().find(|m| m.model == "models/hy4-free").unwrap();
        assert_eq!(m_free.display_name, "HY4 Flash Free");
        assert_eq!(m_free.nominal_multiplier, Some(0.0));

        let m_ds = s1.models.iter().find(|m| m.model == "DS-FLASH").unwrap();
        assert_eq!(m_ds.display_name, "DeepSeek V4.1 Flash");
        assert_eq!(m_ds.nominal_multiplier, Some(1.5));

        // 零变化再次 scan()，不失效缓存，且 signature() 直接复用缓存
        tel.scan();
        assert!(tel.cached_summary.lock().unwrap().is_some());
        let sig1 = tel.signature();
        let s2 = tel.summary();
        assert_eq!(s1.total_requests, s2.total_requests);
        assert_eq!(s1.updated_at, s2.updated_at);
        assert_eq!(sig1, WorkbuddyTelemetry::signature_of(&s2));

        // 新增数据后 scan() 失效缓存并反映新请求
        std::thread::sleep(std::time::Duration::from_millis(20));
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "UPDATE session_usage SET credit_json = ?1 WHERE session_id = 's1'",
                [r#"{"r1":2.0,"r2":0.0,"r3":1.5,"r4":3.0}"#],
            )
            .unwrap();
        }
        tel.scan();
        assert!(tel.cached_summary.lock().unwrap().is_none());
        let s3 = tel.summary();
        assert_eq!(s3.total_requests, 4);
        assert_ne!(tel.signature(), sig1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn low_sample_daily_model_rate_uses_real_total_tokens_not_weighted() {
        let root = std::env::temp_dir().join(format!("wb_tel_low_sample_rate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // 当日仅 2 条请求（< 6，无全局拟合），每条 1M 总 token（900k 缓存命中 + 100k 未命中），各扣 1.0 积分
        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"test-low-sample","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":900000,"completion_tokens":0}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"test-low-sample","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":900000,"completion_tokens":0}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("low.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'test-low-sample')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":1.0,"r2":1.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "test-low-sample")
            .expect("daily rate should exist");
        assert_eq!(rate.sample_count, 2);
        assert!(rate.low_sample);
        // 标准 95%/1% 先验口径：1.0 / (0.1*1.0 + 0.9*0.1) = 1/0.19，再映射回 compute_composite_per_m(k, 0.1k, 4k)
        let k_exp = 1.0 / 0.19;
        let expected_comp =
            round4(crate::analytics::compute_composite_per_m(k_exp, k_exp * 0.1, k_exp * 4.0));
        assert!(
            (rate.composite_per_m - expected_comp).abs() < 1e-4,
            "expected {}, got {}",
            expected_comp,
            rate.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn route_tier_separation_and_excluded_from_empirical_multipliers() {
        let root = std::env::temp_dir().join(format!("wb_tel_route_tier_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        for i in 0..8 {
            let rid = format!("rt_{i}");
            let ts = now_ms - 800_000 + (i as i64) * 20_000;
            let miss = 50_000 + (i % 4) * 20_000;
            let hit = 300_000 + ((i * 3) % 5) * 100_000;
            let out = 10_000 + (i % 3) * 5_000;
            let prompt = miss + hit;
            let cr = (miss as f64 * 2.0 + hit as f64 * 0.2 + out as f64 * 8.0) / 1_000_000.0;
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{ts},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","requestModelId":"deep-model","requestModelName":"极致","model":"hy4","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
            ));
            jsonl.push('\n');
            credit_map.insert(rid, serde_json::json!(cr));
        }
        // 再加 3 个普通模型满足 >=3 达标模型基准，确保不会因为模型数不足而返回空 map
        for (prefix, mid, mult, base_ts) in [
            ("a", "model-a", 0.5_f64, now_ms - 600_000),
            ("b", "model-b", 1.0_f64, now_ms - 400_000),
            ("c", "model-c", 2.0_f64, now_ms - 200_000),
        ] {
            for i in 0..8 {
                let rid = format!("{prefix}_{i}");
                let ts = base_ts + (i as i64) * 15_000;
                let miss = 40_000 + (i % 4) * 20_000;
                let hit = 200_000 + ((i * 2) % 5) * 100_000;
                let out = 10_000 + (i % 3) * 5_000;
                let prompt = miss + hit;
                let cr = (miss as f64 * 2.0 * mult + hit as f64 * 0.2 * mult + out as f64 * 8.0 * mult)
                    / 1_000_000.0;
                jsonl.push_str(&format!(
                    r#"{{"type":"acp-terminal-state","timestamp":{ts},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","model":"{mid}","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
                ));
                jsonl.push('\n');
                credit_map.insert(rid, serde_json::json!(cr));
            }
        }
        write_file(&root.join("projects").join("ws").join("rt.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("wb-product-config.json"),
            r#"{"models":[
                {"id":"model-a","name":"Model A","credits":0.5},
                {"id":"model-b","name":"Model B","credits":1.0},
                {"id":"model-c","name":"Model C","credits":2.0},
                {"id":"hy4","name":"Hunyuan 4","credits":1.0}
            ]}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'deep-model')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        assert!(s.models.iter().all(|m| m.model != "hy4"));
        let deep = s
            .models
            .iter()
            .find(|m| m.model == "deep-model")
            .expect("deep-model should exist");
        assert_eq!(deep.display_name, "极致");
        assert_eq!(deep.vendor, "WorkBuddy 路由");
        assert_eq!(deep.nominal_multiplier, Some(1.0));
        assert!(deep.est_multiplier.is_none());
        assert!(deep.multiplier_dev_pct.is_none());
        assert!(s.empirical_base_credits_per_m.is_some());
        assert!(s
            .requests
            .iter()
            .filter(|r| r.model == "deep-model")
            .all(|r| r.routed_model.as_deref() == Some("hy4")));
        assert!(s
            .requests
            .iter()
            .filter(|r| r.model == "model-a")
            .all(|r| r.routed_model.is_none()));

        // 验证路由挡位带 thoughtLevel 时不在数据层分裂成 balanced-model::medium
        let mut tel_tl = WorkbuddyTelemetry::with_root(root.clone());
        let tl_line = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","thoughtLevel":"medium","providerData":{{"conversationRequestId":"rt_bal","requestModelId":"balanced-model","requestModelName":"均衡","model":"hy4","rawUsage":{{"prompt_tokens":100000,"prompt_cache_hit_tokens":50000,"completion_tokens":5000}}}}}}"#,
            now_ms - 5_000
        );
        write_file(&root.join("projects").join("ws").join("rt_bal.jsonl"), &tl_line);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s-bal',?1,?2)",
                rusqlite::params![now_ms, r#"{"rt_bal":0.5}"#],
            )
            .unwrap();
        }
        tel_tl.scan();
        let s_tl = tel_tl.summary();
        assert!(s_tl.models.iter().any(|m| m.model == "balanced-model" && m.display_name == "均衡"));
        assert!(s_tl.models.iter().all(|m| !m.model.starts_with("balanced-model::")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshot_normalized_fit_stays_stable_across_multiplier_change() {
        let root = std::env::temp_dir().join(format!("wb_tel_snap_norm_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        let data_dir = root.join("_data");
        fs::create_dir_all(&data_dir).unwrap();

        let mut jsonl = String::new();
        let mut credit_map = serde_json::Map::new();
        let mut seed_turns: Vec<(String, UnifiedTurn)> = Vec::new();
        for i in 0..10 {
            let mult = if i < 5 { 0.11_f64 } else { 0.03_f64 };
            let rid = format!("sn_{i}");
            let ts_ms = now_ms - 500_000 + (i as i64) * 20_000;
            let miss = 60_000 + (i % 4) * 25_000;
            let hit = 300_000 + ((i * 3) % 5) * 120_000;
            let out = 10_000 + (i % 3) * 8_000;
            let prompt = miss + hit;
            // 基础 1.0x 单价: in=2.0, cr=0.2, out=8.0
            let cr = (miss as f64 * 2.0 + hit as f64 * 0.2 + out as f64 * 8.0) * mult / 1_000_000.0;
            jsonl.push_str(&format!(
                r#"{{"type":"acp-terminal-state","timestamp":{ts_ms},"sessionId":"s1","providerData":{{"conversationRequestId":"{rid}","model":"model-shift","rawUsage":{{"prompt_tokens":{prompt},"prompt_cache_hit_tokens":{hit},"completion_tokens":{out}}}}}}}"#
            ));
            jsonl.push('\n');
            credit_map.insert(rid.clone(), serde_json::json!(cr));
            seed_turns.push((
                rid,
                UnifiedTurn {
                    ts: ts_ms as f64 / 1000.0,
                    source: "workbuddy".to_string(),
                    pool: "workbuddy".to_string(),
                    session_id: "s1".to_string(),
                    session_title: String::new(),
                    workspace_name: String::new(),
                    model_id: "model-shift".to_string(),
                    display_name: "Model Shift".to_string(),
                    input_tokens: miss as u64,
                    cache_read_tokens: hit as u64,
                    output_tokens: out as u64,
                    credits: Some(cr),
                    steps: 1,
                    nominal_multiplier: Some(mult),
                    routed_model: None,
                },
            ));
        }
        turn_log::upsert_wb_turns_with_ids(&data_dir, &seed_turns);

        write_file(&root.join("projects").join("ws").join("snap.jsonl"), &jsonl);
        write_file(
            &root.join("storage").join("wb-product-config.json"),
            r#"{"models":[{"id":"model-shift","name":"Model Shift","credits":0.03}]}"#,
        );
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'model-shift')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, serde_json::Value::Object(credit_map).to_string()],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let ms = s
            .models
            .iter()
            .find(|m| m.model == "model-shift")
            .expect("model-shift should exist");
        assert!(ms.r_squared.unwrap() > 0.95, "r2={:?}", ms.r_squared);
        // 归一化后按最新快照 0.03x 缩回当前尺度
        let expected_base_comp = crate::analytics::compute_composite_per_m(2.0, 0.2, 8.0);
        let expected_scaled = round4(expected_base_comp * 0.03);
        assert!(
            (ms.composite_per_m.unwrap() - expected_scaled).abs() < 1e-3,
            "expected {}, got {:?}",
            expected_scaled,
            ms.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cold_start_one_turn_zero_cache_uses_prior_weighted_composite_without_spike() {
        let root = std::env::temp_dir().join(format!("wb_tel_cold_1turn_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // claude-sonnet-4 内置单价先验: in=3.0, cache=0.3, out=15.0 (归一化 [1.0, 0.1, 5.0])
        // 1 条 0% 缓存冷启动请求：1M miss + 0 hit + 0 out，按标准 1.0x 基准扣 3.0 积分
        // 旧逻辑 sum_cr/total_tok 会给出 3.0 积分/M（对比 95% 缓存下的真实综合单价 ~0.5835 产生 +400% 假尖刺）；
        // 新逻辑 estimate_weighted_composite_per_m 应直接映射回标准 95%/1% 综合维度 (~0.5835)。
        let jsonl = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
            now_ms - 10_000
        );
        write_file(&root.join("projects").join("ws").join("cold.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":3.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "claude-sonnet-4")
            .expect("cold-start daily rate should exist");
        assert_eq!(rate.sample_count, 1);
        assert!(rate.low_sample);
        let expected_comp =
            round4(crate::analytics::compute_composite_per_m(3.0, 0.3, 15.0));
        assert!(
            (rate.composite_per_m - expected_comp).abs() < 1e-4,
            "expected {}, got {}",
            expected_comp,
            rate.composite_per_m
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_daily_usd_per_credit_and_zero_credit_guard() {
        let root = std::env::temp_dir().join(format!("wb_tel_usd_per_cr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        // claude-sonnet-4 内置单价: in=3.0/M, cr=0.3/M, out=15.0/M -> 1M in + 0 cr + 0 out = $3.00, 扣 10 积分 => $0.30/积分
        // hy4-flash-free (免费模型): 0 积分 => usd_per_credit 必须为 None
        let jsonl = format!(
            "{}\n{}\n",
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":1000000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
                now_ms - 20_000
            ),
            format!(
                r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r2","model":"hy4-flash-free","rawUsage":{{"prompt_tokens":500000,"prompt_cache_hit_tokens":0,"completion_tokens":0}}}}}}"#,
                now_ms - 10_000
            ),
        );
        write_file(&root.join("projects").join("ws").join("val.jsonl"), &jsonl);
        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s1','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s1',?1,?2)",
                rusqlite::params![now_ms, r#"{"r1":10.0,"r2":0.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();
        let claude_rate = s
            .daily_model_rates
            .iter()
            .find(|r| r.model == "claude-sonnet-4")
            .expect("claude daily rate");
        assert!((claude_rate.total_credits - 10.0).abs() < 1e-6);
        assert!((claude_rate.api_equiv_usd - 3.0).abs() < 1e-4);
        assert!((claude_rate.usd_per_credit.unwrap() - 0.3).abs() < 1e-4);

        let free_rate = s.daily_model_rates.iter().find(|r| r.model == "hy4-flash-free");
        assert!(free_rate.and_then(|r| r.usd_per_credit).is_none());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_recursive_projects_scan_dedup_and_workspace_fallback() {
        let root = std::env::temp_dir().join(format!("wb_tel_rec_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;

        let older = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":100,"prompt_cache_hit_tokens":0,"completion_tokens":10}}}}}}"#,
            now_ms - 30_000
        );
        let newer = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":200,"prompt_cache_hit_tokens":0,"completion_tokens":20}}}}}}"#,
            now_ms - 20_000
        );
        let backup = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":9999,"prompt_cache_hit_tokens":0,"completion_tokens":99}}}}}}"#,
            now_ms - 10_000
        );
        let hidden = format!(
            r#"{{"type":"acp-terminal-state","timestamp":{},"sessionId":"s1","providerData":{{"conversationRequestId":"r1","model":"claude-sonnet-4","rawUsage":{{"prompt_tokens":8888,"prompt_cache_hit_tokens":0,"completion_tokens":88}}}}}}"#,
            now_ms - 5_000
        );

        write_file(
            &root.join("projects").join("older-ws").join("sess1.jsonl"),
            &format!("{older}\n"),
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_file(
            &root
                .join("projects")
                .join("my-ws")
                .join("nested")
                .join("sess1.jsonl"),
            &format!("{newer}\n"),
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        write_file(
            &root
                .join("projects")
                .join("my-ws")
                .join("backup")
                .join("sess1.jsonl"),
            &format!("{backup}\n"),
        );
        write_file(
            &root.join("projects").join(".hidden").join("sess1.jsonl"),
            &format!("{hidden}\n"),
        );

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();

        let req = tel.requests.get("r1").expect("r1 should be scanned");
        assert_eq!(req.workspace_fallback, "my-ws");
        assert_eq!(req.prompt_tokens, 200);
        assert_eq!(req.completion_tokens, 20);
        assert_eq!(req.steps, 1);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_missing_jsonl_credit_record_model_fallback_and_display() {
        let root =
            std::env::temp_dir().join(format!("wb_tel_missing_detail_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let now_ms = (unix_now_secs() * 1000.0) as i64;
        fs::create_dir_all(&root).unwrap();

        {
            let con = rusqlite::Connection::open(root.join("workbuddy.db")).unwrap();
            con.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, status TEXT, last_activity_at INTEGER, updated_at INTEGER, deleted_at INTEGER, model TEXT);
                 CREATE TABLE session_usage (session_id TEXT PRIMARY KEY, updated_at INTEGER, credit_json TEXT);",
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s_with_model','completed',?1,?1,0,'claude-sonnet-4')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO sessions VALUES ('s_no_model','completed',?1,?1,0,'')",
                [now_ms],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s_with_model',?1,?2)",
                rusqlite::params![now_ms, r#"{"r_sync_model":3.5}"#],
            )
            .unwrap();
            con.execute(
                "INSERT INTO session_usage VALUES ('s_no_model',?1,?2)",
                rusqlite::params![now_ms, r#"{"r_sync_empty":2.0}"#],
            )
            .unwrap();
        }

        let mut tel = WorkbuddyTelemetry::with_root(root.clone());
        tel.scan();
        let s = tel.summary();

        let with_model = s
            .requests
            .iter()
            .find(|r| r.request_id == "r_sync_model")
            .expect("r_sync_model present");
        assert_eq!(with_model.model, "claude-sonnet-4");
        assert!(with_model.missing_detail);
        assert_eq!(with_model.total_tokens, 0);
        assert!((with_model.credits - 3.5).abs() < 1e-6);

        let no_model = s
            .requests
            .iter()
            .find(|r| r.request_id == "r_sync_empty")
            .expect("r_sync_empty present");
        assert_eq!(no_model.model, "unknown");
        assert_eq!(no_model.display_name, "云端同步 (缺明细)");
        assert!(no_model.missing_detail);
        assert_eq!(no_model.total_tokens, 0);
        assert!((no_model.credits - 2.0).abs() < 1e-6);

        let turns = tel.to_unified_turns();
        let t_with_model = turns
            .iter()
            .find(|t| t.session_id == "s_with_model")
            .expect("unified turn with model");
        assert_eq!(t_with_model.model_id, "claude-sonnet-4");
        let t_no_model = turns
            .iter()
            .find(|t| t.session_id == "s_no_model")
            .expect("unified turn without model");
        assert_eq!(t_no_model.model_id, "unknown");
        assert_eq!(t_no_model.display_name, "云端同步 (缺明细)");

        let _ = fs::remove_dir_all(&root);
    }
