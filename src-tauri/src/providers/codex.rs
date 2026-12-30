//! Subscription quota via the official local App Server (stdio JSON-RPC).
pub(crate) mod local;
pub(crate) mod valuation;

use super::cli::{query, Query};
use crate::util::{format_reset_ts, now_unix_secs, parse_any_ts};
use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, Write};

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CodexCache {
    pub cur: Option<f64>,
    pub wk: Option<f64>,
    pub cur_reset_ts: Option<f64>,
    pub wk_reset_ts: Option<f64>,
    pub cur_minutes: Option<u64>,
    pub wk_minutes: Option<u64>,
    pub plan: String,
    pub updated_at: f64,
    // Local change detector only. Do not keep the account response or email.
    pub account_tag: String,
    // Settings only. Never persist even the masked label.
    #[serde(skip)]
    pub account_hint: String,
}

impl CodexCache {
    pub fn has_data(&self) -> bool {
        self.cur.is_some() || self.wk.is_some()
    }

    pub fn reset(&self, weekly: bool) -> String {
        let ts = if weekly {
            self.wk_reset_ts
        } else {
            self.cur_reset_ts
        };
        ts.map(|v| format_reset_ts(v, weekly)).unwrap_or_default()
    }

    pub fn label(&self, weekly: bool) -> String {
        let minutes = if weekly {
            self.wk_minutes
        } else {
            self.cur_minutes
        };
        match minutes {
            Some(10080) => "Weekly".into(),
            Some(m) if m % 1440 == 0 => format!("{}d", m / 1440),
            Some(m) if m % 60 == 0 => format!("{}h", m / 60),
            Some(m) => format!("{m}m"),
            None if weekly => "次周期".into(),
            None => "主周期".into(),
        }
    }
}

const BAD_REPLY: &str = "Codex 未返回有效订阅额度";
pub const LOGIN: &str = "请在 Codex CLI 使用 ChatGPT 登录";
pub const API_KEY: &str = "API Key 模式无 ChatGPT 订阅额度";

fn parse_limits(data: &Value) -> Query<CodexCache> {
    let buckets = &data["rateLimitsByLimitId"];
    let limits = if buckets["codex"].is_object() {
        &buckets["codex"]
    } else {
        let single = &data["rateLimits"];
        if single["limitId"].as_str().is_some_and(|id| id != "codex")
            || (single["limitId"].is_null() && buckets.as_object().is_some_and(|v| !v.is_empty()))
        {
            return Err(BAD_REPLY);
        }
        single
    };
    let mut cache = CodexCache::default();
    for key in ["primary", "secondary"] {
        let v = &limits[key];
        if v.is_null() {
            continue;
        }
        let used = v["usedPercent"]
            .as_f64()
            .filter(|x| (0.0..=100.0).contains(x))
            .ok_or(BAD_REPLY)?;
        let minutes = v["windowDurationMins"].as_u64().filter(|&m| m > 0);
        let reset = parse_any_ts(&v["resetsAt"]);
        let weekly = minutes == Some(10080) || (key == "secondary" && minutes != Some(300));
        if weekly {
            if cache.wk.is_some() {
                return Err(BAD_REPLY);
            }
            cache.wk = Some(used);
            cache.wk_minutes = minutes;
            cache.wk_reset_ts = reset;
        } else {
            if cache.cur.is_some() {
                return Err(BAD_REPLY);
            }
            cache.cur = Some(used);
            cache.cur_minutes = minutes;
            cache.cur_reset_ts = reset;
        }
    }
    if !cache.has_data() {
        return Err(BAD_REPLY);
    }
    cache.updated_at = now_unix_secs();
    Ok(cache)
}

fn rpc(
    input: &mut impl Write,
    out: &mut impl BufRead,
    id: u64,
    method: &str,
    params: Value,
) -> Query<Value> {
    let req = json!({"id":id,"method":method,"params":params});
    writeln!(input, "{req}").map_err(|_| BAD_REPLY)?;
    loop {
        let mut line = String::new();
        if out.read_line(&mut line).map_err(|_| BAD_REPLY)? == 0 {
            return Err(BAD_REPLY);
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if msg["id"] != id || msg.get("method").is_some() {
            continue;
        }
        if let Some(err) = msg.get("error") {
            let reason = err["message"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            return Err(
                if reason.contains("401")
                    || reason.contains("not logged in")
                    || reason.contains("authentication required")
                {
                    LOGIN
                } else {
                    BAD_REPLY
                },
            );
        }
        return msg.get("result").cloned().ok_or(BAD_REPLY);
    }
}

fn read_quota(mut input: impl Write, output: impl BufRead, mut stage: impl FnMut(&str)) -> Query<CodexCache> {
    let mut out = output.take(2 * 1024 * 1024);
    rpc(
        &mut input,
        &mut out,
        1,
        "initialize",
        json!({
            "clientInfo":{"name":"liquid_quota","title":"LiquidQuota","version":env!("CARGO_PKG_VERSION")}
        }),
    )?;
    writeln!(input, "{}", json!({"method":"initialized"})).map_err(|_| BAD_REPLY)?;
    stage("检查本机登录");
    let info = rpc(
        &mut input,
        &mut out,
        2,
        "account/read",
        json!({"refreshToken":false}),
    )?;
    let account = &info["account"];
    match account["type"].as_str() {
        Some("chatgpt") => (),
        Some("apiKey") => return Err(API_KEY),
        _ => return Err(LOGIN),
    }
    stage("查询订阅额度");
    let limits = rpc(
        &mut input,
        &mut out,
        3,
        "account/rateLimits/read",
        Value::Null,
    )?;
    let mut cache = parse_limits(&limits)?;
    cache.plan = account["planType"].as_str().unwrap_or_default().to_string();
    let mut tag = DefaultHasher::new();
    for key in [
        &info["userId"],
        &account["email"],
        &account["accountId"],
        &account["planType"],
    ] {
        key.as_str().hash(&mut tag);
    }
    if let Some((local, domain)) = account["email"].as_str().and_then(|s| s.rsplit_once('@')) {
        if let Some(first) = local.chars().next() {
            cache.account_hint = format!("{first}•••@{domain}");
        }
    }
    // The plan alone cannot distinguish two accounts with the same subscription.
    if [&info["userId"], &account["email"], &account["accountId"]]
        .iter()
        .any(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
    {
        cache.account_tag = format!("{:x}", tag.finish());
    }
    Ok(cache)
}

// The Microsoft Store edition bundles its CLI outside the desktop shell's PATH.
#[cfg(windows)]
fn desktop_codex() -> Option<PathBuf> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::Packaging::Appx::{
        GetPackagePathByFullName, GetPackagesByPackageFamily,
    };
    let family: Vec<_> = "OpenAI.Codex_2p2nqsd0c76g0\0".encode_utf16().collect();
    let (mut count, mut len) = (0, 0);
    // SAFETY: query the required sizes first, then keep the UTF-16 buffer alive
    // for the entire lifetime of the name pointers returned by Windows.
    unsafe {
        GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            null_mut(),
            &mut len,
            null_mut(),
        );
        if count == 0 || len == 0 {
            return None;
        }
        let mut names = vec![null_mut(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(
            family.as_ptr(),
            &mut count,
            names.as_mut_ptr(),
            &mut len,
            buf.as_mut_ptr(),
        ) != 0
        {
            return None;
        }
        for name in names.into_iter().take(count as usize) {
            let mut size = 0;
            GetPackagePathByFullName(name, &mut size, null_mut());
            if size == 0 {
                continue;
            }
            let mut path = vec![0u16; size as usize];
            if GetPackagePathByFullName(name, &mut size, path.as_mut_ptr()) == 0 {
                let root = PathBuf::from(String::from_utf16_lossy(&path[..size as usize - 1]));
                let exe = root.join("app/resources/codex.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

pub async fn fetch(
    custom_path: Option<&str>,
    progress: crate::sync_progress::Reporter,
) -> Query<CodexCache> {
    let mut extra_candidates: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    if let Some(exe) = desktop_codex() {
        extra_candidates.push(exe);
    }
    query(
        "codex",
        custom_path,
        &["app-server"],
        &extra_candidates,
        move |input, output| read_quota(input, output, |stage| progress("codex", stage)),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_ignores_notifications_and_uses_codex_bucket() {
        let stream = concat!(
            "{\"id\":1,\"result\":{}}\n",
            "{\"method\":\"account/updated\"}\n",
            "{\"id\":2,\"result\":{\"account\":{\"type\":\"chatgpt\",\"email\":\"example@test\",\"planType\":\"plus\"}}}\n",
            "{\"id\":3,\"result\":{\"rateLimits\":{\"primary\":{\"usedPercent\":99}},",
            "\"rateLimitsByLimitId\":{\"codex\":{\"primary\":{\"usedPercent\":0,\"windowDurationMins\":300},",
            "\"secondary\":{\"usedPercent\":100,\"windowDurationMins\":10080,\"resetsAt\":1800000000}}}}}\n"
        );
        let mut stages = Vec::new();
        let c = read_quota(Vec::new(), stream.as_bytes(), |s| stages.push(s.to_owned())).unwrap();
        assert_eq!(stages, ["检查本机登录", "查询订阅额度"]);
        assert_eq!(c.account_hint, "e•••@test");
        assert!(!serde_json::to_string(&c).unwrap().contains("@test"));
        assert_eq!(
            (c.cur, c.wk, c.wk_reset_ts),
            (Some(0.0), Some(100.0), Some(1800000000.0))
        );
        assert!(!serde_json::to_string(&c).unwrap().contains("example@test"));
        assert_eq!(c.plan, "plus");
    }

    #[test]
    fn rejects_wrong_accounts_and_invalid_limits() {
        for (account, err) in [(Value::Null, LOGIN), (json!({"type":"apiKey"}), API_KEY)] {
            let stream = format!(
                "{}\n{}\n",
                json!({"id":1,"result":{}}),
                json!({"id":2,"result":{"account":account}})
            );
            assert_eq!(read_quota(Vec::new(), stream.as_bytes(), |_| {}).unwrap_err(), err);
        }
        for v in [
            json!({}),
            json!({"primary":{"usedPercent":-1}}),
            json!({"limitId":"other","primary":{"usedPercent":3}}),
        ] {
            assert!(parse_limits(&json!({"rateLimits":v})).is_err());
        }
    }

    #[test]
    fn plan_without_identity_is_not_an_account() {
        let stream = format!("{}\n{}\n{}\n",
            json!({"id":1,"result":{}}),
            json!({"id":2,"result":{"account":{"type":"chatgpt","planType":"plus"}}}),
            json!({"id":3,"result":{"rateLimits":{"primary":{"usedPercent":0,"windowDurationMins":300}}}}));
        let c = read_quota(Vec::new(), stream.as_bytes(), |_| {}).unwrap();
        assert_eq!(c.label(false), "5h");
        assert!(c.account_tag.is_empty());
    }

    #[test]
    fn duration_wins_over_the_order_of_returned_limits() {
        let c = parse_limits(&json!({"rateLimits":{
            "primary":{"usedPercent":46,"windowDurationMins":10080},
            "secondary":{"usedPercent":0,"windowDurationMins":300}
        }})).unwrap();
        assert_eq!((c.cur, c.wk), (Some(0.0), Some(46.0)));
        assert_eq!(c.label(false), "5h");
        assert_eq!(c.label(true), "Weekly");
    }

    #[test]
    fn single_weekly_limit_stays_weekly() {
        let c = parse_limits(
            &json!({"rateLimits":{"primary":{"usedPercent":18,"windowDurationMins":10080}}}),
        )
        .unwrap();
        assert_eq!((c.cur, c.wk), (None, Some(18.0)));
    }
}
