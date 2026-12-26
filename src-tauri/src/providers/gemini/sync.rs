//! Gemini 30 天云端会话增量同步引擎（独立可选、单线程慢速、熔断保护、只读会话文件）。
//!
//! 复用了 `providers::google_web` 的 HTTP 客户端、`SAPISIDHASH` 签名、XSSI 解包与 Cookie 读取逻辑，
//! 绝不修改或清空 `gemini_session.json` / `api_session.json`。

use crate::models::UnifiedTurn;
use crate::providers::google_web::{
    build_http_client, compute_sapisidhash_header, now_unix_secs, parse_any_ts, read_cookies_map,
    unwrap_google_response,
};
use crate::turn_log;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

pub const SYNC_WINDOW_DAYS: f64 = 30.0;
pub const RECENT_CONVERSATION_DAYS: f64 = 7.0;
pub const DRIP_DELAY_RECENT_MS: u64 = 4_500;
pub const DRIP_DELAY_OLD_MS: u64 = 8_500;
pub const BACKOFF_429_SECS: f64 = 30.0 * 60.0;
pub const BACKOFF_AUTH_SECS: f64 = 60.0 * 60.0;

const GEMINI_ORIGIN: &str = "https://gemini.google.com";
const GEMINI_APP_URL: &str = "https://gemini.google.com/app";
const GEMINI_BATCH_URL: &str = "https://gemini.google.com/_/BardChatUi/data/batchexecute";
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiWizTokens {
    pub at: String,
    pub bl: String,
    pub f_sid: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeminiConvItem {
    pub conversation_id: String,
    pub title: String,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Default)]
pub struct GeminiSyncState {
    pub syncing: bool,
    pub sync_clean: bool,
    pub last_sync_ts: f64,
    pub backoff_until_ts: f64,
    pub last_error: String,
    pub force_resync: bool,
}

impl GeminiSyncState {
    /// 遇 HTTP 401/403/429 或 `SNlM0e` 缺失时触发熔断：立即中止本轮并设置退避。
    pub fn record_circuit_break(&mut self, status_code: u16, reason: String, now_ts: f64) {
        self.syncing = false;
        self.sync_clean = false;
        self.last_error = reason;
        let wait = if status_code == 429 {
            BACKOFF_429_SECS
        } else {
            BACKOFF_AUTH_SECS
        };
        self.backoff_until_ts = now_ts + wait;
    }

    pub fn is_in_backoff(&self, now_ts: f64) -> bool {
        self.backoff_until_ts > now_ts
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GeminiSyncSummary {
    pub enabled: bool,
    pub syncing: bool,
    pub sync_clean: bool,
    pub synced_conversations: u32,
    pub total_turns: u32,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub last_sync_ts: f64,
    pub backoff_until_ts: f64,
    pub last_error: String,
    pub turns: Vec<UnifiedTurn>,
}

#[derive(Debug, Clone, Default)]
pub struct GeminiSyncPassResult {
    pub new_turns: usize,
    pub synced_convs: usize,
    pub aborted_by_circuit_breaker: bool,
}

/// 纯 Rust 文本 Token 估算（CJK ~1.5 tok/char，ASCII 字母 ~0.28，数字/标点 ~0.45，非空至少 1）。
pub fn estimate_tokens_text(text: &str) -> u64 {
    if text.trim().is_empty() {
        return 0;
    }
    let mut score = 0.0_f64;
    for c in text.chars() {
        if c.is_whitespace() {
            continue;
        }
        if is_cjk_char(c) {
            score += 1.5;
        } else if c.is_ascii_alphabetic() {
            score += 0.28;
        } else {
            score += 0.45;
        }
    }
    (score.round() as u64).max(1)
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

/// 从 Gemini 网页 HTML 的 `WIZ_global_data` 提取 `SNlM0e` (`at`)、`cfb2h` (`bl`)、`FdrFJe` (`f.sid`)。
pub fn extract_wiz_tokens(html: &str) -> Option<GeminiWizTokens> {
    let at = extract_json_string_field(html, "SNlM0e")?;
    if at.trim().is_empty() {
        return None;
    }
    let bl = extract_json_string_field(html, "cfb2h").unwrap_or_default();
    let f_sid = extract_json_string_field(html, "FdrFJe").unwrap_or_default();
    Some(GeminiWizTokens { at, bl, f_sid })
}

fn extract_json_string_field(html: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = html.find(&needle)?;
    let rest = &html[pos + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let chars = after_colon[1..].chars();
    let mut out = String::new();
    let mut escaped = false;
    for ch in chars {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// 计算单线程慢速补录间隔：`<= 7d` 4.5s，`8..=30d` 8.5s。
pub fn drip_delay_ms(conv_updated_at: f64, now_ts: f64) -> u64 {
    if (now_ts - conv_updated_at) <= RECENT_CONVERSATION_DAYS * 86_400.0 {
        DRIP_DELAY_RECENT_MS
    } else {
        DRIP_DELAY_OLD_MS
    }
}

fn extract_wrb_payloads(body: &str, rpc_id: &str) -> Vec<Value> {
    let trees = unwrap_google_response(body);
    let mut out = Vec::new();
    for tree in trees {
        collect_wrb_payloads(&tree, rpc_id, &mut out);
    }
    out
}

fn collect_wrb_payloads(node: &Value, rpc_id: &str, out: &mut Vec<Value>) {
    if let Value::Array(arr) = node {
        if arr.len() >= 3
            && arr[0].as_str() == Some("wrb.fr")
            && arr[1].as_str() == Some(rpc_id)
        {
            out.push(arr[2].clone());
            return;
        }
        for item in arr {
            collect_wrb_payloads(item, rpc_id, out);
        }
    }
}

/// 解析 `MaZiqc` 会话列表，严格过滤为最近 30 天内并按 `updated_at` 倒序排列。
pub fn parse_conversation_list(body: &str, now_ts: f64) -> Vec<GeminiConvItem> {
    let cutoff = now_ts - SYNC_WINDOW_DAYS * 86_400.0;
    let payloads = extract_wrb_payloads(body, "MaZiqc");
    let mut by_id: HashMap<String, GeminiConvItem> = HashMap::new();
    for payload in payloads {
        walk_conv_items(&payload, cutoff, &mut by_id);
    }
    let mut items: Vec<GeminiConvItem> = by_id.into_values().collect();
    items.sort_by(|a, b| {
        b.updated_at
            .partial_cmp(&a.updated_at)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.conversation_id.cmp(&b.conversation_id))
    });
    items
}

fn walk_conv_items(node: &Value, cutoff: f64, out: &mut HashMap<String, GeminiConvItem>) {
    let Value::Array(arr) = node else {
        return;
    };
    if arr.len() >= 2 {
        if let Some(cid) = arr[0].as_str().filter(|s| s.starts_with("c_") && s.len() >= 4) {
            let title = arr
                .get(1)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let ts_opt = arr.iter().skip(2).rev().find_map(find_first_ts);
            if let Some(updated_at) = ts_opt {
                if updated_at >= cutoff {
                    match out.get(cid) {
                        Some(existing) if existing.updated_at >= updated_at => {}
                        _ => {
                            out.insert(
                                cid.to_string(),
                                GeminiConvItem {
                                    conversation_id: cid.to_string(),
                                    title,
                                    updated_at,
                                },
                            );
                        }
                    }
                    return;
                }
            }
        }
    }
    for child in arr {
        walk_conv_items(child, cutoff, out);
    }
}

fn find_first_ts(v: &Value) -> Option<f64> {
    if let Some(ts) = parse_any_ts(v) {
        return Some(ts);
    }
    if let Value::Array(arr) = v {
        for item in arr {
            if let Some(ts) = parse_any_ts(item) {
                return Some(ts);
            }
        }
    }
    None
}

/// 解析 `hNvQHb` 会话详情，产出 `(turn_id, UnifiedTurn)`（`source = "gemini"`, `pool = "gem"`）。
pub fn parse_conversation_turns(
    body: &str,
    conv_id: &str,
    title: &str,
    fallback_ts: f64,
) -> Vec<(String, UnifiedTurn)> {
    let payloads = extract_wrb_payloads(body, "hNvQHb");
    let mut raw_turns: Vec<(String, f64, String, String, String, String)> = Vec::new();
    for payload in payloads {
        walk_turn_entries(&payload, conv_id, fallback_ts, &mut raw_turns);
    }
    raw_turns
        .into_iter()
        .enumerate()
        .map(|(idx, (tid, ts, user_text, model_text, thought_text, model_raw))| {
            let (model_id, display_name) = if is_hex16_model_id(&model_raw) {
                (
                    format!("gemini-web-{model_raw}"),
                    format!("Gemini ({model_raw})"),
                )
            } else if !model_raw.is_empty() {
                (model_raw.clone(), model_raw)
            } else {
                ("gemini-web".to_string(), "Gemini Web".to_string())
            };
            let turn_id = if tid.is_empty() {
                format!("{conv_id}:{idx}")
            } else {
                format!("{conv_id}:{tid}")
            };
            let combined_out = if thought_text.is_empty() {
                model_text
            } else if model_text.is_empty() {
                thought_text
            } else {
                format!("{model_text}\n{thought_text}")
            };
            (
                turn_id,
                UnifiedTurn {
                    ts,
                    source: "gemini".to_string(),
                    pool: "gem".to_string(),
                    session_id: conv_id.to_string(),
                    session_title: title.to_string(),
                    workspace_name: String::new(),
                    model_id,
                    display_name,
                    input_tokens: estimate_tokens_text(&user_text),
                    cache_read_tokens: 0,
                    output_tokens: estimate_tokens_text(&combined_out),
                    credits: None,
                    steps: 1,
                    nominal_multiplier: None,
                    routed_model: None,
                },
            )
        })
        .collect()
}

fn is_hex16_model_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn walk_turn_entries(
    node: &Value,
    conv_id: &str,
    fallback_ts: f64,
    out: &mut Vec<(String, f64, String, String, String, String)>,
) {
    let Value::Array(arr) = node else {
        return;
    };
    // 真实 hNvQHb 轮次结构：
    // arr[0] = ["c_...", "r_..."]
    // arr[2] = [[user_text, ...], 2, null, 1, "<16-hex-model-id>", ...]
    // arr[3] = [[["rc_...", [model_text], ..., thought_at_37], ...]]
    // arr[4] = [secs, nanos]
    if arr.len() >= 4 {
        if let Some(id_pair) = arr[0].as_array() {
            let cid_ok = id_pair
                .first()
                .and_then(|v| v.as_str())
                .map(|s| s.starts_with("c_"))
                .unwrap_or(false);
            let rid_opt = id_pair
                .get(1)
                .and_then(|v| v.as_str())
                .filter(|s| s.starts_with("r_"));
            if cid_ok {
                if let Some(rid) = rid_opt {
                    let user_text = arr
                        .get(2)
                        .and_then(|v| v.as_array())
                        .and_then(|u| u.first())
                        .map(|v| extract_first_long_text(Some(v)))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| extract_first_long_text(arr.get(2)));
                    let model_raw = arr
                        .get(2)
                        .and_then(|v| v.as_array())
                        .and_then(|u| u.get(4))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .or_else(|| {
                            arr.iter().skip(2).find_map(|v| {
                                v.as_str()
                                    .filter(|s| s.to_ascii_lowercase().starts_with("gemini"))
                                    .map(|s| s.to_string())
                            })
                        })
                        .unwrap_or_default();
                    let rc_opt = arr
                        .get(3)
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.first())
                        .and_then(|v| v.as_array());
                    let model_text = rc_opt
                        .map(|rc| extract_first_long_text(rc.get(1)))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| extract_first_long_text(arr.get(3)));
                    let thought_text = rc_opt
                        .and_then(|rc| rc.get(37))
                        .map(collect_all_text_joined)
                        .unwrap_or_default();
                    let ts = arr
                        .get(4)
                        .and_then(find_first_ts)
                        .or_else(|| arr.iter().skip(3).find_map(find_first_ts))
                        .unwrap_or(fallback_ts);
                    if !user_text.is_empty() || !model_text.is_empty() || !thought_text.is_empty() {
                        let _ = conv_id;
                        out.push((
                            rid.to_string(),
                            ts,
                            user_text,
                            model_text,
                            thought_text,
                            model_raw,
                        ));
                        return;
                    }
                }
            }
        }
    }
    // 兼容旧版扁平测试结构：arr[0] 为 "r_..." / "rc_..." 字符串
    if arr.len() >= 4 {
        if let Some(tid) = arr[0]
            .as_str()
            .filter(|s| s.starts_with("r_") || s.starts_with("rc_"))
        {
            let user_text = extract_first_long_text(arr.get(1));
            let model_text = extract_first_long_text(arr.get(2));
            if !user_text.is_empty() || !model_text.is_empty() {
                let ts = arr
                    .iter()
                    .skip(3)
                    .find_map(find_first_ts)
                    .unwrap_or(fallback_ts);
                let model_hint = arr
                    .iter()
                    .skip(3)
                    .find_map(|v| {
                        v.as_str()
                            .filter(|s| s.to_ascii_lowercase().starts_with("gemini"))
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_default();
                let _ = conv_id;
                out.push((
                    tid.to_string(),
                    ts,
                    user_text,
                    model_text,
                    String::new(),
                    model_hint,
                ));
                return;
            }
        }
    }
    for child in arr {
        walk_turn_entries(child, conv_id, fallback_ts, out);
    }
}

fn collect_all_text_joined(val: &Value) -> String {
    let mut parts = Vec::new();
    collect_text_parts(val, &mut parts);
    parts.join("\n")
}

fn collect_text_parts(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_text_parts(item, out);
            }
        }
        _ => {}
    }
}

fn extract_first_long_text(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| {
                let s = extract_first_long_text(Some(v));
                if s.is_empty() {
                    None
                } else {
                    Some(s)
                }
            })
            .next()
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn load_gemini_cookies_readonly(data_dir: &Path) -> Option<HashMap<String, String>> {
    for filename in ["gemini_session.json", "api_session.json"] {
        let path = data_dir.join(filename);
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let cookies = read_cookies_map(val.get("cookies"));
        if !cookies.is_empty() {
            return Some(cookies);
        }
    }
    None
}

fn build_cookie_header(cookies: &HashMap<String, String>) -> String {
    let mut pairs: Vec<String> = cookies
        .iter()
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    pairs.sort();
    pairs.join("; ")
}

async fn fetch_wiz_tokens(
    client: &reqwest::Client,
    cookies: &HashMap<String, String>,
) -> Result<GeminiWizTokens, (u16, String)> {
    let mut req = client
        .get(GEMINI_APP_URL)
        .header("user-agent", DEFAULT_USER_AGENT)
        .header("origin", GEMINI_ORIGIN)
        .header("referer", GEMINI_APP_URL)
        .header("cookie", build_cookie_header(cookies));
    if let Some(auth) = compute_sapisidhash_header(cookies, GEMINI_ORIGIN) {
        req = req.header("authorization", auth);
    }
    let resp = req.send().await.map_err(|e| (0, format!("拉取 Gemini 页面失败: {e}")))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 || status == 429 {
        return Err((status, format!("Gemini 页面 HTTP {status}")));
    }
    if status != 200 {
        return Err((status, format!("Gemini 页面返回 HTTP {status}")));
    }
    let html = resp
        .text()
        .await
        .map_err(|e| (0, format!("读取 Gemini 页面失败: {e}")))?;
    extract_wiz_tokens(&html).ok_or((401, "未能从 Gemini 页面提取 SNlM0e 令牌".to_string()))
}

async fn call_batchexecute(
    client: &reqwest::Client,
    cookies: &HashMap<String, String>,
    wiz: &GeminiWizTokens,
    rpc_id: &str,
    payload_json: &str,
) -> Result<String, (u16, String)> {
    let f_req = serde_json::json!([[[rpc_id, payload_json, Value::Null, "generic"]]]);
    let mut req = client
        .post(GEMINI_BATCH_URL)
        .query(&[
            ("rpcids", rpc_id),
            ("bl", wiz.bl.as_str()),
            ("f.sid", wiz.f_sid.as_str()),
            ("rt", "c"),
        ])
        .header("user-agent", DEFAULT_USER_AGENT)
        .header("origin", GEMINI_ORIGIN)
        .header("referer", GEMINI_APP_URL)
        .header("x-same-domain", "1")
        .header("cookie", build_cookie_header(cookies))
        .form(&[
            ("f.req", f_req.to_string()),
            ("at", wiz.at.clone()),
        ]);
    if let Some(auth) = compute_sapisidhash_header(cookies, GEMINI_ORIGIN) {
        req = req.header("authorization", auth);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| (0, format!("batchexecute({rpc_id}) 请求失败: {e}")))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 || status == 429 {
        return Err((status, format!("batchexecute({rpc_id}) HTTP {status}")));
    }
    if status != 200 {
        return Err((status, format!("batchexecute({rpc_id}) 返回 HTTP {status}")));
    }
    resp.text()
        .await
        .map_err(|e| (0, format!("batchexecute({rpc_id}) 读取失败: {e}")))
}

pub struct GeminiSyncCancelCtx<'a> {
    pub epoch: u64,
    pub epoch_ref: &'a std::sync::atomic::AtomicU64,
    pub cancel: &'a tokio::sync::Notify,
}

impl GeminiSyncCancelCtx<'_> {
    fn is_cancelled(&self) -> bool {
        self.epoch_ref.load(std::sync::atomic::Ordering::SeqCst) != self.epoch
    }
}

/// 单线程慢速执行一次 30 天增量补录（可选逐会话进度回调与即时取消）。
pub async fn sync_once(
    data_dir: &Path,
    state_lock: &std::sync::Mutex<GeminiSyncState>,
    on_progress: Option<&(dyn Fn(&GeminiSyncSummary) + Send + Sync)>,
    on_stage: &impl Fn(&str),
    cancel_ctx: Option<GeminiSyncCancelCtx<'_>>,
) -> GeminiSyncPassResult {
    let now = now_unix_secs();
    let force_resync = {
        let Ok(mut st) = state_lock.lock() else {
            return GeminiSyncPassResult::default();
        };
        if st.syncing || st.is_in_backoff(now) {
            return GeminiSyncPassResult::default();
        }
        st.syncing = true;
        let f = st.force_resync;
        st.force_resync = false;
        f
    };

    on_stage("检查会话登录");
    let Some(cookies) = load_gemini_cookies_readonly(data_dir) else {
        if let Ok(mut st) = state_lock.lock() {
            st.syncing = false;
            st.sync_clean = false;
            st.last_error = "未找到 Gemini 会话 Cookie（请先登录 Gemini）".to_string();
        }
        return GeminiSyncPassResult::default();
    };

    let client = match build_http_client() {
        Ok(c) => c,
        Err(e) => {
            if let Ok(mut st) = state_lock.lock() {
                st.syncing = false;
                st.sync_clean = false;
                st.last_error = e;
            }
            return GeminiSyncPassResult::default();
        }
    };

    on_stage("连接 Gemini");
    let wiz = match fetch_wiz_tokens(&client, &cookies).await {
        Ok(w) => w,
        Err((code, msg)) => {
            if let Ok(mut st) = state_lock.lock() {
                if code == 401 || code == 403 || code == 429 {
                    st.record_circuit_break(code, msg, now);
                } else {
                    st.syncing = false;
                    st.sync_clean = false;
                    st.last_error = msg;
                }
            }
            return GeminiSyncPassResult {
                aborted_by_circuit_breaker: code == 401 || code == 403 || code == 429,
                ..Default::default()
            };
        }
    };

    on_stage("读取会话列表");
    let list_body = match call_batchexecute(&client, &cookies, &wiz, "MaZiqc", "[100,null,[0,null,1]]").await {
        Ok(b) => b,
        Err((code, msg)) => {
            if let Ok(mut st) = state_lock.lock() {
                if code == 401 || code == 403 || code == 429 {
                    st.record_circuit_break(code, msg, now);
                } else {
                    st.syncing = false;
                    st.sync_clean = false;
                    st.last_error = msg;
                }
            }
            return GeminiSyncPassResult {
                aborted_by_circuit_breaker: code == 401 || code == 403 || code == 429,
                ..Default::default()
            };
        }
    };

    on_stage("核对本地明细");
    let convs = parse_conversation_list(&list_body, now);
    let existing = turn_log::load_gemini_sync_states(data_dir);
    let has_legacy_rc = turn_log::has_legacy_gemini_rc_turns(data_dir);
    let ignore_skip = force_resync || has_legacy_rc;
    let pending: Vec<GeminiConvItem> = convs
        .into_iter()
        .filter(|c| {
            if ignore_skip {
                return true;
            }
            match existing.get(&c.conversation_id) {
                Some(&prev_upd) => c.updated_at > prev_upd + 0.5,
                None => true,
            }
        })
        .collect();

    let mut result = GeminiSyncPassResult::default();
    let mut had_error = false;
    let total_pending = pending.len();

    for (idx, conv) in pending.into_iter().enumerate() {
        if cancel_ctx.as_ref().map(|c| c.is_cancelled()).unwrap_or(false) {
            break;
        }
        on_stage(&format!("读取会话 {}/{total_pending}", idx + 1));
        let req_payload = serde_json::json!([conv.conversation_id, 50, Value::Null, 1, [1], [4], Value::Null, 1]);
        let body = match call_batchexecute(&client, &cookies, &wiz, "hNvQHb", &req_payload.to_string()).await {
            Ok(b) => b,
            Err((code, msg)) => {
                had_error = true;
                if code == 401 || code == 403 || code == 429 {
                    if let Ok(mut st) = state_lock.lock() {
                        st.record_circuit_break(code, msg, now_unix_secs());
                    }
                    result.aborted_by_circuit_breaker = true;
                    return result;
                }
                if let Ok(mut st) = state_lock.lock() {
                    st.last_error = msg;
                }
                break;
            }
        };

        if cancel_ctx.as_ref().map(|c| c.is_cancelled()).unwrap_or(false) {
            break;
        }

        let turns = parse_conversation_turns(&body, &conv.conversation_id, &conv.title, conv.updated_at);
        let synced_at = now_unix_secs();
        match turn_log::commit_gemini_conversation_atomic(
            data_dir,
            &conv.conversation_id,
            &conv.title,
            conv.updated_at,
            &turns,
            synced_at,
        ) {
            Ok(n) => {
                result.new_turns += n;
                result.synced_convs += 1;
                if let Some(cb) = on_progress {
                    if let Ok(st_snap) = state_lock.lock().map(|g| g.clone()) {
                        let summary = build_sync_summary(data_dir, true, &st_snap);
                        cb(&summary);
                    }
                }
            }
            Err(e) => {
                had_error = true;
                if let Ok(mut st) = state_lock.lock() {
                    st.last_error = e;
                }
                break;
            }
        }

        if idx + 1 < total_pending {
            on_stage(&format!("已同步 {}/{total_pending}，间歇等待", idx + 1));
            let delay = drip_delay_ms(conv.updated_at, synced_at);
            if let Some(ref c) = cancel_ctx {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    _ = c.cancel.notified() => {
                        break;
                    }
                }
                if c.is_cancelled() {
                    break;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    }

    if let Ok(mut st) = state_lock.lock() {
        st.syncing = false;
        st.last_sync_ts = now_unix_secs();
        st.sync_clean = !had_error;
        if !had_error {
            st.last_error.clear();
        }
    }
    result
}

pub fn build_sync_summary(
    data_dir: &Path,
    enabled: bool,
    state: &GeminiSyncState,
) -> GeminiSyncSummary {
    let (synced_conversations, total_turns, total_input_tokens, total_output_tokens) =
        turn_log::load_gemini_sync_db_stats(data_dir);
    let mut turns = turn_log::query_unified_turns(data_dir, None, Some("gem"));
    // 最新在前，IPC 最多返回 1000 条；统计字段来自全库无截断查询
    turns.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));
    if turns.len() > 1000 {
        turns.truncate(1000);
    }
    GeminiSyncSummary {
        enabled,
        syncing: state.syncing,
        sync_clean: state.sync_clean,
        synced_conversations,
        total_turns,
        total_input_tokens,
        total_output_tokens,
        last_sync_ts: state.last_sync_ts,
        backoff_until_ts: state.backoff_until_ts,
        last_error: state.last_error.clone(),
        turns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_estimate_tokens_cjk_english_code() {
        assert_eq!(estimate_tokens_text(""), 0);
        assert_eq!(estimate_tokens_text("   \n\t "), 0);
        let cjk = estimate_tokens_text("你好世界");
        assert!(cjk >= 5 && cjk <= 7, "cjk tokens unexpected: {cjk}");
        let en = estimate_tokens_text("hello world test");
        assert!(en >= 3 && en <= 6, "english tokens unexpected: {en}");
        let code = estimate_tokens_text("fn main() { println!(\"hi\"); }");
        assert!(code >= 6 && code <= 14, "code tokens unexpected: {code}");
    }

    #[test]
    fn test_extract_wiz_tokens_from_html() {
        let html = r#"
            <script>
              window.WIZ_global_data = {
                "SNlM0e": "AF1_QipTestToken:123456",
                "cfb2h": "boq_assistant-bard-web-server_20261220.01_p0",
                "FdrFJe": "-882341234567890"
              };
            </script>
        "#;
        let wiz = extract_wiz_tokens(html).expect("should extract wiz tokens");
        assert_eq!(wiz.at, "AF1_QipTestToken:123456");
        assert_eq!(wiz.bl, "boq_assistant-bard-web-server_20261220.01_p0");
        assert_eq!(wiz.f_sid, "-882341234567890");

        assert!(extract_wiz_tokens("<html>no tokens here</html>").is_none());
    }

    #[test]
    fn test_parse_conversation_list_30d_cutoff_and_newest_first() {
        let now = 1_760_000_000.0;
        let ts_recent = (now - 2.0 * 86_400.0) as i64;
        let ts_mid = (now - 15.0 * 86_400.0) as i64;
        let ts_old = (now - 45.0 * 86_400.0) as i64;

        let inner = serde_json::json!([
            [
                ["c_mid", "旧一点但30天内", null, null, null, [ts_mid, 0]],
                ["c_recent", "最新对话", null, null, null, [ts_recent, 0]],
                ["c_expired", "超期对话", null, null, null, [ts_old, 0]]
            ]
        ]);
        let body = format!(
            ")]}}'\n\n123\n{}",
            serde_json::json!([["wrb.fr", "MaZiqc", inner.to_string(), null, null, null, "generic"]])
        );
        let list = parse_conversation_list(&body, now);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].conversation_id, "c_recent");
        assert_eq!(list[1].conversation_id, "c_mid");
        assert_eq!(drip_delay_ms(ts_recent as f64, now), DRIP_DELAY_RECENT_MS);
        assert_eq!(drip_delay_ms(ts_mid as f64, now), DRIP_DELAY_OLD_MS);
    }

    #[test]
    fn test_circuit_breaker_sets_backoff_and_marks_dirty() {
        let mut st = GeminiSyncState {
            syncing: true,
            sync_clean: true,
            ..Default::default()
        };
        let now = 1_760_000_000.0;
        st.record_circuit_break(429, "HTTP 429".to_string(), now);
        assert!(!st.syncing);
        assert!(!st.sync_clean);
        assert!(st.is_in_backoff(now + 10.0));
        assert!((st.backoff_until_ts - (now + BACKOFF_429_SECS)).abs() < 1e-6);

        st.record_circuit_break(401, "HTTP 401".to_string(), now);
        assert!(!st.sync_clean);
        assert!((st.backoff_until_ts - (now + BACKOFF_AUTH_SECS)).abs() < 1e-6);
    }

    #[test]
    fn test_parse_real_hnvqhb_turn_with_hex_model_and_thought() {
        let mut rc = vec![Value::Null; 38];
        rc[0] = Value::String("rc_9258be5c5e717b7b".to_string());
        rc[1] = serde_json::json!(["这里是正式回答内容。"]);
        rc[37] = Value::String("这是隐藏思考过程，需要一并计入输出估算。".to_string());

        let turn_no_thought = serde_json::json!([
            ["c_ed4db97e85e4ce59", "r_0000000000000001"],
            ["c_ed4db97e85e4ce59", "r_prev", "rc_prev"],
            [["请总结今天的工作", null], 2, null, 1, "e6fa609c3fa255c0"],
            [[["rc_1111111111111111", ["这里是正式回答内容。"]]]],
            [1798207700, 100000000]
        ]);
        let turn_with_thought = serde_json::json!([
            ["c_ed4db97e85e4ce59", "r_534d10376d7f618b"],
            ["c_ed4db97e85e4ce59", "r_b0c8462582120689", "rc_15f9224eaaec8f18"],
            [["请总结今天的工作", null], 2, null, 1, "e6fa609c3fa255c0"],
            [[rc]],
            [1798207706, 281031000]
        ]);
        let inner = serde_json::json!([[turn_no_thought, turn_with_thought]]);
        let body = format!(
            ")]}}'\n\n123\n{}",
            serde_json::json!([["wrb.fr", "hNvQHb", inner.to_string(), null, null, null, "generic"]])
        );
        let parsed = parse_conversation_turns(&body, "c_ed4db97e85e4ce59", "测试", 1.0);
        assert_eq!(parsed.len(), 2);

        let (tid0, t0) = &parsed[0];
        let (tid1, t1) = &parsed[1];
        assert_eq!(tid0, "c_ed4db97e85e4ce59:r_0000000000000001");
        assert_eq!(tid1, "c_ed4db97e85e4ce59:r_534d10376d7f618b");
        assert_eq!(t1.model_id, "gemini-web-e6fa609c3fa255c0");
        assert_eq!(t1.display_name, "Gemini (e6fa609c3fa255c0)");
        assert!((t1.ts - 1798207706.281031).abs() < 1e-4);
        assert!(t1.output_tokens > t0.output_tokens, "rc[37] thought must increase output_tokens");
    }
}
