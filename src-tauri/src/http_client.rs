use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE, SET_COOKIE};
use reqwest::{Client, Method};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;

pub fn build_http_client() -> Result<Client, String> {
    Client::builder()
        .use_rustls_tls()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| format!("build reqwest client failed: {e}"))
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

fn merge_set_cookies(headers: &HeaderMap, cookies: &mut HashMap<String, String>) -> bool {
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
