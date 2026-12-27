use crate::cdp;
use crate::config::{
    atomic_write_json, AgyCache, AppConfig, ChannelStates, QuotaCache, QuotaSnapshot, SourceView,
    StudioCache,
};
use crate::scheduler::{TARGET_AGY, TARGET_CODEX, TARGET_GEM, TARGET_STUDIO};
use super::{cli, codex};
use chrono::{DateTime, Datelike, Local, NaiveDateTime, Utc};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE, SET_COOKIE};
use reqwest::{Client, Method};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("build reqwest client failed: {e}"))
}

#[derive(Debug, Clone)]
pub struct GeminiExtract {
    pub current_pct: f64,
    pub current_raw_pct: f64,
    pub current_exhausted: bool,
    pub current_reset: String,
    pub current_reset_ts: Option<f64>,
    pub current_remaining: String,
    pub weekly_pct: f64,
    pub weekly_raw_pct: f64,
    pub weekly_exhausted: bool,
    pub weekly_reset: String,
    pub weekly_reset_ts: Option<f64>,
    pub weekly_remaining: String,
    pub elapsed: f64,
    pub plan: Option<String>,
    pub gemini_models: Option<Value>,
}

#[derive(Debug)]
enum AttemptOutcome<T> {
    Ok(T),
    NoSession,
    AuthFailed(String),
    RateLimited(String),
    Failed(String),
}

pub fn strip_xssi_prefix(body: &str) -> &str {
    let text = body.trim_start();
    if text.starts_with(")]}'") {
        text.split_once('\n').map(|(_, rest)| rest).unwrap_or("")
    } else {
        text
    }
}

pub fn deep_unwrap(val: Value) -> Value {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if (trimmed.starts_with('[') && trimmed.ends_with(']'))
                || (trimmed.starts_with('{') && trimmed.ends_with('}'))
            {
                if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                    return deep_unwrap(parsed);
                }
            }
            Value::String(s)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(deep_unwrap).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, deep_unwrap(v)))
                .collect(),
        ),
        other => other,
    }
}

pub fn unwrap_google_response(body: &str) -> Vec<Value> {
    if body.is_empty() {
        return Vec::new();
    }
    let text = strip_xssi_prefix(body);
    if let Ok(val) = serde_json::from_str::<Value>(text) {
        return vec![deep_unwrap(val)];
    }
    let mut parsed = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if s.starts_with('[') || s.starts_with('{') {
            if let Ok(val) = serde_json::from_str::<Value>(s) {
                parsed.push(deep_unwrap(val));
            }
        }
    }
    parsed
}

pub fn parse_any_ts(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => {
            let v = n.as_f64()?;
            if v > 1.6e12 && v < 2.2e12 {
                Some(v / 1000.0)
            } else if v > 1.6e9 && v < 2.2e9 {
                Some(v)
            } else {
                None
            }
        }
        Value::String(s) => {
            let s = s.trim();
            if (s.len() == 10 || s.len() == 13) && s.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(v) = s.parse::<f64>() {
                    return Some(if v > 1e11 { v / 1000.0 } else { v });
                }
            }
            if s.contains('T') && s.len() >= 19 {
                if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                    return Some(
                        dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1e9),
                    );
                }
                if let Ok(naive) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                    .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S"))
                {
                    if let Some(dt) = naive.and_local_timezone(Local).earliest() {
                        return Some(
                            dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64 / 1e9),
                        );
                    }
                }
            }
            None
        }
        Value::Array(arr) if (1..=2).contains(&arr.len()) => {
            let sec_raw = arr[0].as_f64()?;
            if !(1.6e9 < sec_raw && sec_raw < 2.2e9) {
                return None;
            }
            if arr.len() == 1 || arr[1].is_null() {
                return Some(sec_raw);
            }
            let nanos = arr[1].as_i64()?;
            if (0..1_000_000_000).contains(&nanos) {
                Some(sec_raw + (nanos as f64) / 1e9)
            } else {
                None
            }
        }
        Value::Object(map) if map.contains_key("seconds") => {
            let sec = parse_any_ts(map.get("seconds")?)?;
            if let Some(nanos) = map.get("nanos").and_then(|v| v.as_i64()) {
                if (0..1_000_000_000).contains(&nanos) {
                    return Some(sec + (nanos as f64) / 1e9);
                }
            }
            Some(sec)
        }
        _ => None,
    }
}

pub fn format_reset_ts(ts_sec: f64, is_weekly: bool) -> String {
    let secs = ts_sec.floor() as i64;
    let Some(utc_dt) = DateTime::<Utc>::from_timestamp(secs, 0) else {
        return String::new();
    };
    let dt = utc_dt.with_timezone(&Local);
    let now = Local::now();
    if !is_weekly && dt.date_naive() == now.date_naive() {
        dt.format("%H:%M").to_string()
    } else {
        format!("{}月{}日{}", dt.month(), dt.day(), dt.format("%H:%M"))
    }
}

pub fn format_reset_countdown(ts_opt: Option<f64>, fallback_str: &str) -> String {
    if let Some(ts) = ts_opt {
        if ts > 0.0 {
            let now = now_unix_secs();
            let diff_secs = (ts - now).max(0.0).floor() as i64;
            if diff_secs < 60 {
                return "<1m".to_string();
            }
            let total_mins = diff_secs / 60;
            if total_mins < 60 {
                return format!("{total_mins}m");
            }
            if total_mins < 24 * 60 {
                let h = total_mins / 60;
                let m = total_mins % 60;
                return format!("{h}h {m:02}m");
            }
            let d = total_mins / (24 * 60);
            let h = (total_mins % (24 * 60)) / 60;
            return format!("{d}d {h}h");
        }
    }
    let fb = fallback_str.trim();
    if fb.is_empty() {
        "—".to_string()
    } else {
        fb.to_string()
    }
}

fn get_by_path<'a>(root: &'a Value, path: &[Value]) -> Option<&'a Value> {
    let mut cur = root;
    for step in path {
        if let Some(idx) = step.as_u64() {
            let arr = cur.as_array()?;
            cur = arr.get(idx as usize)?;
        } else if let Some(key) = step.as_str() {
            let obj = cur.as_object()?;
            cur = obj.get(key)?;
        } else {
            return None;
        }
    }
    Some(cur)
}

fn calc_pct_full(
    raw_val: Option<&Value>,
    scale: f64,
    inv: bool,
    rem_credits: &str,
) -> Option<(f64, f64, bool)> {
    let raw = match raw_val? {
        Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    let raw_pct_unclamped = if inv { 100.0 - raw * scale } else { raw * scale };
    if !(-0.01..=100.01).contains(&raw_pct_unclamped) {
        return None;
    }
    let raw_pct = raw_pct_unclamped.clamp(0.0, 100.0);
    let rem_trimmed = rem_credits.trim();
    let exhausted = if !rem_trimmed.is_empty() {
        rem_trimmed == "0"
    } else if inv {
        raw <= 0.0
    } else {
        raw * scale >= 100.0
    };
    let mut pct = (raw_pct * 10.0).round() / 10.0;
    if !exhausted && pct >= 100.0 {
        pct = 99.9;
    }
    if pct == 0.0 {
        pct = 0.0;
    }
    let raw_pct = if raw_pct == 0.0 { 0.0 } else { raw_pct };
    Some((pct, raw_pct, exhausted))
}

fn calc_pct(raw_val: Option<&Value>, scale: f64, inv: bool) -> Option<f64> {
    calc_pct_full(raw_val, scale, inv, "").map(|(p, _, _)| p)
}

fn norm_opt(v: Option<&Value>) -> Option<&Value> {
    match v {
        None | Some(Value::Null) => None,
        Some(other) => Some(other),
    }
}

fn value_eq_opt(got: Option<&Value>, target: Option<&Value>) -> bool {
    match (norm_opt(got), norm_opt(target)) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
                (fa - fb).abs() < 1e-9
            } else {
                a == b
            }
        }
        _ => false,
    }
}

fn value_to_compact_str(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => other.to_string(),
    }
}

pub fn extract_with_fingerprint(body: &str, fp: &Value) -> Option<GeminiExtract> {
    let trees = unwrap_google_response(body);
    if trees.is_empty() {
        return None;
    }
    let root = Value::Array(trees);
    let version = fp.get("version").and_then(|v| v.as_i64()).unwrap_or(1);

    if (version == 2 || version == 3) && fp.get("list_path").and_then(|v| v.as_array()).is_some()
    {
        let list_path = fp.get("list_path")?.as_array()?;
        let val_rel_path = fp.get("val_rel_path")?.as_array()?;
        let scale = fp.get("scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let inv = fp.get("inv").and_then(|v| v.as_bool()).unwrap_or(false);

        let pool_list = get_by_path(&root, list_path)?.as_array()?;
        if pool_list.len() < 2 {
            return None;
        }

        let mut item_cur: Option<&Value> = None;
        let mut item_wk: Option<&Value> = None;

        if let Some(id_rel) = fp.get("id_rel_path").and_then(|v| v.as_array()) {
            if !id_rel.is_empty() {
                let cur_id = fp.get("cur_id");
                let wk_id = fp.get("wk_id");
                for item in pool_list {
                    if calc_pct(get_by_path(item, val_rel_path), scale, inv).is_none() {
                        continue;
                    }
                    let iv = get_by_path(item, id_rel);
                    if item_cur.is_none() && value_eq_opt(iv, cur_id) {
                        item_cur = Some(item);
                    } else if item_wk.is_none() && value_eq_opt(iv, wk_id) {
                        item_wk = Some(item);
                    }
                }
            }
        }

        if item_cur.is_none() && item_wk.is_none() {
            let has_id_rel = fp
                .get("id_rel_path")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !has_id_rel {
                let ci = fp.get("cur_idx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let wi = fp.get("wk_idx").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
                if ci < pool_list.len() && wi < pool_list.len() {
                    item_cur = Some(&pool_list[ci]);
                    item_wk = Some(&pool_list[wi]);
                }
            }
        }

        let item_cur = item_cur?;
        let item_wk = item_wk?;

        let c_rem = value_to_compact_str(item_cur.get("remainingCredits"));
        let w_rem = value_to_compact_str(item_wk.get("remainingCredits"));

        let (c_pct, c_raw, c_exh) =
            calc_pct_full(get_by_path(item_cur, val_rel_path), scale, inv, &c_rem)?;
        let (w_pct, w_raw, w_exh) =
            calc_pct_full(get_by_path(item_wk, val_rel_path), scale, inv, &w_rem)?;

        let mut c_ts: Option<f64> = None;
        let mut w_ts: Option<f64> = None;
        let mut c_rst = String::new();
        let mut w_rst = String::new();

        if let Some(ts_rel) = fp.get("ts_rel_path").and_then(|v| v.as_array()) {
            if !ts_rel.is_empty() {
                c_ts = get_by_path(item_cur, ts_rel).and_then(parse_any_ts);
                w_ts = get_by_path(item_wk, ts_rel).and_then(parse_any_ts);
                if let Some(ts) = c_ts {
                    c_rst = format_reset_ts(ts, false);
                }
                if let Some(ts) = w_ts {
                    w_rst = format_reset_ts(ts, true);
                }
            }
        }

        return Some(GeminiExtract {
            current_pct: c_pct,
            current_raw_pct: c_raw,
            current_exhausted: c_exh,
            current_reset: c_rst,
            current_reset_ts: c_ts,
            current_remaining: c_rem,
            weekly_pct: w_pct,
            weekly_raw_pct: w_raw,
            weekly_exhausted: w_exh,
            weekly_reset: w_rst,
            weekly_reset_ts: w_ts,
            weekly_remaining: w_rem,
            elapsed: 0.0,
            plan: None,
            gemini_models: None,
        });
    }

    // v1 兼容兜底
    let cur_path = fp.get("cur_path")?.as_array()?;
    let wk_path = fp.get("wk_path")?.as_array()?;
    let cur_scale = fp.get("cur_scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let wk_scale = fp.get("wk_scale").and_then(|v| v.as_f64()).unwrap_or(1.0);
    let cur_inv = fp.get("cur_inv").and_then(|v| v.as_bool()).unwrap_or(false);
    let wk_inv = fp.get("wk_inv").and_then(|v| v.as_bool()).unwrap_or(false);

    let (c_pct, c_raw, c_exh) = calc_pct_full(get_by_path(&root, cur_path), cur_scale, cur_inv, "")?;
    let (w_pct, w_raw, w_exh) = calc_pct_full(get_by_path(&root, wk_path), wk_scale, wk_inv, "")?;

    Some(GeminiExtract {
        current_pct: c_pct,
        current_raw_pct: c_raw,
        current_exhausted: c_exh,
        current_reset: String::new(),
        current_reset_ts: None,
        current_remaining: String::new(),
        weekly_pct: w_pct,
        weekly_raw_pct: w_raw,
        weekly_exhausted: w_exh,
        weekly_reset: String::new(),
        weekly_reset_ts: None,
        weekly_remaining: String::new(),
        elapsed: 0.0,
        plan: None,
        gemini_models: None,
    })
}

fn sha1_hex(input: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(40);
    for b in digest {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn compute_sapisidhash_header(cookies: &HashMap<String, String>, origin: &str) -> Option<String> {
    if origin.is_empty() {
        return None;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let sapi = cookies
        .get("SAPISID")
        .or_else(|| cookies.get("__Secure-3PAPISID"))
        .map(|s| s.as_str());
    let sapi1 = cookies
        .get("__Secure-1PAPISID")
        .map(|s| s.as_str())
        .or(sapi);
    let sapi3 = cookies
        .get("__Secure-3PAPISID")
        .map(|s| s.as_str())
        .or(sapi);

    let mut parts = Vec::new();
    if let Some(val) = sapi.filter(|s| !s.is_empty()) {
        let h = sha1_hex(&format!("{ts} {val} {origin}"));
        parts.push(format!("SAPISIDHASH {ts}_{h}"));
    }
    if let Some(val) = sapi1.filter(|s| !s.is_empty()) {
        let h = sha1_hex(&format!("{ts} {val} {origin}"));
        parts.push(format!("SAPISID1PHASH {ts}_{h}"));
    }
    if let Some(val) = sapi3.filter(|s| !s.is_empty()) {
        let h = sha1_hex(&format!("{ts} {val} {origin}"));
        parts.push(format!("SAPISID3PHASH {ts}_{h}"));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn extract_origin_from_url(raw: &str) -> String {
    if let Ok(u) = reqwest::Url::parse(raw) {
        if let Some(host) = u.host_str() {
            return match u.port() {
                Some(port) => format!("{}://{}:{}", u.scheme(), host, port),
                None => format!("{}://{}", u.scheme(), host),
            };
        }
    }
    String::new()
}

pub(crate) fn read_cookies_map(val: Option<&Value>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(obj) = val.and_then(|v| v.as_object()) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), s.to_string());
            }
        }
    }
    out
}

pub(crate) fn merge_set_cookies(headers: &HeaderMap, cookies: &mut HashMap<String, String>) -> bool {
    let mut changed = false;
    for raw_val in headers.get_all(SET_COOKIE) {
        if let Ok(s) = raw_val.to_str() {
            if let Some(first_part) = s.split(';').next() {
                if let Some((name, val)) = first_part.split_once('=') {
                    let k = name.trim().to_string();
                    let v = val.trim().to_string();
                    if !k.is_empty() && cookies.get(&k).map(|x| x != &v).unwrap_or(true) {
                        cookies.insert(k, v);
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

async fn send_with_client_retry(
    client_lock: &Arc<AsyncMutex<Client>>,
    method: &Method,
    url: &str,
    headers: &HeaderMap,
    body: Option<&String>,
) -> Result<(u16, String, HeaderMap), String> {
    for attempt in 0..2 {
        let client = { client_lock.lock().await.clone() };
        let mut req = client.request(method.clone(), url).headers(headers.clone());
        if let Some(b) = body {
            req = req.body(b.clone());
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let resp_headers = resp.headers().clone();
                let text = resp
                    .text()
                    .await
                    .map_err(|e| format!("read response text failed: {e}"))?;
                return Ok((status, text, resp_headers));
            }
            Err(err) => {
                let should_retry =
                    attempt == 0 && (err.is_connect() || err.is_request() || err.is_timeout());
                if should_retry {
                    if let Ok(fresh) = build_http_client() {
                        let mut guard = client_lock.lock().await;
                        *guard = fresh;
                    }
                    continue;
                }
                return Err(format!("http request failed: {err}"));
            }
        }
    }
    Err("http request failed after retry".to_string())
}

pub(crate) async fn exec_saved_req(
    client_lock: &Arc<AsyncMutex<Client>>,
    req_obj: &Value,
    cookies: &mut HashMap<String, String>,
    default_origin: &str,
) -> Result<(u16, String, bool), String> {
    let url = req_obj
        .get("url")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing request url".to_string())?;
    let method_str = req_obj
        .get("method")
        .and_then(|v| v.as_str())
        .unwrap_or("POST")
        .to_ascii_uppercase();
    let method = Method::from_bytes(method_str.as_bytes()).unwrap_or(Method::POST);

    let mut raw_headers: Vec<(String, String)> = Vec::new();
    if let Some(obj) = req_obj.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in obj {
            let low = k.to_ascii_lowercase();
            if k.starts_with(':')
                || low == "content-length"
                || low == "host"
                || low == "accept-encoding"
            {
                continue;
            }
            if low == "cookie" && !cookies.is_empty() {
                continue;
            }
            if let Some(vs) = v.as_str() {
                raw_headers.push((k.clone(), vs.to_string()));
            }
        }
    }

    let has_origin = raw_headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("origin"));
    // 额度查询必须绕过缓存，避免拿到旧静态响应造成“已直连但数值不变”
    raw_headers.retain(|(k, _)| !k.eq_ignore_ascii_case("cache-control"));
    raw_headers.push(("Cache-Control".to_string(), "no-cache".to_string()));
    if !has_origin {
        let ref_val = raw_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
            .map(|(_, v)| v.as_str())
            .unwrap_or("");
        let mut origin = extract_origin_from_url(ref_val);
        if origin.is_empty() && !default_origin.is_empty() {
            origin = default_origin.to_string();
        }
        if !origin.is_empty() {
            raw_headers.push(("Origin".to_string(), origin));
        }
    }

    let origin_val = raw_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| default_origin.to_string());

    if let Some((_, auth_val)) = raw_headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        if auth_val.contains("SAPISID") && !origin_val.is_empty() {
            if let Some(signed) = compute_sapisidhash_header(cookies, &origin_val) {
                *auth_val = signed;
            }
        }
    }

    let mut headers = HeaderMap::new();
    for (k, v) in raw_headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.insert(hn, hv);
        }
    }

    if !cookies.is_empty() {
        let cookie_str = cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
        if let Ok(hv) = HeaderValue::from_str(&cookie_str) {
            headers.insert(COOKIE, hv);
        }
    }

    let post_data = req_obj
        .get("post_data")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let (status, text, resp_headers) =
        send_with_client_retry(client_lock, &method, url, &headers, post_data.as_ref()).await?;
    let cookies_changed = merge_set_cookies(&resp_headers, cookies);
    Ok((status, text, cookies_changed))
}

fn gemini_fp_trusted(fp: &Value, extracted: &GeminiExtract) -> bool {
    let version = fp.get("version").and_then(|v| v.as_i64()).unwrap_or(1);
    let ts_locked = fp
        .get("ts_rel_path")
        .and_then(|v| v.as_array())
        .map(|a| !a.is_empty())
        .unwrap_or(false);
    if version < 3 || !ts_locked {
        // 旧版/无时间戳锁定的指纹可能抓到静态配置 JSON：强制回退一次 CDP 重新校准
        return false;
    }
    let now = now_unix_secs();
    extracted
        .current_reset_ts
        .map(|t| t > now - 300.0)
        .unwrap_or(false)
        || extracted
            .weekly_reset_ts
            .map(|t| t > now - 300.0)
            .unwrap_or(false)
}

async fn try_direct_gemini(
    client_lock: &Arc<AsyncMutex<Client>>,
    data_dir: &Path,
) -> AttemptOutcome<GeminiExtract> {
    let path = data_dir.join("api_session.json");
    let Ok(raw_text) = fs::read_to_string(&path) else {
        return AttemptOutcome::NoSession;
    };
    let Ok(mut sess) = serde_json::from_str::<Value>(&raw_text) else {
        return AttemptOutcome::NoSession;
    };
    let has_url = sess
        .get("url")
        .and_then(|v| v.as_str())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let Some(fp) = sess.get("fingerprint").cloned() else {
        return AttemptOutcome::NoSession;
    };
    if !has_url || !fp.is_object() {
        return AttemptOutcome::NoSession;
    }

    let t0 = Instant::now();
    let mut cookies = read_cookies_map(sess.get("cookies"));
    let (status, body, cookies_changed) =
        match exec_saved_req(client_lock, &sess, &mut cookies, "").await {
            Ok(v) => v,
            Err(e) => return AttemptOutcome::Failed(e),
        };

    if status == 401 || status == 403 {
        return AttemptOutcome::AuthFailed(format!("Gemini HTTP {status}"));
    }
    if status == 429 {
        return AttemptOutcome::RateLimited("Gemini HTTP 429 (限流)".to_string());
    }
    if status != 200 {
        return AttemptOutcome::Failed(format!("Gemini HTTP {status}"));
    }

    let Some(mut extracted) = extract_with_fingerprint(&body, &fp) else {
        return AttemptOutcome::Failed("Gemini 指纹提取失败".to_string());
    };
    if !gemini_fp_trusted(&fp, &extracted) {
        return AttemptOutcome::Failed(
            "Gemini 指纹缺少重置时间锁定，需重新校准".to_string(),
        );
    }
    // 直连只取额度。仅沿用本次网页登录校准时确认的套餐。
    extracted.plan = sess.get("plan").and_then(Value::as_str).map(str::to_owned);
    extracted.elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;

    if cookies_changed {
        if let Some(obj) = sess.as_object_mut() {
            let ck_map = cookies
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            obj.insert("cookies".to_string(), Value::Object(ck_map));
        }
        let _ = atomic_write_json(&path, &sess);
    }

    AttemptOutcome::Ok(extracted)
}

pub fn parse_agy_profile(body: &str) -> String {
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(strip_xssi_prefix(body)) else {
        return String::new();
    };
    if let Some(Value::Array(inner)) = arr.get(1) {
        if let Some(Value::String(s)) = inner.get(1) {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    String::new()
}

struct AgyPoolParsed {
    used_pct: f64,
    raw_used_pct: f64,
    rem_pct: f64,
    rem_frac: f64,
    exhausted: bool,
    reset_ts: Option<f64>,
    reset: String,
}

fn walk_agy_pools(node: &Value, pools: &mut HashMap<String, AgyPoolParsed>) {
    if let Value::Array(arr) = node {
        if arr.len() >= 4 {
            if let (Some(pid), Some(raw_frac)) = (arr[0].as_str(), arr[3].as_f64()) {
                if matches!(
                    pid,
                    "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly"
                ) {
                    let rem_frac = raw_frac.clamp(0.0, 1.0);
                    let exhausted = rem_frac <= 0.0;
                    let rem_pct = (rem_frac * 1000.0).round() / 10.0;
                    let raw_used_pct = ((1.0 - rem_frac) * 100.0).clamp(0.0, 100.0);
                    let mut used_pct = ((1.0 - rem_frac) * 1000.0).round() / 10.0;
                    if !exhausted && used_pct >= 100.0 {
                        used_pct = 99.9;
                    }
                    let ts = arr.get(5).and_then(|v| {
                        if v.is_null() {
                            None
                        } else if let Some(inner) = v.as_array() {
                            inner.first().and_then(parse_any_ts)
                        } else {
                            parse_any_ts(v)
                        }
                    });
                    let is_wk = pid.ends_with("weekly");
                    let reset = ts.map(|t| format_reset_ts(t, is_wk)).unwrap_or_default();
                    pools.insert(
                        pid.to_string(),
                        AgyPoolParsed {
                            used_pct: if used_pct == 0.0 { 0.0 } else { used_pct },
                            raw_used_pct: if raw_used_pct == 0.0 { 0.0 } else { raw_used_pct },
                            rem_pct: if rem_pct == 0.0 { 0.0 } else { rem_pct },
                            rem_frac,
                            exhausted,
                            reset_ts: ts,
                            reset,
                        },
                    );
                    return;
                }
            }
        }
        for child in arr {
            walk_agy_pools(child, pools);
        }
    }
}

pub fn format_agy_diag_line(body: &str) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let data: Value = serde_json::from_str(strip_xssi_prefix(body)).ok()?;
    let mut pools = HashMap::new();
    walk_agy_pools(&data, &mut pools);
    if pools.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for pid in ["gemini-5h", "gemini-weekly", "3p-5h", "3p-weekly"] {
        if let Some(p) = pools.get(pid) {
            parts.push(format!("{pid}={:.6}(exh={})", p.rem_frac, p.exhausted));
        }
    }
    if parts.is_empty() {
        return None;
    }
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    Some(format!("[{ts}] [agy-diag] {}", parts.join(" ")))
}

pub fn append_agy_diag_log(data_dir: &Path, body: &str) {
    let Some(line) = format_agy_diag_line(body) else {
        return;
    };
    let log_path = data_dir.join("cdp_last.log");
    const MAX_LOG_BYTES: u64 = 131_072;
    const KEEP_LOG_BYTES: usize = 65_536;
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() > MAX_LOG_BYTES {
            if let Ok(bytes) = fs::read(&log_path) {
                let start = bytes.len().saturating_sub(KEEP_LOG_BYTES);
                let tail = &bytes[start..];
                let trimmed = if start > 0 {
                    if let Some(pos) = tail.iter().position(|&b| b == b'\n') {
                        &tail[pos + 1..]
                    } else {
                        tail
                    }
                } else {
                    tail
                };
                let _ = fs::write(&log_path, trimmed);
            }
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        use std::io::Write as _;
        let _ = writeln!(f, "{line}");
    }
}

pub fn parse_agy_available_models(body: &str) -> (Vec<Value>, Vec<Value>) {
    if body.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let Ok(Value::Array(root)) = serde_json::from_str::<Value>(strip_xssi_prefix(body)) else {
        return (Vec::new(), Vec::new());
    };
    let Some(Value::Array(arr)) = root.first() else {
        return (Vec::new(), Vec::new());
    };

    let depth_rank = |d: &str| -> u8 {
        match d.to_ascii_lowercase().as_str() {
            "low" | "neon" => 1,
            "medium" | "med" | "carbon" => 2,
            "high" | "argon" => 3,
            "xhigh" => 4,
            _ => 50,
        }
    };

    let mut gem_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut cg_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut gem_order: Vec<String> = Vec::new();
    let mut cg_order: Vec<String> = Vec::new();

    for item in arr {
        let Some(row) = item.as_array() else {
            continue;
        };
        let Some(full_name) = row.get(1).and_then(|v| v.as_str()).map(|s| s.trim()) else {
            continue;
        };
        if full_name.is_empty() {
            continue;
        }
        let (base, depth) = if let Some(open) = full_name.rfind('(') {
            if full_name.ends_with(')') && open > 0 {
                (
                    full_name[..open].trim().to_string(),
                    full_name[open + 1..full_name.len() - 1].trim().to_string(),
                )
            } else {
                (full_name.to_string(), String::new())
            }
        } else {
            (full_name.to_string(), String::new())
        };

        let low_base = base.to_ascii_lowercase();
        let is_gem = low_base.contains("gemini") || low_base.contains("orchestrator");
        let (target_map, target_order) = if is_gem {
            (&mut gem_map, &mut gem_order)
        } else {
            (&mut cg_map, &mut cg_order)
        };
        if !target_map.contains_key(&base) {
            target_map.insert(base.clone(), Vec::new());
            target_order.push(base.clone());
        }
        if !depth.is_empty() {
            let list = target_map.get_mut(&base).unwrap();
            if !list.contains(&depth) {
                list.push(depth);
            }
        }
    }

    let finalize = |order: Vec<String>, mut mp: HashMap<String, Vec<String>>| -> Vec<Value> {
        order
            .into_iter()
            .map(|base| {
                let mut depths = mp.remove(&base).unwrap_or_default();
                depths.sort_by(|a, b| depth_rank(a).cmp(&depth_rank(b)).then_with(|| a.cmp(b)));
                serde_json::json!({ "name": base, "depths": depths })
            })
            .collect()
    };

    (finalize(gem_order, gem_map), finalize(cg_order, cg_map))
}

pub fn parse_agy_quota_summary(body: &str) -> Option<AgyCache> {
    if body.is_empty() {
        return None;
    }
    let data: Value = serde_json::from_str(strip_xssi_prefix(body)).ok()?;
    agy_cache_from_rows(&data)
}

pub(super) fn agy_cache_from_rows(data: &Value) -> Option<AgyCache> {
    let mut pools = HashMap::new();
    walk_agy_pools(data, &mut pools);
    if pools.is_empty() {
        return None;
    }
    let g5 = pools.get("gemini-5h");
    let gw = pools.get("gemini-weekly");
    let c5 = pools.get("3p-5h");
    let cw = pools.get("3p-weekly");

    Some(AgyCache {
        ok: true,
        gem_cur_pct: g5.map(|p| p.used_pct),
        gem_cur_raw_pct: g5.map(|p| p.raw_used_pct),
        gem_cur_rem_pct: g5.map(|p| p.rem_pct),
        gem_cur_exhausted: g5.map(|p| p.exhausted).unwrap_or(false),
        gem_cur_reset: g5.map(|p| p.reset.clone()).unwrap_or_default(),
        gem_cur_reset_ts: g5.and_then(|p| p.reset_ts),
        gem_wk_pct: gw.map(|p| p.used_pct),
        gem_wk_raw_pct: gw.map(|p| p.raw_used_pct),
        gem_wk_rem_pct: gw.map(|p| p.rem_pct),
        gem_wk_exhausted: gw.map(|p| p.exhausted).unwrap_or(false),
        gem_wk_reset: gw.map(|p| p.reset.clone()).unwrap_or_default(),
        gem_wk_reset_ts: gw.and_then(|p| p.reset_ts),
        cg_cur_pct: c5.map(|p| p.used_pct),
        cg_cur_raw_pct: c5.map(|p| p.raw_used_pct),
        cg_cur_rem_pct: c5.map(|p| p.rem_pct),
        cg_cur_exhausted: c5.map(|p| p.exhausted).unwrap_or(false),
        cg_cur_reset: c5.map(|p| p.reset.clone()).unwrap_or_default(),
        cg_cur_reset_ts: c5.and_then(|p| p.reset_ts),
        cg_wk_pct: cw.map(|p| p.used_pct),
        cg_wk_raw_pct: cw.map(|p| p.raw_used_pct),
        cg_wk_rem_pct: cw.map(|p| p.rem_pct),
        cg_wk_exhausted: cw.map(|p| p.exhausted).unwrap_or(false),
        cg_wk_reset: cw.map(|p| p.reset.clone()).unwrap_or_default(),
        cg_wk_reset_ts: cw.and_then(|p| p.reset_ts),
        ..Default::default()
    })
}

async fn try_direct_agy(
    client_lock: &Arc<AsyncMutex<Client>>,
    data_dir: &Path,
    prev_agy: &AgyCache,
) -> AttemptOutcome<AgyCache> {
    let path = data_dir.join("agy_session.json");
    let Ok(raw_text) = fs::read_to_string(&path) else {
        return AttemptOutcome::NoSession;
    };
    let Ok(mut sess) = serde_json::from_str::<Value>(&raw_text) else {
        return AttemptOutcome::NoSession;
    };
    let Some(quota_req) = sess.get("quota_req").cloned().filter(|v| v.is_object()) else {
        return AttemptOutcome::NoSession;
    };

    let t0 = Instant::now();
    let agy_origin = "https://antigravity.google.com";
    let mut cookies = read_cookies_map(sess.get("cookies"));

    let (status, q_body, mut any_cookie_changed) =
        match exec_saved_req(client_lock, &quota_req, &mut cookies, agy_origin).await {
            Ok(v) => v,
            Err(e) => return AttemptOutcome::Failed(e),
        };
    if status == 401 || status == 403 {
        return AttemptOutcome::AuthFailed(format!("Antigravity HTTP {status}"));
    }
    if status == 429 {
        return AttemptOutcome::RateLimited("Antigravity HTTP 429 (限流)".to_string());
    }
    if status != 200 {
        return AttemptOutcome::Failed(format!("Antigravity HTTP {status}"));
    }

    let Some(mut parsed) = parse_agy_quota_summary(&q_body) else {
        return AttemptOutcome::Failed("Antigravity 解析失败".to_string());
    };
    append_agy_diag_log(data_dir, &q_body);

    let mut plan = sess
        .get("plan")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let orig_plan = plan.clone();

    if plan.is_empty() {
        if let Some(profile_req) = sess.get("profile_req").cloned().filter(|v| v.is_object()) {
            if let Ok((st_p, p_body, ck_p)) =
                exec_saved_req(client_lock, &profile_req, &mut cookies, agy_origin).await
            {
                any_cookie_changed |= ck_p;
                if st_p == 200 {
                    let p_name = parse_agy_profile(&p_body);
                    if !p_name.is_empty() {
                        plan = p_name;
                    }
                }
            }
        }
    }

    if any_cookie_changed || plan != orig_plan {
        if let Some(obj) = sess.as_object_mut() {
            let ck_map = cookies
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            obj.insert("cookies".to_string(), Value::Object(ck_map));
            obj.insert("plan".to_string(), Value::String(plan.clone()));
        }
        let _ = atomic_write_json(&path, &sess);
    }

    parsed.elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    parsed.mode = "api".to_string();
    parsed.updated_at = now_unix_secs();
    parsed.plan = plan;
    parsed.gem_models = prev_agy.gem_models.clone();
    parsed.cg_models = prev_agy.cg_models.clone();

    AttemptOutcome::Ok(parsed)
}

fn fmt_num_compact(val_str: &str) -> String {
    let Ok(vf) = val_str.parse::<f64>() else {
        return val_str.to_string();
    };
    let v = vf as i64;
    if v < 0 {
        return "无限制".to_string();
    }
    if v >= 1_000_000 {
        let s = format!("{:.1}", (v as f64) / 1_000_000.0);
        let s = s.trim_end_matches('0').trim_end_matches('.');
        return format!("{s}M");
    }
    if v >= 1_000 {
        let s = format!("{:.1}", (v as f64) / 1_000.0);
        let s = s.trim_end_matches('0').trim_end_matches('.');
        return format!("{s}K");
    }
    v.to_string()
}

fn studio_model_rank(name: &str) -> (u8, u8, i64, u8, String) {
    let low = name.to_ascii_lowercase();
    let is_aux = [
        "tts",
        "embedding",
        "transcribe",
        "translate",
        "audio",
        "robotics",
        "lyria",
        "clip",
    ]
    .iter()
    .any(|k| low.contains(k));
    let is_flagship = [
        "gemini 4",
        "antigravity",
        "deep research",
        "gemma 4",
        "nano banana pro",
        "genie 4",
    ]
    .iter()
    .any(|k| low.contains(k));

    // Extract first version number like 2.5 or 3
    let mut ver = 0.0f64;
    let bytes = low.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut has_dot = false;
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || (!has_dot && bytes[i] == b'.'))
            {
                if bytes[i] == b'.' {
                    has_dot = true;
                }
                i += 1;
            }
            if let Ok(v) = low[start..i].trim_end_matches('.').parse::<f64>() {
                ver = v;
                break;
            }
        } else {
            i += 1;
        }
    }

    let is_pro = ["neon", "carbon", "argon", "hydrogen", "pro", "live"]
        .iter()
        .any(|k| low.contains(k));

    (
        if is_aux { 1 } else { 0 },
        if is_flagship { 0 } else { 1 },
        -((ver * 1000.0).round() as i64),
        if is_pro { 0 } else { 1 },
        low,
    )
}

pub fn parse_studio_rate_limits(
    rate_body: &str,
    tier_body: &str,
    dom_peaks: Option<&Vec<Value>>,
) -> Option<StudioCache> {
    if rate_body.is_empty() {
        return None;
    }
    let root: Value = serde_json::from_str(strip_xssi_prefix(rate_body)).ok()?;
    let rows = root.as_array()?.first()?.as_array()?;

    let mut tier_num: i64 = 1;
    if !tier_body.is_empty() {
        if let Ok(Value::Array(t_raw)) = serde_json::from_str::<Value>(strip_xssi_prefix(tier_body))
        {
            if let Some(n) = t_raw.first().and_then(|v| v.as_i64()) {
                tier_num = n;
            }
        }
    }

    let tier_code: i64 = match tier_num {
        1 => 20,
        2 => 30,
        3 => 40,
        4 => 50,
        _ => 20,
    };
    let tier_label = match tier_num {
        1 => "免费层级".to_string(),
        2 => "付费 Tier 1".to_string(),
        3 => "付费 Tier 2".to_string(),
        4 => "付费 Tier 3".to_string(),
        n => format!("层级 {n}"),
    };

    let mut by_model: HashMap<String, HashMap<String, String>> = HashMap::new();
    for row_val in rows {
        let Some(row) = row_val.as_array() else {
            continue;
        };
        if row.len() < 5 {
            continue;
        }
        if row[1].as_i64() != Some(tier_code) {
            continue;
        }
        let name = row
            .get(7)
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| value_to_compact_str(row.first()));
        let low_name = name.to_ascii_lowercase();
        if matches!(
            low_name.as_str(),
            "default" | "gemini 2" | "gemini 2.5" | "gemini 3 and newer"
        ) {
            continue;
        }
        let metric = match (row[2].as_i64(), row[3].as_i64()) {
            (Some(1), Some(1)) => "RPM",
            (Some(2), Some(1)) => "TPM",
            (Some(1), Some(2)) => "RPD",
            _ => continue,
        };
        let val = row[4]
            .as_array()
            .and_then(|a| a.first())
            .map(|v| value_to_compact_str(Some(v)))
            .filter(|s| !s.is_empty());
        if let Some(v) = val {
            by_model
                .entry(name)
                .or_default()
                .insert(metric.to_string(), v);
        }
    }

    struct AvailItem {
        name: String,
        limit: String,
    }
    let mut avail_all: Vec<AvailItem> = Vec::new();
    let mut locked_all: Vec<AvailItem> = Vec::new();

    for (name, metrics) in &by_model {
        let has_nonzero = metrics
            .values()
            .filter_map(|v| v.parse::<i64>().ok())
            .any(|v| v != 0);
        if has_nonzero {
            let lim_txt = if let Some(rpd) = metrics.get("RPD").filter(|s| s.as_str() != "-1") {
                format!("RPD {}", fmt_num_compact(rpd))
            } else if let Some(tpm) = metrics.get("TPM").filter(|s| s.as_str() != "-1") {
                format!("TPM {}", fmt_num_compact(tpm))
            } else if let Some(rpm) = metrics.get("RPM") {
                format!("RPM {}", fmt_num_compact(rpm))
            } else {
                "可用".to_string()
            };
            avail_all.push(AvailItem {
                name: name.clone(),
                limit: lim_txt,
            });
        } else {
            locked_all.push(AvailItem {
                name: name.clone(),
                limit: "需付费层".to_string(),
            });
        }
    }

    avail_all.sort_by_key(|x| studio_model_rank(&x.name));
    locked_all.sort_by_key(|x| studio_model_rank(&x.name));

    let mut top_usage: Vec<(u8, f64, Value)> = Vec::new();
    if let Some(peaks) = dom_peaks {
        for raw_pk in peaks {
            let Some(obj) = raw_pk.as_object() else {
                continue;
            };
            let mut item = obj.clone();
            let pm = item
                .get("primaryMetric")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    let q_up = item
                        .get("qty")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_ascii_uppercase();
                    if q_up.starts_with("TPM") {
                        "TPM".to_string()
                    } else if q_up.starts_with("RPM") {
                        "RPM".to_string()
                    } else {
                        "RPD".to_string()
                    }
                });
            item.insert("primaryMetric".to_string(), Value::String(pm.clone()));

            let raw_pct = if let Some(p) = item.get("pct").and_then(|v| v.as_f64()) {
                p
            } else if let Some(rp) = item.get("rpdPct").and_then(|v| v.as_f64()) {
                rp
            } else {
                let tpm = item.get("tpmPct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let rpm = item.get("rpmPct").and_then(|v| v.as_f64()).unwrap_or(0.0);
                tpm.max(rpm)
            };
            let is_exh = raw_pct >= 100.0;
            let mut pct = (raw_pct * 10.0).round() / 10.0;
            if !is_exh && pct >= 100.0 {
                pct = 99.9;
            }
            item.insert("pct".to_string(), Value::from(pct));
            item.insert("exhausted".to_string(), Value::Bool(is_exh));

            let rpd_prio = if pm == "RPD" { 0u8 } else { 1u8 };
            top_usage.push((rpd_prio, pct, Value::Object(item)));
        }
    }

    top_usage.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    top_usage.truncate(6);

    let mut peak_metric = "RPD".to_string();
    let mut peak_pct = 0.0f64;
    let mut peak_exhausted = false;
    if let Some((_, pct, first_val)) = top_usage.first() {
        if let Some(pm) = first_val.get("primaryMetric").and_then(|v| v.as_str()) {
            peak_metric = pm.to_string();
        }
        peak_exhausted = first_val
            .get("exhausted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        peak_pct = (*pct * 10.0).round() / 10.0;
        if !peak_exhausted && peak_pct >= 100.0 {
            peak_pct = 99.9;
        }
    }

    let avail_count = avail_all.len();
    let locked_count = locked_all.len();

    Some(StudioCache {
        ok: true,
        tier: tier_label,
        peak_pct: Some(peak_pct),
        peak_exhausted,
        peak_metric,
        top_usage: top_usage.into_iter().map(|(_, _, v)| v).collect(),
        avail_models: avail_all
            .into_iter()
            .take(6)
            .map(|x| serde_json::json!({ "name": x.name, "limit": x.limit }))
            .collect(),
        locked_models: locked_all
            .into_iter()
            .take(5)
            .map(|x| serde_json::json!({ "name": x.name, "limit": x.limit }))
            .collect(),
        avail_count,
        locked_count,
        ..Default::default()
    })
}

async fn try_direct_studio(
    client_lock: &Arc<AsyncMutex<Client>>,
    data_dir: &Path,
) -> AttemptOutcome<StudioCache> {
    let path = data_dir.join("aistudio_session.json");
    let Ok(raw_text) = fs::read_to_string(&path) else {
        return AttemptOutcome::NoSession;
    };
    let Ok(mut sess) = serde_json::from_str::<Value>(&raw_text) else {
        return AttemptOutcome::NoSession;
    };
    let Some(rate_req) = sess.get("rate_req").cloned().filter(|v| v.is_object()) else {
        return AttemptOutcome::NoSession;
    };

    let t0 = Instant::now();
    let st_origin = "https://aistudio.google.com";
    let mut cookies = read_cookies_map(sess.get("cookies"));

    let (status, r_body, mut any_cookie_changed) =
        match exec_saved_req(client_lock, &rate_req, &mut cookies, st_origin).await {
            Ok(v) => v,
            Err(e) => return AttemptOutcome::Failed(e),
        };
    if status == 401 || status == 403 {
        return AttemptOutcome::AuthFailed(format!("AI Studio HTTP {status}"));
    }
    if status == 429 {
        return AttemptOutcome::RateLimited("AI Studio HTTP 429 (限流)".to_string());
    }
    if status != 200 {
        return AttemptOutcome::Failed(format!("AI Studio HTTP {status}"));
    }

    let mut t_body = String::new();
    if let Some(tier_req) = sess.get("tier_req").cloned().filter(|v| v.is_object()) {
        if let Ok((st_t, tb, ck_t)) =
            exec_saved_req(client_lock, &tier_req, &mut cookies, st_origin).await
        {
            any_cookie_changed |= ck_t;
            if st_t == 200 {
                t_body = tb;
            }
        }
    }

    let last_peaks = sess.get("last_peaks").and_then(|v| v.as_array());
    let Some(mut parsed) = parse_studio_rate_limits(&r_body, &t_body, last_peaks) else {
        return AttemptOutcome::Failed("AI Studio 解析失败".to_string());
    };

    if any_cookie_changed {
        if let Some(obj) = sess.as_object_mut() {
            let ck_map = cookies
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            obj.insert("cookies".to_string(), Value::Object(ck_map));
        }
        let _ = atomic_write_json(&path, &sess);
    }

    parsed.elapsed = (t0.elapsed().as_secs_f64() * 100.0).round() / 100.0;
    parsed.mode = "api".to_string();
    parsed.updated_at = now_unix_secs();

    AttemptOutcome::Ok(parsed)
}

fn push_history_point(history: &mut HashMap<String, Vec<[f64; 2]>>, key: &str, val: f64) {
    let now = now_unix_secs();
    let cutoff = now - 604_800.0;
    let entry = history.entry(key.to_string()).or_default();
    entry.retain(|pt| pt[0].is_finite() && pt[1].is_finite() && pt[0] >= cutoff);
    if let Some(last) = entry.last() {
        if (now - last[0]).abs() < 60.0 && (val - last[1]).abs() < 0.05 {
            return;
        }
    }
    entry.push([now, val]);
}

fn norm_sparkline_window(w: &str) -> &'static str {
    crate::config::normalize_sparkline_window(w)
}

fn sparkline_window_secs(w: &str) -> f64 {
    match norm_sparkline_window(w) {
        "weekly" => 604_800.0,
        _ => 18_000.0,
    }
}

fn history_track_for_source<'a>(
    history: &'a HashMap<String, Vec<[f64; 2]>>,
    source_id: &str,
    spark_win: &str,
) -> Option<&'a Vec<[f64; 2]>> {
    let suffix = if spark_win == "weekly" { "weekly" } else { "5h" };
    let track_key = format!("{source_id}_{suffix}");
    if let Some(pts) = history.get(&track_key).filter(|v| !v.is_empty()) {
        return Some(pts);
    }
    if spark_win == "weekly" || source_id == "studio" {
        if let Some(legacy) = history.get(source_id).filter(|v| !v.is_empty()) {
            return Some(legacy);
        }
    }
    None
}

fn downsample_points(pts: Vec<[f64; 2]>, max_pts: usize) -> Vec<[f64; 2]> {
    if pts.len() <= max_pts || max_pts < 2 {
        return pts;
    }
    let last_idx = pts.len() - 1;
    let mut out = Vec::with_capacity(max_pts);
    for i in 0..max_pts {
        let idx = (i * last_idx) / (max_pts - 1);
        out.push(pts[idx]);
    }
    out
}

fn slice_history_window(
    pts: Option<&Vec<[f64; 2]>>,
    window: &str,
    now: f64,
) -> (Vec<[f64; 2]>, String) {
    let norm_win = norm_sparkline_window(window);
    let period_lbl = if norm_win == "weekly" { "Weekly" } else { "5h" };
    let Some(pts) = pts else {
        return (Vec::new(), format!("{period_lbl} —"));
    };
    if pts.is_empty() {
        return (Vec::new(), format!("{period_lbl} —"));
    }
    let start_ts = now - sparkline_window_secs(norm_win);
    let mut out: Vec<[f64; 2]> = pts
        .iter()
        .copied()
        .filter(|pt| pt[0] >= start_ts && pt[0] <= now + 5.0)
        .collect();
    if let Some(prev) = pts.iter().rfind(|pt| pt[0] < start_ts).copied() {
        if start_ts - prev[0] <= 3600.0 && (out.is_empty() || out[0][0] > start_ts + 1.0) {
            out.insert(0, [start_ts, prev[1]]);
        }
    }
    let delta = if out.len() >= 2 {
        let d = out[out.len() - 1][1] - out[0][1];
        if d.abs() < 0.05 {
            format!("{period_lbl} +0.0%")
        } else {
            format!("{period_lbl} {d:+.1}%")
        }
    } else if out.len() == 1 {
        format!("{period_lbl} +0.0%")
    } else {
        format!("{period_lbl} —")
    };
    (downsample_points(out, 96), delta)
}

pub fn seed_history_from_cache(
    cfg: &AppConfig,
    cache: &QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
) {
    let mut non_studio_5h = Vec::new();
    let mut non_studio_wk = Vec::new();
    if cfg.show_codex {
        non_studio_5h.extend(cache.codex.cur);
        non_studio_wk.extend(cache.codex.wk);
    }
    let mut studio_peak = None;

    if cfg.show_gemini {
        if let Some(c) = cache.current_pct {
            if history.get("gem_5h").map(|v| v.is_empty()).unwrap_or(true) {
                push_history_point(history, "gem_5h", c);
            }
            non_studio_5h.push(c);
        }
        if let Some(w) = cache.weekly_pct {
            if history.get("gem_weekly").map(|v| v.is_empty()).unwrap_or(true)
                && history.get("gem").map(|v| v.is_empty()).unwrap_or(true)
            {
                push_history_point(history, "gem_weekly", w);
            }
            non_studio_wk.push(w);
        }
    }
    if cfg.show_ag_gemini {
        if let Some(c) = cache.agy.gem_cur_pct {
            if history.get("ag_gem_5h").map(|v| v.is_empty()).unwrap_or(true) {
                push_history_point(history, "ag_gem_5h", c);
            }
            non_studio_5h.push(c);
        }
        if let Some(w) = cache.agy.gem_wk_pct {
            if history.get("ag_gem_weekly").map(|v| v.is_empty()).unwrap_or(true)
                && history.get("ag_gem").map(|v| v.is_empty()).unwrap_or(true)
            {
                push_history_point(history, "ag_gem_weekly", w);
            }
            non_studio_wk.push(w);
        }
    }
    if cfg.show_ag_cg {
        if let Some(c) = cache.agy.cg_cur_pct {
            if history.get("ag_cg_5h").map(|v| v.is_empty()).unwrap_or(true) {
                push_history_point(history, "ag_cg_5h", c);
            }
            non_studio_5h.push(c);
        }
        if let Some(w) = cache.agy.cg_wk_pct {
            if history.get("ag_cg_weekly").map(|v| v.is_empty()).unwrap_or(true)
                && history.get("ag_cg").map(|v| v.is_empty()).unwrap_or(true)
            {
                push_history_point(history, "ag_cg_weekly", w);
            }
            non_studio_wk.push(w);
        }
    }
    if cfg.show_studio && cache.studio.ok {
        if let Some(p) = cache.studio.peak_pct {
            if history.get("studio_5h").map(|v| v.is_empty()).unwrap_or(true) {
                push_history_point(history, "studio_5h", p);
            }
            if history.get("studio_weekly").map(|v| v.is_empty()).unwrap_or(true) {
                push_history_point(history, "studio_weekly", p);
            }
            studio_peak = Some(p);
        }
    }

    let pk_5h = if !non_studio_5h.is_empty() {
        Some(non_studio_5h.into_iter().fold(0.0f64, f64::max))
    } else {
        studio_peak
    };
    if let Some(pk) = pk_5h {
        if history.get("peak_5h").map(|v| v.is_empty()).unwrap_or(true) {
            push_history_point(history, "peak_5h", pk);
        }
    }
    let pk_wk = if !non_studio_wk.is_empty() {
        Some(non_studio_wk.into_iter().fold(0.0f64, f64::max))
    } else {
        studio_peak
    };
    if let Some(pk) = pk_wk {
        if history.get("peak_weekly").map(|v| v.is_empty()).unwrap_or(true) {
            push_history_point(history, "peak_weekly", pk);
        }
    }
}

pub fn default_channel_states(data_dir: &Path, cache: &QuotaCache) -> ChannelStates {
    let gem_sess = data_dir.join("api_session.json").is_file();
    let agy_sess = data_dir.join("agy_session.json").is_file();
    let st_sess = data_dir.join("aistudio_session.json").is_file();

    let gem_cached = cache.current_pct.is_some() || cache.weekly_pct.is_some();
    let agy_cached = cache.agy.gem_cur_pct.is_some()
        || cache.agy.gem_wk_pct.is_some()
        || cache.agy.cg_cur_pct.is_some()
        || cache.agy.cg_wk_pct.is_some();
    let st_cached = cache.studio.ok && cache.studio.peak_pct.is_some();

    let state_for = |has_sess: bool, has_cached: bool| -> String {
        if has_cached || has_sess {
            "缓存".to_string()
        } else {
            "需登录".to_string()
        }
    };

    ChannelStates {
        gemini: state_for(gem_sess, gem_cached),
        agy: state_for(agy_sess, agy_cached),
        studio: state_for(st_sess, st_cached),
        codex: if cache.codex.has_data() { "缓存" } else { "待检测" }.into(),
        ..Default::default()
    }
}

pub fn sync_source_channel_meta(
    src: &mut SourceView,
    ch_state: &str,
    ch_err: &str,
    live_mode: &str,
    updated_at: f64,
) {
    let is_live = ch_state == "已直连";
    src.status = if is_live {
        "live".to_string()
    } else if ch_state == "需登录" {
        "need_login".to_string()
    } else {
        "cache".to_string()
    };
    src.mode = if is_live {
        if live_mode.trim().is_empty() {
            "api".to_string()
        } else {
            live_mode.to_string()
        }
    } else if src.has_data {
        "cache".to_string()
    } else {
        String::new()
    };
    src.stale = !is_live && src.has_data;
    src.error = if is_live {
        String::new()
    } else {
        ch_err.to_string()
    };
    src.updated_at = updated_at;
}

fn extract_plan_badge(plan_name: &str) -> String {
    let trimmed = plan_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("google ai ") {
        trimmed["google ai ".len()..].trim()
    } else {
        trimmed
    };
    if rest.is_empty() {
        String::new()
    } else {
        rest.to_ascii_uppercase()
    }
}

pub fn build_snapshot(
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &QuotaCache,
    history: &HashMap<String, Vec<[f64; 2]>>,
    status: &str,
    status_label: &str,
    flash_ids: Vec<String>,
    message: String,
    channels: Option<ChannelStates>,
) -> QuotaSnapshot {
    let spark_win = norm_sparkline_window(&cfg.sparkline_window);
    let server_now = now_unix_secs();
    let has_gem_sess = data_dir.join("api_session.json").is_file();
    let has_agy_sess = data_dir.join("agy_session.json").is_file() || (cfg.prefer_agy_cli && cache.agy.mode == "cli");
    let has_studio_sess = data_dir.join("aistudio_session.json").is_file();
    let channels = channels.unwrap_or_else(|| default_channel_states(data_dir, cache));

    let mut sources = Vec::new();

    if cfg.show_gemini {
        let cur = cache.current_pct;
        let wk = cache.weekly_pct;
        let has_data = cur.is_some() || wk.is_some();
        let (hist, last_delta) = slice_history_window(
            history_track_for_source(history, "gem", spark_win),
            spark_win,
            server_now,
        );
        let hint = if has_data {
            extract_plan_badge(cache.gemini_plan.as_deref().unwrap_or_default())
        } else if !has_gem_sess {
            "未配置会话".to_string()
        } else {
            "等待同步".to_string()
        };
        let cur_exh = has_data && cur.is_some() && cache.current_exhausted;
        let wk_exh = has_data && wk.is_some() && cache.weekly_exhausted;
        let mut view = SourceView {
            id: "gem".to_string(),
            name: "Gemini Web".to_string(),
            short: "Gem".to_string(),
            css_var: "--c-gem".to_string(),
            cur,
            cur_exhausted: cur_exh,
            cur_reset: if has_data {
                format_reset_countdown(cache.current_reset_ts, &cache.current_reset)
            } else {
                "—".to_string()
            },
            cur_reset_ts: if has_data { cache.current_reset_ts } else { None },
            wk,
            wk_exhausted: wk_exh,
            wk_reset: if has_data {
                format_reset_countdown(cache.weekly_reset_ts, &cache.weekly_reset)
            } else {
                "—".to_string()
            },
            wk_reset_ts: if has_data { cache.weekly_reset_ts } else { None },
            exhausted: cur_exh || wk_exh,
            has_weekly: true,
            has_data,
            has_session: has_gem_sess,
            status_hint: hint,
            last_delta,
            history: hist,
            ..Default::default()
        };
        sync_source_channel_meta(
            &mut view,
            &channels.gemini,
            &channels.gemini_err,
            &cache.mode,
            cache.updated_at,
        );
        sources.push(view);
    }

    if cfg.show_ag_gemini {
        let cur = cache.agy.gem_cur_pct;
        let wk = cache.agy.gem_wk_pct;
        let has_data = cur.is_some() || wk.is_some();
        let (hist, last_delta) = slice_history_window(
            history_track_for_source(history, "ag_gem", spark_win),
            spark_win,
            server_now,
        );
        let hint = if has_data {
            extract_plan_badge(&cache.agy.plan)
        } else if !has_agy_sess {
            "未配置会话".to_string()
        } else {
            "等待同步".to_string()
        };
        let cur_exh = has_data && cur.is_some() && cache.agy.gem_cur_exhausted;
        let wk_exh = has_data && wk.is_some() && cache.agy.gem_wk_exhausted;
        let mut view = SourceView {
            id: "ag_gem".to_string(),
            name: "Antigravity · Gemini".to_string(),
            short: "AG·G".to_string(),
            css_var: "--c-aggem".to_string(),
            cur,
            cur_exhausted: cur_exh,
            cur_reset: if has_data {
                format_reset_countdown(cache.agy.gem_cur_reset_ts, &cache.agy.gem_cur_reset)
            } else {
                "—".to_string()
            },
            cur_reset_ts: if has_data { cache.agy.gem_cur_reset_ts } else { None },
            wk,
            wk_exhausted: wk_exh,
            wk_reset: if has_data {
                format_reset_countdown(cache.agy.gem_wk_reset_ts, &cache.agy.gem_wk_reset)
            } else {
                "—".to_string()
            },
            wk_reset_ts: if has_data { cache.agy.gem_wk_reset_ts } else { None },
            exhausted: cur_exh || wk_exh,
            has_weekly: true,
            has_data,
            has_session: has_agy_sess,
            status_hint: hint,
            last_delta,
            history: hist,
            ..Default::default()
        };
        sync_source_channel_meta(
            &mut view,
            &channels.agy,
            &channels.agy_err,
            &cache.agy.mode,
            cache.agy.updated_at,
        );
        sources.push(view);
    }

    if cfg.show_ag_cg {
        let cur = cache.agy.cg_cur_pct;
        let wk = cache.agy.cg_wk_pct;
        let has_data = cur.is_some() || wk.is_some();
        let (hist, last_delta) = slice_history_window(
            history_track_for_source(history, "ag_cg", spark_win),
            spark_win,
            server_now,
        );
        let hint = if has_data {
            extract_plan_badge(&cache.agy.plan)
        } else if !has_agy_sess {
            "未配置会话".to_string()
        } else {
            "等待同步".to_string()
        };
        let cur_exh = has_data && cur.is_some() && cache.agy.cg_cur_exhausted;
        let wk_exh = has_data && wk.is_some() && cache.agy.cg_wk_exhausted;
        let mut view = SourceView {
            id: "ag_cg".to_string(),
            name: "Antigravity · Claude".to_string(),
            short: "AG·C".to_string(),
            css_var: "--c-agcg".to_string(),
            cur,
            cur_exhausted: cur_exh,
            cur_reset: if has_data {
                format_reset_countdown(cache.agy.cg_cur_reset_ts, &cache.agy.cg_cur_reset)
            } else {
                "—".to_string()
            },
            cur_reset_ts: if has_data { cache.agy.cg_cur_reset_ts } else { None },
            wk,
            wk_exhausted: wk_exh,
            wk_reset: if has_data {
                format_reset_countdown(cache.agy.cg_wk_reset_ts, &cache.agy.cg_wk_reset)
            } else {
                "—".to_string()
            },
            wk_reset_ts: if has_data { cache.agy.cg_wk_reset_ts } else { None },
            exhausted: cur_exh || wk_exh,
            has_weekly: true,
            has_data,
            has_session: has_agy_sess,
            status_hint: hint,
            last_delta,
            history: hist,
            ..Default::default()
        };
        sync_source_channel_meta(
            &mut view,
            &channels.agy,
            &channels.agy_err,
            &cache.agy.mode,
            cache.agy.updated_at,
        );
        sources.push(view);
    }

    if cfg.show_studio {
        let cur = if cache.studio.ok {
            cache.studio.peak_pct
        } else {
            None
        };
        let has_data = cur.is_some();
        let (hist, last_delta) = slice_history_window(
            history_track_for_source(history, "studio", spark_win),
            spark_win,
            server_now,
        );
        let hint = if has_data {
            if !cache.studio.tier.is_empty() {
                cache.studio.tier.clone()
            } else {
                String::new()
            }
        } else if !has_studio_sess {
            "未配置会话".to_string()
        } else {
            "等待同步".to_string()
        };
        let metric = if cache.studio.peak_metric.is_empty() {
            "Today"
        } else {
            cache.studio.peak_metric.as_str()
        };
        let cur_exh = has_data && cache.studio.peak_exhausted;
        let mut view = SourceView {
            id: "studio".to_string(),
            name: "AI Studio".to_string(),
            short: "Studio".to_string(),
            css_var: "--c-studio".to_string(),
            cur,
            cur_exhausted: cur_exh,
            cur_reset: if has_data {
                metric.to_string()
            } else {
                "—".to_string()
            },
            cur_reset_ts: None,
            wk: None,
            wk_exhausted: false,
            wk_reset: String::new(),
            wk_reset_ts: None,
            exhausted: cur_exh,
            has_weekly: false,
            has_data,
            has_session: has_studio_sess,
            status_hint: hint,
            last_delta,
            history: hist,
            ..Default::default()
        };
        sync_source_channel_meta(
            &mut view,
            &channels.studio,
            &channels.studio_err,
            &cache.studio.mode,
            cache.studio.updated_at,
        );
        sources.push(view);
    }

    if cfg.show_codex {
        let c = &cache.codex;
        let track = match (c.cur, c.wk) {
            (None, Some(_)) => "weekly",
            (Some(_), None) => "5h",
            _ => spark_win,
        };
        let (history, last_delta) = slice_history_window(
            history_track_for_source(history, "codex", track), track, server_now,
        );
        let mut view = SourceView {
            id: "codex".into(),
            name: "Codex".into(),
            short: "Codex".into(),
            css_var: "--c-codex".into(),
            cur: c.cur,
            wk: c.wk,
            cur_label: c.label(false),
            wk_label: c.label(true),
            cur_reset: format_reset_countdown(c.cur_reset_ts, ""),
            wk_reset: format_reset_countdown(c.wk_reset_ts, ""),
            cur_reset_ts: c.cur_reset_ts,
            wk_reset_ts: c.wk_reset_ts,
            cur_exhausted: c.cur == Some(100.0),
            wk_exhausted: c.wk == Some(100.0),
            exhausted: c.cur == Some(100.0) || c.wk == Some(100.0),
            has_weekly: c.wk.is_some(),
            has_data: c.has_data(),
            has_session: channels.codex == "已直连",
            status_hint: if c.has_data() { c.plan.to_uppercase() } else { channels.codex.clone() },
            history,
            last_delta,
            ..Default::default()
        };
        sync_source_channel_meta(&mut view, &channels.codex, &channels.codex_err, "cli", c.updated_at);
        sources.push(view);
    }

    let win_val_for = |s: &SourceView| -> Option<(f64, bool)> {
        if !s.has_data {
            return None;
        }
        if spark_win == "weekly" && s.has_weekly {
            s.wk.map(|v| (v, s.wk_exhausted))
                .or_else(|| s.cur.map(|v| (v, s.cur_exhausted)))
        } else {
            s.cur
                .map(|v| (v, s.cur_exhausted))
                .or_else(|| s.wk.map(|v| (v, s.wk_exhausted)))
        }
    };

    let mut best_src: Option<&SourceView> = None;
    let mut best_val: Option<(f64, bool)> = None;
    for s in sources.iter().filter(|s| s.id != "studio") {
        if let Some((v, exh)) = win_val_for(s) {
            if best_val.map(|(bv, _)| v > bv).unwrap_or(true) {
                best_val = Some((v, exh));
                best_src = Some(s);
            }
        }
    }
    if best_src.is_none() {
        if let Some(s) = sources.iter().find(|s| s.id == "studio") {
            if let Some((v, exh)) = win_val_for(s) {
                best_val = Some((v, exh));
                best_src = Some(s);
            }
        }
    }

    let peak = best_val.map(|(v, _)| v);
    let peak_exhausted = best_val.map(|(_, e)| e).unwrap_or(false);
    let peak_source_id = best_src.map(|s| s.id.clone()).unwrap_or_default();
    let peak_source_short = best_src.map(|s| s.short.clone()).unwrap_or_default();
    let (peak_history, peak_last_delta) = if let Some(s) = best_src {
        (s.history.clone(), s.last_delta.clone())
    } else {
        let pk_key = if spark_win == "weekly" {
            "peak_weekly"
        } else {
            "peak_5h"
        };
        let pts = history
            .get(pk_key)
            .filter(|v| !v.is_empty())
            .or_else(|| history.get("peak"));
        slice_history_window(pts, spark_win, server_now)
    };

    crate::quota_log::forecast::attach_metrics(data_dir,cache,&mut sources,server_now);
    let updated_at = sources.iter().map(|s| s.updated_at).fold(0.0_f64, f64::max);

    QuotaSnapshot {
        status: status.to_string(),
        status_label: status_label.to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        updated_at,
        peak,
        peak_exhausted,
        peak_source_id,
        peak_source_short,
        peak_history,
        peak_last_delta,
        sparkline_window: spark_win.to_string(),
        server_now,
        plan_badge: extract_plan_badge(&cache.plan_name),
        sources,
        flash_ids,
        message,
        channels,
    }
}

fn apply_gem_extract(
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    flash_ids: &mut Vec<String>,
    g: GeminiExtract,
    mode: &str,
) {
    cache.current_pct = Some(g.current_pct);
    cache.current_raw_pct = Some(g.current_raw_pct);
    cache.current_exhausted = g.current_exhausted;
    if !g.current_reset.is_empty() {
        cache.current_reset = g.current_reset;
    }
    if g.current_reset_ts.is_some() {
        cache.current_reset_ts = g.current_reset_ts;
    }
    if !g.current_remaining.is_empty() {
        cache.current_remaining = g.current_remaining;
    }
    cache.weekly_pct = Some(g.weekly_pct);
    cache.weekly_raw_pct = Some(g.weekly_raw_pct);
    cache.weekly_exhausted = g.weekly_exhausted;
    if !g.weekly_reset.is_empty() {
        cache.weekly_reset = g.weekly_reset;
    }
    if g.weekly_reset_ts.is_some() {
        cache.weekly_reset_ts = g.weekly_reset_ts;
    }
    if !g.weekly_remaining.is_empty() {
        cache.weekly_remaining = g.weekly_remaining;
    }
    cache.updated_at = now_unix_secs();
    cache.elapsed = g.elapsed;
    if g.plan.is_some() {
        cache.gemini_plan = g.plan;
    }
    cache.mode = mode.to_string();
    if let Some(gm) = g.gemini_models {
        cache.gemini_models = Some(gm);
        cache.gemini_models_updated_at = cache.updated_at;
    }
    push_history_point(history, "gem_5h", g.current_pct);
    push_history_point(history, "gem_weekly", g.weekly_pct);
    flash_ids.push("gem".to_string());
}

fn apply_agy_cache(
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    flash_ids: &mut Vec<String>,
    a: AgyCache,
) {
    if !a.plan.is_empty() {
        cache.plan_name = a.plan.clone();
    }
    cache.agy = a;
    if cfg.show_ag_gemini {
        if let Some(c) = cache.agy.gem_cur_pct {
            push_history_point(history, "ag_gem_5h", c);
        }
        if let Some(w) = cache.agy.gem_wk_pct {
            push_history_point(history, "ag_gem_weekly", w);
        }
        flash_ids.push("ag_gem".to_string());
    }
    if cfg.show_ag_cg {
        if let Some(c) = cache.agy.cg_cur_pct {
            push_history_point(history, "ag_cg_5h", c);
        }
        if let Some(w) = cache.agy.cg_wk_pct {
            push_history_point(history, "ag_cg_weekly", w);
        }
        flash_ids.push("ag_cg".to_string());
    }
}

fn apply_studio_cache(
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    flash_ids: &mut Vec<String>,
    s: StudioCache,
) {
    cache.studio = s;
    if let Some(p) = cache.studio.peak_pct {
        push_history_point(history, "studio_5h", p);
        push_history_point(history, "studio_weekly", p);
    }
    flash_ids.push("studio".to_string());
}

fn finalize_snapshot(
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    any_ok: bool,
    any_session: bool,
    any_auth_fail: bool,
    errors: Vec<String>,
    flash_ids: Vec<String>,
    channels: ChannelStates,
) -> QuotaSnapshot {
    if any_ok {
        let mut non_studio_5h = Vec::new();
        let mut non_studio_wk = Vec::new();
        if cfg.show_gemini {
            if let Some(c) = cache.current_pct {
                non_studio_5h.push(c);
            }
            if let Some(w) = cache.weekly_pct {
                non_studio_wk.push(w);
            }
        }
        if cfg.show_ag_gemini {
            if let Some(c) = cache.agy.gem_cur_pct {
                non_studio_5h.push(c);
            }
            if let Some(w) = cache.agy.gem_wk_pct {
                non_studio_wk.push(w);
            }
        }
        if cfg.show_ag_cg {
            if let Some(c) = cache.agy.cg_cur_pct {
                non_studio_5h.push(c);
            }
            if let Some(w) = cache.agy.cg_wk_pct {
                non_studio_wk.push(w);
            }
        }
        if cfg.show_codex {
            non_studio_5h.extend(cache.codex.cur);
            non_studio_wk.extend(cache.codex.wk);
        }
        let studio_pk = if cfg.show_studio && cache.studio.ok {
            cache.studio.peak_pct
        } else {
            None
        };
        let pk_5h = if !non_studio_5h.is_empty() {
            Some(non_studio_5h.into_iter().fold(0.0f64, f64::max))
        } else {
            studio_pk
        };
        if let Some(pk) = pk_5h {
            push_history_point(history, "peak_5h", pk);
        }
        let pk_wk = if !non_studio_wk.is_empty() {
            Some(non_studio_wk.into_iter().fold(0.0f64, f64::max))
        } else {
            studio_pk
        };
        if let Some(pk) = pk_wk {
            push_history_point(history, "peak_weekly", pk);
        }
        let _ = crate::config::save_quota_cache(data_dir, cache);
        let _ = crate::config::save_quota_history(data_dir, history);
    }

    let has_any_cached = (cfg.show_gemini && (cache.current_pct.is_some() || cache.weekly_pct.is_some()))
        || (cfg.show_ag_gemini && (cache.agy.gem_cur_pct.is_some() || cache.agy.gem_wk_pct.is_some()))
        || (cfg.show_ag_cg && (cache.agy.cg_cur_pct.is_some() || cache.agy.cg_wk_pct.is_some()))
        || (cfg.show_codex && cache.codex.has_data())
        || (cfg.show_studio && cache.studio.ok && cache.studio.peak_pct.is_some());

    let (status, status_label) = if any_ok {
        ("live", "API LIVE")
    } else if cfg.show_codex && !channels.codex_err.is_empty() && channels.codex != "需登录" && !has_any_cached && !any_auth_fail {
        ("unavailable", "OFFLINE")
    } else if !any_session || any_auth_fail || !has_any_cached {
        ("need_login", "NEED LOGIN")
    } else {
        ("cached", "CACHED")
    };

    let message = if !errors.is_empty() {
        errors.join("; ")
    } else if !any_session {
        format!("未发现会话文件，数据目录: {}", data_dir.display())
    } else {
        String::new()
    };

    build_snapshot(
        data_dir,
        cfg,
        cache,
        history,
        status,
        status_label,
        flash_ids,
        message,
        Some(channels),
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_cdp_batch_result(
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    batch: cdp::CdpBatchResult,
    any_ok: &mut bool,
    any_session: &mut bool,
    any_auth_fail: &mut bool,
    flash_ids: &mut Vec<String>,
    channels: &mut ChannelStates,
    errors: &mut Vec<String>,
    direct_errs: (Option<String>, Option<String>, Option<String>),
) {
    let (gem_direct_err, agy_direct_err, studio_direct_err) = direct_errs;

    if let Some(res) = batch.gemini {
        match res {
            Ok(g) => {
                *any_ok = true;
                *any_session = true;
                channels.gemini = "已直连".to_string();
                channels.gemini_err.clear();
                apply_gem_extract(cache, history, flash_ids, g, "cdp+api");
            }
            Err(e) => {
                if e.starts_with("NEED_LOGIN:") {
                    *any_auth_fail = true;
                    channels.gemini = "需登录".to_string();
                }
                let combined = if let Some(d_err) = gem_direct_err {
                    format!("{d_err} -> {e}")
                } else {
                    e
                };
                channels.gemini_err = combined.clone();
                errors.push(combined);
            }
        }
    }

    if let Some(res) = batch.agy {
        match res {
            Ok(a) => {
                *any_ok = true;
                *any_session = true;
                channels.agy = "已直连".to_string();
                channels.agy_err.clear();
                apply_agy_cache(cfg, cache, history, flash_ids, a);
            }
            Err(e) => {
                if e.starts_with("NEED_LOGIN:") {
                    *any_auth_fail = true;
                    channels.agy = "需登录".to_string();
                }
                let combined = if let Some(d_err) = agy_direct_err {
                    format!("{d_err} -> {e}")
                } else {
                    e
                };
                channels.agy_err = combined.clone();
                errors.push(combined);
            }
        }
    }

    if let Some(res) = batch.studio {
        match res {
            Ok(s) => {
                *any_ok = true;
                *any_session = true;
                channels.studio = "已直连".to_string();
                channels.studio_err.clear();
                apply_studio_cache(cache, history, flash_ids, s);
            }
            Err(e) => {
                if e.starts_with("NEED_LOGIN:") {
                    *any_auth_fail = true;
                    channels.studio = "需登录".to_string();
                }
                let combined = if let Some(d_err) = studio_direct_err {
                    format!("{d_err} -> {e}")
                } else {
                    e
                };
                channels.studio_err = combined.clone();
                errors.push(combined);
            }
        }
    }
}

pub fn snapshot_from_cdp_batch(
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    batch: cdp::CdpBatchResult,
) -> QuotaSnapshot {
    let mut any_ok = false;
    let mut any_auth_fail = false;
    let mut any_session =
        cfg.show_gemini || cfg.show_ag_gemini || cfg.show_ag_cg || cfg.show_studio;
    let mut errors = Vec::new();
    let mut flash_ids = Vec::new();
    let mut channels = default_channel_states(data_dir, cache);

    apply_cdp_batch_result(
        cfg,
        cache,
        history,
        batch,
        &mut any_ok,
        &mut any_session,
        &mut any_auth_fail,
        &mut flash_ids,
        &mut channels,
        &mut errors,
        (None, None, None),
    );

    finalize_snapshot(
        data_dir,
        cfg,
        cache,
        history,
        any_ok,
        any_session,
        any_auth_fail,
        errors,
        flash_ids,
        channels,
    )
}

/// 通用子集刷新引擎：按位掩码只刷新指定来源（直连优先，失败按需回退 CDP）。
fn apply_codex(
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    c: codex::CodexCache,
) {
    let changed = cache.codex.account_tag != c.account_tag;
    for (key, val, old_window, window) in [
        ("codex_5h", c.cur, cache.codex.cur_minutes, c.cur_minutes),
        ("codex_weekly", c.wk, cache.codex.wk_minutes, c.wk_minutes),
    ] {
        if changed || old_window != window || val.is_none() {
            history.remove(key);
        }
        if let Some(v) = val {
            push_history_point(history, key, v);
        }
    }
    cache.codex = c;
}

async fn agy_with_web_fallback(
    cli_result: Option<cli::Query<AgyCache>>,
    web: impl std::future::Future<Output = AttemptOutcome<AgyCache>>,
) -> (AttemptOutcome<AgyCache>, String) {
    match cli_result {
        Some(Ok(a)) => (AttemptOutcome::Ok(a), "官方 CLI · agy usage".into()),
        Some(Err(e)) => (web.await, format!("{e}，已回退到网页同步")),
        None => (web.await, String::new()),
    }
}

// Silent browser recovery needs a reusable login. A rate limit must never start it.
fn route_web_failure<T>(
    result: AttemptOutcome<T>,
    has_profile: bool,
    channel: &mut String,
    channel_err: &mut String,
    errors: &mut Vec<String>,
    auth_failed: &mut bool,
) -> Option<String> {
    let reason = match result {
        AttemptOutcome::RateLimited(msg) => msg,
        AttemptOutcome::AuthFailed(msg) | AttemptOutcome::Failed(msg) if has_profile => {
            return Some(msg);
        }
        AttemptOutcome::AuthFailed(msg) => {
            *auth_failed = true;
            *channel = "需登录".into();
            msg
        }
        AttemptOutcome::Failed(msg) => msg,
        _ => return None,
    };
    channel_err.clone_from(&reason);
    errors.push(reason);
    None
}

fn stage_after_direct<T>(result: &AttemptOutcome<T>) -> &'static str {
    match result {
        AttemptOutcome::Ok(_) => "已查到，等待本批完成",
        AttemptOutcome::RateLimited(_) => "请求受限",
        _ => "等待本批处理",
    }
}

pub async fn refresh_direct_subset(
    client_lock: &Arc<AsyncMutex<Client>>,
    cdp_lock: &Arc<AsyncMutex<()>>,
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    targets: u8,
    progress: crate::sync_progress::Reporter,
) -> QuotaSnapshot {
    let want_gem = (targets & TARGET_GEM != 0) && cfg.show_gemini;
    let want_agy =
        (targets & TARGET_AGY != 0) && (cfg.show_ag_gemini || cfg.show_ag_cg);
    let want_studio = (targets & TARGET_STUDIO != 0) && cfg.show_studio;
    let prev_agy = cache.agy.clone();
    let has_profile = cdp::has_login_cookies(data_dir);

    let want_codex = targets & TARGET_CODEX != 0 && cfg.show_codex;
    let (gem_res, (agy_res, agy_cli_hint), studio_res, codex_res) = tokio::join!(
        async {
            if want_gem {
                progress("gem", "查询网页额度");
                let result = try_direct_gemini(client_lock, data_dir).await;
                progress("gem", stage_after_direct(&result));
                result
            } else {
                AttemptOutcome::NoSession
            }
        },
        async {
            if !want_agy {
                return (AttemptOutcome::NoSession, String::new());
            }
            let cli_result = if cfg.prefer_agy_cli {
                progress("agy", "查询官方 CLI");
                Some(cli::agy(cfg, &prev_agy).await)
            } else {
                None
            };
            let result = agy_with_web_fallback(cli_result, async {
                progress("agy", if cfg.prefer_agy_cli { "回退到网页" } else { "查询网页额度" });
                try_direct_agy(client_lock, data_dir, &prev_agy).await
            }).await;
            progress("agy", stage_after_direct(&result.0));
            result
        },
        async {
            if want_studio {
                progress("studio", "查询 API 额度");
                let result = try_direct_studio(client_lock, data_dir).await;
                progress("studio", stage_after_direct(&result));
                result
            } else {
                AttemptOutcome::NoSession
            }
        },
        async {
            if !want_codex { return None; }
            progress("codex", "启动本机客户端");
            let custom = Some(cfg.codex_cli_path.as_str()).filter(|s| !s.trim().is_empty());
            let result = codex::fetch(custom, progress.clone()).await;
            progress("codex", if result.is_ok() { "已查到，等待本批完成" } else { "等待本批完成" });
            Some(result)
        }
    );

    let mut any_ok = false;
    let mut any_auth_fail = false;
    let mut any_session = false;
    let mut errors = Vec::new();
    let mut flash_ids = Vec::new();
    let mut channels = default_channel_states(data_dir, cache);

    channels.agy_cli_hint = agy_cli_hint;
    if let Some(result) = codex_res {
        any_session = true;
        match result {
            Ok(c) => {
                any_ok = true;
                channels.codex = "已直连".into();
                apply_codex(cache, history, c);
                flash_ids.push("codex".into());
            }
            Err(e) => {
                if matches!(e, codex::LOGIN | codex::API_KEY) {
                    apply_codex(cache, history, Default::default());
                    let _ = crate::config::save_quota_cache(data_dir, cache);
                    let _ = crate::config::save_quota_history(data_dir, history);
                }
                channels.codex = match e {
                    codex::LOGIN => "需登录",
                    codex::API_KEY => "API Key",
                    _ if cache.codex.has_data() => "缓存",
                    "未找到官方 CLI" => "未安装 CLI",
                    _ => "查询失败",
                }.into();
                channels.codex_err = e.into();
                errors.push(format!("Codex · {e}"));
            }
        }
    }

    let mut gem_direct_err: Option<String> = None;
    let mut check_legacy_plan = false;
    let need_gem_cdp = match gem_res {
        AttemptOutcome::Ok(g) => {
            any_ok = true;
            any_session = true;
            channels.gemini = "已直连".to_string();
            channels.gemini_err.clear();
            // 旧会话只补查一次套餐，复用本批浏览器。空字符串表示已检查，避免每轮重开网页。
            check_legacy_plan = has_profile && g.plan.is_none() && cache.gemini_plan.is_none();
            apply_gem_extract(cache, history, &mut flash_ids, g, "api");
            check_legacy_plan
        }
        AttemptOutcome::NoSession => want_gem && has_profile,
        failure => {
            any_session = true;
            gem_direct_err = route_web_failure(
                failure, has_profile, &mut channels.gemini, &mut channels.gemini_err,
                &mut errors, &mut any_auth_fail,
            );
            gem_direct_err.is_some()
        }
    };

    let mut agy_direct_err: Option<String> = None;
    let need_agy_cdp = match agy_res {
        AttemptOutcome::Ok(a) => {
            any_ok = true;
            any_session = true;
            channels.agy = "已直连".to_string();
            channels.agy_err.clear();
            apply_agy_cache(cfg, cache, history, &mut flash_ids, a);
            false
        }
        AttemptOutcome::NoSession => want_agy && has_profile,
        failure => {
            any_session = true;
            agy_direct_err = route_web_failure(
                failure, has_profile, &mut channels.agy, &mut channels.agy_err,
                &mut errors, &mut any_auth_fail,
            );
            agy_direct_err.is_some()
        }
    };

    let mut studio_direct_err: Option<String> = None;
    let need_studio_cdp = match studio_res {
        AttemptOutcome::Ok(s) => {
            any_ok = true;
            any_session = true;
            channels.studio = "已直连".to_string();
            channels.studio_err.clear();
            apply_studio_cache(cache, history, &mut flash_ids, s);
            false
        }
        AttemptOutcome::NoSession => want_studio && has_profile,
        failure => {
            any_session = true;
            studio_direct_err = route_web_failure(
                failure, has_profile, &mut channels.studio, &mut channels.studio_err,
                &mut errors, &mut any_auth_fail,
            );
            studio_direct_err.is_some()
        }
    };

    if need_gem_cdp || need_agy_cdp || need_studio_cdp {
        for (id, selected) in [("gem", need_gem_cdp), ("agy", need_agy_cdp), ("studio", need_studio_cdp)] {
            if selected { progress(id, "等待网页校准"); }
        }
        let _cdp_guard = cdp_lock.lock().await;
        let mut batch = cdp::calibrate_batch_cdp_with_progress(
            data_dir, need_gem_cdp, need_agy_cdp, need_studio_cdp,
            &|id, stage| progress(id, stage),
        ).await;
        if check_legacy_plan {
            // 额度已经直连成功，补查不能覆盖它的状态或再次记录历史点。
            cache.gemini_plan = Some(batch.gemini.take().and_then(Result::ok)
                .and_then(|g| g.plan).unwrap_or_default());
        }
        apply_cdp_batch_result(
            cfg,
            cache,
            history,
            batch,
            &mut any_ok,
            &mut any_session,
            &mut any_auth_fail,
            &mut flash_ids,
            &mut channels,
            &mut errors,
            (gem_direct_err, agy_direct_err, studio_direct_err),
        );
    }

    finalize_snapshot(
        data_dir,
        cfg,
        cache,
        history,
        any_ok,
        any_session,
        any_auth_fail,
        errors,
        flash_ids,
        channels,
    )
}

pub async fn refresh_agy_only(
    client_lock: &Arc<AsyncMutex<Client>>,
    cdp_lock: &Arc<AsyncMutex<()>>,
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    progress: crate::sync_progress::Reporter,
) -> QuotaSnapshot {
    let mut targets = 0u8;
    if cfg.show_ag_gemini || cfg.show_ag_cg {
        targets |= TARGET_AGY;
    }
    refresh_direct_subset(client_lock, cdp_lock, data_dir, cfg, cache, history, targets, progress).await
}

pub async fn calibrate_all_cdp<F>(
    cdp_lock: &Arc<AsyncMutex<()>>,
    data_dir: &Path,
    cfg: &AppConfig,
    cache: &mut QuotaCache,
    history: &mut HashMap<String, Vec<[f64; 2]>>,
    on_progress: F,
) -> QuotaSnapshot
where
    F: Fn(&'static str, &str) + Sync,
{
    let want_gem = cfg.show_gemini;
    let want_agy = cfg.show_ag_gemini || cfg.show_ag_cg;
    let want_studio = cfg.show_studio;

    let batch = {
        let _cdp_guard = cdp_lock.lock().await;
        cdp::calibrate_batch_cdp_with_progress(
            data_dir,
            want_gem,
            want_agy,
            want_studio,
            &on_progress,
        )
        .await
    };
    snapshot_from_cdp_batch(data_dir, cfg, cache, history, batch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_recovery_requires_cookies_and_respects_limits() {
        let mut channel = String::from("缓存");
        let mut err = String::new();
        let mut errors = Vec::new();
        let mut expired = false;
        for (result, cookies, retry) in [
            (AttemptOutcome::<()>::Failed("network".into()), true, true),
            (AttemptOutcome::Failed("offline".into()), false, false),
            (AttemptOutcome::RateLimited("limited".into()), true, false),
            (AttemptOutcome::AuthFailed("login".into()), false, false),
        ] {
            let recovery = route_web_failure(result, cookies, &mut channel, &mut err, &mut errors, &mut expired);
            assert_eq!(recovery.is_some(), retry);
        }
        assert!(expired);
        assert_eq!(channel, "需登录");
        assert_eq!(errors, ["offline", "limited", "login"]);
    }

    #[tokio::test]
    async fn agy_uses_web_only_when_needed() {
        let cli = AgyCache { mode: "cli".into(), ..Default::default() };
        let (res, _) = agy_with_web_fallback(Some(Ok(cli)), async { panic!("unexpected web call") }).await;
        assert!(matches!(res, AttemptOutcome::Ok(a) if a.mode == "cli"));
        for result in [None, Some(Err("unavailable"))] {
            let fallback = result.is_some();
            let (res, hint) = agy_with_web_fallback(result, async {
                AttemptOutcome::Ok(AgyCache { mode: "api".into(), ..Default::default() })
            }).await;
            assert!(matches!(res, AttemptOutcome::Ok(a) if a.mode == "api"));
            assert_eq!(hint.contains("回退"), fallback);
        }
    }

    #[test]
    fn completing_an_old_refresh_respects_the_new_source_switches() {
        let mut cfg = AppConfig {
            show_gemini: false, show_ag_gemini: false, show_ag_cg: false,
            show_studio: true, show_codex: false, ..Default::default()
        };
        let mut cache = QuotaCache::default();
        cache.studio.ok = true;
        cache.studio.peak_pct = Some(99.0);
        cache.studio.updated_at = 200.0;
        cache.codex.wk = Some(1.0);
        cache.codex.wk_minutes = Some(10080);
        cache.codex.updated_at = 100.0;
        let dir = Path::new(".");
        let history = HashMap::new();
        let old = build_snapshot(dir, &cfg, &cache, &history, "live", "LIVE",
            vec!["studio".into()], String::new(), None);
        assert_eq!(old.peak_source_id, "studio");
        cfg.show_studio = false;
        cfg.show_codex = true;
        let live = crate::reconcile_snapshot(dir, &cfg, &cache, &history, old);
        assert_eq!(live.sources.len(), 1);
        assert_eq!(live.sources[0].id, "codex");
        assert_eq!(live.peak_source_id, "codex");
        assert_eq!(live.peak, Some(1.0));
        assert_eq!(live.updated_at, 100.0);
        assert!(live.flash_ids.is_empty());
        cfg.show_codex = false;
        let empty = crate::reconcile_snapshot(dir, &cfg, &cache, &history, live);
        assert!(empty.sources.is_empty() && empty.peak.is_none());
        assert_eq!(empty.updated_at, 0.0);
    }

    #[test]
    fn cli_scheduler_only_uses_enabled_channels() {
        let cfg = AppConfig {
            show_codex: true, show_gemini: false, show_ag_gemini: false,
            show_ag_cg: false, show_studio: false, ..Default::default()
        };
        let mut cache = QuotaCache::default();
        cache.codex.cur_reset_ts = Some(1800000000.0);
        cache.codex.wk_reset_ts = Some(1800500000.0);
        assert_eq!(crate::enabled_refresh_mask(&cfg), TARGET_CODEX);
        assert_eq!(crate::collect_enabled_reset_ts(&cfg, &cache), vec![1800000000.0, 1800500000.0]);
    }

    #[test]
    fn gemini_plan_is_separate_from_agy_and_cleared_on_account_change() {
        let cfg = AppConfig { show_gemini: true, ..Default::default() };
        let mut cache: QuotaCache = serde_json::from_str(r#"{"planName":"Google AI Pro"}"#).unwrap();
        let mut history = HashMap::new();
        let fp = serde_json::json!({"cur_path": [0, 0], "wk_path": [0, 1]});
        for (plan, expected) in [("Google AI Ultra", "ULTRA"), ("", "")] {
            let mut gem = extract_with_fingerprint("[4,7]", &fp).unwrap();
            gem.plan = Some(plan.into());
            apply_gem_extract(&mut cache, &mut history, &mut vec![], gem, "cdp+api");
            let cached = serde_json::from_value(serde_json::to_value(&cache).unwrap()).unwrap();
            let snap = build_snapshot(Path::new("."), &cfg, &cached, &history, "live", "API LIVE",
                vec![], String::new(), Some(ChannelStates { gemini: "已直连".into(), ..Default::default() }));
            let view = snap.sources.iter().find(|s| s.id == "gem").unwrap();
            assert_eq!(view.status_hint, expected);
            assert_eq!(view.cur, Some(4.0));
            assert_eq!(snap.plan_badge, "PRO");
        }
    }

    #[test]
    fn codex_snapshot_and_account_isolation() {
        let mut cfg: AppConfig = serde_json::from_str("{}").unwrap();
        assert!(!cfg.show_codex && !cfg.prefer_agy_cli);
        let mut cache: QuotaCache = serde_json::from_str("{}").unwrap();
        let mut history = HashMap::new();
        let mut c = codex::CodexCache {
            cur: Some(20.0), wk: Some(72.0),
            cur_minutes: Some(300), wk_minutes: Some(10080),
            account_tag: "first".into(), plan: "plus".into(),
            ..Default::default()
        };
        apply_codex(&mut cache, &mut history, c.clone());
        let snapshot = |cfg: &AppConfig, cache: &QuotaCache, history: &HashMap<String, Vec<[f64; 2]>>| {
            build_snapshot(Path::new("."), cfg, cache, history, "live", "API LIVE", vec![], String::new(),
                Some(ChannelStates { codex: "已直连".into(), ..Default::default() }))
        };
        assert!(!snapshot(&cfg, &cache, &history).sources.iter().any(|s| s.id == "codex"));
        cfg.show_codex = true;
        cfg.sparkline_window = "weekly".into();
        let snap = snapshot(&cfg, &cache, &history);
        assert_eq!(snap.peak_source_id, "codex");
        assert_eq!(snap.peak, Some(72.0));
        let view = snap.sources.iter().find(|s| s.id == "codex").unwrap();
        assert_eq!(view.status, "live");
        assert_eq!(view.history[0][1], 72.0);
        assert_eq!(view.status_hint, "PLUS");
        assert!(snap.plan_badge.is_empty());
        c.account_tag = "other".into();
        c.cur = Some(100.0);
        c.wk = None;
        apply_codex(&mut cache, &mut history, c);
        assert_eq!(history["codex_5h"].len(), 1);
        assert!(!history.contains_key("codex_weekly"));
        assert!(snapshot(&cfg, &cache, &history).peak_exhausted);
        apply_codex(&mut cache, &mut history, Default::default());
        assert!(!cache.codex.has_data() && history.is_empty());
    }

    #[test]
    fn calc_pct_full_preserves_unrounded_raw_pct() {
        let v = serde_json::json!(0.98764);
        // inv = true, scale = 100.0 => raw_pct = 1.236%, display_pct = 1.2%
        let (disp, raw, exh) = calc_pct_full(Some(&v), 100.0, true, "").unwrap();
        assert!((disp - 1.2).abs() < 1e-9);
        assert!((raw - 1.236).abs() < 1e-9);
        assert!(!exh);

        let body = r#"[[{"pool":"cur","rem":0.98764},{"pool":"wk","rem":0.99652}]]"#;
        let fp = serde_json::json!({
            "version": 3,
            "list_path": [0, 0],
            "val_rel_path": ["rem"],
            "id_rel_path": ["pool"],
            "cur_id": "cur",
            "wk_id": "wk",
            "scale": 100.0,
            "inv": true
        });
        let ext = extract_with_fingerprint(body, &fp).expect("extract_with_fingerprint");
        assert!((ext.current_pct - 1.2).abs() < 1e-9);
        assert!((ext.current_raw_pct - 1.236).abs() < 1e-9);
        assert!((ext.weekly_pct - 0.3).abs() < 1e-9);
        assert!((ext.weekly_raw_pct - 0.348).abs() < 1e-9);
    }
}
