//! WorkBuddy 云端账单（路线 A）：通过网页账号 Cookie 重放只读账单接口，
//! 获取积分余额与各批次到期时间。仅读取，不进行任何购买/领取/修改操作。

use crate::cdp;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const WB_ORIGIN: &str = "https://www.workbuddy.cn";
const WB_LOGIN_URL: &str = "https://www.workbuddy.cn/profile/plans-usage";
const SESSION_FILE: &str = "wb_billing_session.json";
const CACHE_FILE: &str = "wb_billing.json";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

const PROBE_JS: &str = r#"(async()=>{try{const r=await fetch('/billing/meter/get-user-resource-summary',{method:'POST',headers:{'Content-Type':'application/json','Accept':'application/json, text/plain, */*','X-Client-Platform':'web','Language':'zh-CN','Accept-Language':'zh'},credentials:'include',body:'{}'});const t=await r.text();let j=null;try{j=JSON.parse(t)}catch(e){}const d=j&&j.data;const ok=r.status===200&&!!d&&typeof d==='object'&&!j.error&&(j.code===0||j.code===undefined);return JSON.stringify({status:r.status,ok,code:j&&j.code});}catch(e){return JSON.stringify({status:0,ok:false,err:String(e)})}})()"#;

const PAID_CODES: &[&str] = &[
    "TCACA_code_002_AkiJS3ZHF5",
    "TCACA_code_005_maRGyrHhw1",
    "TCACA_code_003_FAnt7lcmRT",
    "TCACA_code_023_4xbGhMrE6q",
    "TCACA_code_026_BaESVICNoi",
    "TCACA_code_027_0FCGVA6vSa",
    "TCACA_code_043_6oIkxT7Z0S",
    "TCACA_code_008_cfWoLwvjU4",
    "TCACA_code_006_DbXS0lrypC",
    "TCACA_code_035_ArVxJcGDsm",
    "TCACA_code_039_KRcQj7wUat",
    "TCACA_code_040_mi9rCYg46x",
];

const FREE_CODES: &[&str] = &[
    "TCACA_code_001_PqouKr6QWV",
    "TCACA_code_008_cfWoLwvjU4",
    "TCACA_code_035_ArVxJcGDsm",
    "TCACA_code_006_DbXS0lrypC",
    "TCACA_code_039_KRcQj7wUat",
    "TCACA_code_040_mi9rCYg46x",
    "TCACA_code_007_nzdH5h4Nl0",
    "TCACA_code_028_NtpWi0jzXs",
    "TCACA_code_037_WxOD3MpI2o",
    "TCACA_code_029_6wCGEWquYy",
    "TCACA_code_030_BjSt89qTvr",
];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WbPackage {
    pub name: String,
    pub package_code: String,
    /// plan / paid / free
    pub source: String,
    pub total: f64,
    pub used: f64,
    pub remaining: f64,
    pub expire_at: Option<f64>,
    pub auto_renew: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WbBilling {
    pub updated_at: f64,
    pub logged_in: bool,
    pub plan_name: String,
    pub subscription_package_code: String,
    pub is_paid_user: bool,
    pub total: f64,
    pub remaining: f64,
    pub used: f64,
    pub packages: Vec<WbPackage>,
    pub nearest_expire_at: Option<f64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WbCookie {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub domain: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct WbSession {
    saved_at: f64,
    cookies: Vec<WbCookie>,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn session_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(SESSION_FILE)
}

fn cache_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(CACHE_FILE)
}

pub fn load_cached_billing(data_dir: &Path) -> WbBilling {
    let Ok(text) = fs::read_to_string(cache_path(data_dir)) else {
        return WbBilling::default();
    };
    serde_json::from_str::<WbBilling>(&text).unwrap_or_default()
}

pub fn has_saved_session(data_dir: &Path) -> bool {
    fs::read_to_string(session_path(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str::<WbSession>(&t).ok())
        .map(|s| !s.cookies.is_empty())
        .unwrap_or(false)
}

fn save_billing(data_dir: &Path, billing: &WbBilling) {
    if let Ok(text) = serde_json::to_string_pretty(billing) {
        let _ = fs::write(cache_path(data_dir), text);
    }
}

fn load_session(data_dir: &Path) -> Option<WbSession> {
    let text = fs::read_to_string(session_path(data_dir)).ok()?;
    let sess = serde_json::from_str::<WbSession>(&text).ok()?;
    if sess.cookies.is_empty() {
        None
    } else {
        Some(sess)
    }
}

fn save_session(data_dir: &Path, cookies: &[WbCookie]) -> Result<(), String> {
    let sess = WbSession {
        saved_at: now_secs(),
        cookies: cookies.to_vec(),
    };
    let text = serde_json::to_string_pretty(&sess).map_err(|e| format!("序列化会话失败: {e}"))?;
    fs::write(session_path(data_dir), text).map_err(|e| format!("写入会话失败: {e}"))
}

pub fn clear_session(data_dir: &Path) {
    let _ = fs::remove_file(session_path(data_dir));
}

fn cookie_header(sess: &WbSession) -> String {
    let mut items: Vec<&WbCookie> = sess
        .cookies
        .iter()
        .filter(|c| !c.name.is_empty() && !c.value.is_empty())
        .collect();
    // 模拟浏览器顺序：Path 更深的 Cookie 排在前面
    items.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
    let mut seen: std::collections::HashSet<(&str, &str)> = std::collections::HashSet::new();
    let mut parts = Vec::new();
    for c in items {
        if seen.insert((c.name.as_str(), c.value.as_str())) {
            parts.push(format!("{}={}", c.name, c.value));
        }
    }
    parts.join("; ")
}

fn package_code_name(code: &str) -> &'static str {
    match code {
        "TCACA_code_001_PqouKr6QWV" => "免费额度",
        "TCACA_code_002_AkiJS3ZHF5" => "专业版月卡",
        "TCACA_code_005_maRGyrHhw1" => "专业版月卡 Plus",
        "TCACA_code_003_FAnt7lcmRT" => "专业版年卡",
        "TCACA_code_023_4xbGhMrE6q" => "青春版",
        "TCACA_code_026_BaESVICNoi" => "高级版",
        "TCACA_code_027_0FCGVA6vSa" => "旗舰版",
        "TCACA_code_043_6oIkxT7Z0S" => "Buddy One VIP",
        "TCACA_code_006_DbXS0lrypC" => "赠送额度",
        "TCACA_code_007_nzdH5h4Nl0" => "活动额度",
        "TCACA_code_008_cfWoLwvjU4" => "免费月卡",
        "TCACA_code_009_0XmEQc2xOf" => "积分加油包",
        "TCACA_code_028_NtpWi0jzXs" => "活动奖励",
        "TCACA_code_029_6wCGEWquYy" => "活动奖励",
        "TCACA_code_030_BjSt89qTvr" => "活动奖励",
        "TCACA_code_035_ArVxJcGDsm" => "国际版免费月卡",
        "TCACA_code_036_lupO5WgNdG" => "国际版加油包",
        "TCACA_code_037_WxOD3MpI2o" => "国际版活动奖励",
        "TCACA_code_038_OhvqZtiPKr" => "国际版加油包",
        "TCACA_code_039_KRcQj7wUat" => "专业版试用月卡",
        "TCACA_code_040_mi9rCYg46x" => "专业版试用年卡",
        _ => "积分包",
    }
}

fn pkg_name(p: &Value) -> String {
    let raw = p
        .get("PackageName")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !raw.is_empty() {
        return raw.to_string();
    }
    let code = p
        .get("PackageCode")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    package_code_name(code).to_string()
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn field_num(v: &Value, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(x) = v.get(*k) {
            if !x.is_null() {
                let n = num(x);
                if n.is_finite() && n > 0.0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn field_num_zero(v: &Value, keys: &[&str]) -> f64 {
    for k in keys {
        if let Some(x) = v.get(*k) {
            if !x.is_null() {
                return num(x);
            }
        }
    }
    0.0
}

fn parse_time_value(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => {
            let t = n.as_f64()?;
            if t <= 0.0 {
                None
            } else if t > 1.0e11 {
                Some(t / 1000.0)
            } else {
                Some(t)
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed.chars().all(|c| c.is_ascii_digit()) {
                let n = trimmed.parse::<f64>().ok()?;
                if n <= 0.0 {
                    return None;
                }
                return if n > 1.0e11 { Some(n / 1000.0) } else { Some(n) };
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(dt.timestamp() as f64);
            }
            for fmt in [
                "%Y-%m-%d %H:%M:%S",
                "%Y-%m-%dT%H:%M:%S",
                "%Y/%m/%d %H:%M:%S",
                "%Y-%m-%d",
            ] {
                if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
                    if let Some(dt) = Local.from_local_datetime(&ndt).earliest() {
                        return Some(dt.timestamp() as f64);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_expire_at(p: &Value) -> Option<f64> {
    for key in [
        "DeductionEndTime",
        "ExpiredTime",
        "CycleEndTime",
        "ExpireTime",
        "EndTime",
    ] {
        if let Some(v) = p.get(key) {
            if let Some(t) = parse_time_value(v) {
                return Some(t);
            }
        }
    }
    None
}

/// 返回 (total, used, remaining)，与 WorkBuddy 前端 resolveResourceCapacity 语义一致。
fn resolve_capacity(p: &Value) -> (f64, f64, f64) {
    let cap_type = field_num_zero(p, &["CapacityType"]);
    if (cap_type - 4.0).abs() < 0.5 {
        if let Some(slice) = p
            .get("SlicePeriodUsageDetails")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
        {
            let total = field_num(slice, &["SlicePeriodCapacitySizePrecise", "SlicePeriodCapacitySize"])
                .unwrap_or(0.0);
            let remain = field_num(
                slice,
                &["SlicePeriodCapacityRemainPrecise", "SlicePeriodCapacityRemain"],
            )
            .unwrap_or(0.0);
            if total > 0.0 {
                return (total, (total - remain).max(0.0), remain);
            }
        }
    }
    let precise_total = field_num(p, &["CapacitySizePrecise"]).unwrap_or(0.0);
    if precise_total > 0.0 {
        let used = if p.get("CapacityUsedPrecise").is_some() {
            field_num_zero(p, &["CapacityUsedPrecise"])
        } else {
            precise_total - field_num_zero(p, &["CapacityRemainPrecise"])
        };
        let used = used.clamp(0.0, precise_total);
        return (precise_total, used, (precise_total - used).max(0.0));
    }
    let cycle_total = field_num(
        p,
        &["CycleCapacitySizePrecise", "CycleCapacitySize", "CycleTotalCapacity"],
    )
    .unwrap_or(0.0);
    if cycle_total > 0.0 {
        let remain = if p.get("CycleCapacityRemainPrecise").is_some() {
            field_num_zero(p, &["CycleCapacityRemainPrecise"])
        } else if p.get("CycleRemainCapacity").is_some() {
            field_num_zero(p, &["CycleRemainCapacity"])
        } else {
            (cycle_total - field_num_zero(p, &["CycleCapacityUsedPrecise", "CycleUsedCapacity"]))
                .max(0.0)
        };
        let remain = remain.clamp(0.0, cycle_total);
        return (cycle_total, (cycle_total - remain).max(0.0), remain);
    }
    (0.0, 0.0, 0.0)
}

fn parse_summary_packages(data: &Value) -> Vec<WbPackage> {
    let Some(arr) = data.get("Packages").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|p| {
            let code = p
                .get("PackageCode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let total = field_num_zero(
                p,
                &[
                    "CycleTotalCapacity",
                    "CycleCapacitySizePrecise",
                    "CycleCapacitySize",
                    "TotalCapacity",
                ],
            );
            let remain = field_num_zero(
                p,
                &[
                    "CycleRemainCapacity",
                    "CycleCapacityRemainPrecise",
                    "CycleCapacityRemain",
                    "RemainCapacity",
                ],
            );
            let used = field_num_zero(p, &["CycleUsedCapacity", "CycleCapacityUsedPrecise"])
                .max((total - remain).max(0.0));
            if total <= 0.0 && remain <= 0.0 {
                return None;
            }
            let name = p
                .get("PackageName")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| package_code_name(&code).to_string());
            Some(WbPackage {
                name,
                package_code: code,
                source: "plan".to_string(),
                total,
                used: used.min(total.max(remain)),
                remaining: remain,
                expire_at: parse_expire_at(p),
                auto_renew: false,
            })
        })
        .collect()
}

fn parse_accounts(data: &Value, source: &str) -> Vec<WbPackage> {
    let Some(arr) = data.get("Accounts").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|p| {
            let (total, used, remaining) = resolve_capacity(p);
            if total <= 0.0 && remaining <= 0.0 {
                return None;
            }
            let code = p
                .get("PackageCode")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let auto_renew = p
                .get("AutoRenewFlag")
                .map(|v| num(v) >= 0.5)
                .unwrap_or(false);
            Some(WbPackage {
                name: pkg_name(p),
                package_code: code,
                source: source.to_string(),
                total,
                used,
                remaining,
                expire_at: parse_expire_at(p),
                auto_renew,
            })
        })
        .collect()
}

fn build_billing(
    summary: &Value,
    paid: &Value,
    free: &Value,
    now: f64,
) -> WbBilling {
    let plan_pkgs = parse_summary_packages(summary);
    let mut packages = parse_accounts(paid, "paid");
    packages.extend(parse_accounts(free, "free"));

    // 按 ResourceId/名称/到期时间去重（paid 与 free 查询可能有重叠）
    packages.sort_by(|a, b| {
        b.remaining
            .partial_cmp(&a.remaining)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut deduped: Vec<WbPackage> = Vec::new();
    for p in packages {
        if let Some(existing) = deduped.iter_mut().find(|e| {
            e.package_code == p.package_code
                && e.name == p.name
                && e.expire_at.map(|x| x.round() as i64) == p.expire_at.map(|x| x.round() as i64)
        }) {
            if existing.source != "paid" && p.source == "paid" {
                existing.source = p.source;
            }
            existing.auto_renew |= p.auto_renew;
            continue;
        }
        deduped.push(p);
    }

    // 汇总口径优先使用 summary（与官方界面一致），无 summary 时回退明细累加
    let (total, remaining) = if !plan_pkgs.is_empty() {
        let t: f64 = plan_pkgs.iter().map(|p| p.total).sum();
        let r: f64 = plan_pkgs.iter().map(|p| p.remaining).sum();
        (t, r)
    } else {
        let t: f64 = deduped.iter().map(|p| p.total).sum();
        let r: f64 = deduped.iter().map(|p| p.remaining).sum();
        (t, r)
    };
    let plan_remaining: f64 = plan_pkgs.iter().map(|p| p.remaining).sum();

    // 到期批次若 summary 中自带且明细列表为空，则以 summary 为准
    let mut display_pkgs = deduped;
    if display_pkgs.is_empty() {
        display_pkgs = plan_pkgs;
    } else if plan_remaining > 0.01 {
        // 套餐基础池未出现在 paid/free 明细里时补一条套餐行，便于展示
        let covered: f64 = display_pkgs
            .iter()
            .filter(|p| p.name.contains("专业版") || p.name.contains("免费") || p.name.contains("旗舰") || p.name.contains("高级") || p.name.contains("青春") || p.name.contains("Buddy"))
            .map(|p| p.remaining)
            .sum();
        if covered <= 0.01 {
            if let Some(plan_p) = plan_pkgs.iter().max_by(|a, b| {
                a.remaining
                    .partial_cmp(&b.remaining)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }) {
                display_pkgs.insert(0, plan_p.clone());
            }
        }
    }
    display_pkgs.sort_by(|a, b| {
        let ta = a.expire_at.unwrap_or(f64::MAX);
        let tb = b.expire_at.unwrap_or(f64::MAX);
        ta.partial_cmp(&tb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.remaining
                    .partial_cmp(&a.remaining)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let nearest_expire_at = display_pkgs
        .iter()
        .filter(|p| p.remaining > 0.01)
        .filter_map(|p| p.expire_at)
        .filter(|t| *t > now - 300.0)
        .fold(None::<f64>, |acc, t| Some(acc.map_or(t, |a| a.min(t))));

    WbBilling {
        updated_at: now,
        logged_in: true,
        plan_name: summary
            .get("SubscriptionPackageName")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        subscription_package_code: summary
            .get("SubscriptionPackageCode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        is_paid_user: summary
            .get("IsPaidUser")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        total,
        remaining,
        used: (total - remaining).max(0.0),
        packages: display_pkgs,
        nearest_expire_at,
        error: None,
    }
}

fn auth_error(status: u16, v: &Value) -> Option<String> {
    let server_msg = v
        .get("data")
        .and_then(|d| d.get("msg"))
        .and_then(|m| m.as_str())
        .filter(|s| !s.trim().is_empty());
    if status == 401 || status == 403 || v.get("error").is_some() {
        let detail = server_msg
            .map(|m| format!("：{m}"))
            .unwrap_or_default();
        return Some(format!(
            "WorkBuddy 登录态已失效{detail}，请在设置中重新登录 WorkBuddy 账号"
        ));
    }
    None
}

async fn wb_post(client: &reqwest::Client, cookie: &str, path: &str, body: Value) -> Result<Value, String> {
    let url = format!("{WB_ORIGIN}{path}");
    let resp = client
        .post(&url)
        .timeout(Duration::from_secs(12))
        .header("Cookie", cookie)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/plain, */*")
        .header("X-Client-Platform", "web")
        .header("Language", "zh-CN")
        .header("Accept-Language", "zh")
        .header("Origin", WB_ORIGIN)
        .header("Referer", format!("{WB_ORIGIN}/profile/plans-usage"))
        .header("User-Agent", UA)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("请求 WorkBuddy 账单失败: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if let Some(msg) = auth_error(status, &v) {
        return Err(msg);
    }
    if !(200..300).contains(&status) {
        return Err(format!("WorkBuddy 账单接口 HTTP {status}"));
    }
    if let Some(code) = v.get("code").and_then(|c| c.as_i64()) {
        if code != 0 {
            let msg = v
                .get("msg")
                .or_else(|| v.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("");
            return Err(format!("WorkBuddy 账单接口返回 code={code} {msg}").trim().to_string());
        }
    }
    Ok(v.get("data").cloned().unwrap_or(Value::Null))
}

pub async fn fetch_billing(client: &reqwest::Client, data_dir: &Path) -> Result<WbBilling, String> {
    let Some(sess) = load_session(data_dir) else {
        return Err("尚未登录 WorkBuddy 账号".to_string());
    };
    let cookie = cookie_header(&sess);
    if cookie.is_empty() {
        return Err("WorkBuddy 登录会话为空".to_string());
    }
    let summary = wb_post(client, &cookie, "/billing/meter/get-user-resource-summary", json!({}))
        .await
        .map_err(|e| e)?;

    let paid_body = json!({
        "PageNumber": 1,
        "PageSize": 100,
        "PackageCodes": PAID_CODES,
        "Status": [0, 3],
        "IsDisplayTotalInfo": true,
        "NeedRenewInfo": true
    });
    let free_body = json!({
        "PageNumber": 1,
        "PageSize": 100,
        "PackageCodes": FREE_CODES,
        "Status": [0, 3],
        "IsDisplayTotalInfo": true,
        "OnlyValidPeriod": true
    });
    let paid = wb_post(client, &cookie, "/billing/meter/get-user-resource-paid-packages", paid_body)
        .await
        .unwrap_or(Value::Null);
    let free = wb_post(client, &cookie, "/billing/meter/get-user-resource-free-packages", free_body)
        .await
        .unwrap_or(Value::Null);

    let now = now_secs();
    let billing = build_billing(&summary, &paid, &free, now);
    save_billing(data_dir, &billing);
    Ok(billing)
}

pub fn save_error_billing(data_dir: &Path, prev: &WbBilling, msg: &str) -> WbBilling {
    let mut next = prev.clone();
    next.error = Some(msg.to_string());
    if msg.contains("登录态已失效") || msg.contains("尚未登录") {
        next.logged_in = false;
        clear_session(data_dir);
    }
    save_billing(data_dir, &next);
    next
}

// ================= 登录窗口（复用 CDP 浏览器） =================

pub fn open_login_window(data_dir: &Path) -> Result<(Child, u16), String> {
    let exe = cdp::find_browser_exe()
        .ok_or_else(|| "未检测到 Edge 或 Chrome 浏览器，请先安装其中之一".to_string())?;
    let port = cdp::free_local_port()?;
    let profile_dir = data_dir.join("wb_browser_profile");
    fs::create_dir_all(&profile_dir).map_err(|e| format!("创建 WorkBuddy 登录配置目录失败: {e}"))?;

    let mut cmd = Command::new(&exe);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-allow-origins=*")
        .arg("--disable-component-update")
        .arg("--disable-background-networking")
        .arg("--disable-sync")
        .arg("--disable-extensions")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--window-size=1120,820")
        .arg(WB_LOGIN_URL)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 WorkBuddy 登录窗口失败: {e}"))?;
    Ok((child, port))
}

pub async fn probe_login(port: u16) -> bool {
    let Ok(ws) = cdp::find_page_ws_on_port(port, &["www.workbuddy.cn", "workbuddy.cn"]).await else {
        return false;
    };
    let Ok(mut client) = cdp::MiniCdpClient::connect(&ws).await else {
        return false;
    };
    let res = client
        .call(
            "Runtime.evaluate",
            json!({
                "expression": PROBE_JS,
                "awaitPromise": true,
                "returnByValue": true
            }),
            Duration::from_secs(8),
        )
        .await;
    client.close().await;
    let Ok(res) = res else { return false };
    let raw = res
        .get("result")
        .and_then(|r| r.get("result"))
        .and_then(|r| r.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let Ok(v) = serde_json::from_str::<Value>(raw) else {
        return false;
    };
    v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false)
}

pub async fn capture_cookies(port: u16) -> Result<Vec<WbCookie>, String> {
    let ws = cdp::find_page_ws_on_port(port, &["www.workbuddy.cn", "workbuddy.cn"]).await?;
    let mut client = cdp::MiniCdpClient::connect(&ws).await?;
    let all = cdp::get_all_cookie_objects(&mut client).await;
    let mut cookies: Vec<WbCookie> = Vec::new();
    for ck in &all {
        let name = ck.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let value = ck.get("value").and_then(|v| v.as_str()).unwrap_or("");
        let domain = ck.get("domain").and_then(|v| v.as_str()).unwrap_or("");
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let dom = domain.trim_start_matches('.').to_ascii_lowercase();
        let keep = dom == "workbuddy.cn"
            || dom.ends_with(".workbuddy.cn")
            || dom == "codebuddy.cn"
            || dom.ends_with(".codebuddy.cn");
        if !keep {
            continue;
        }
        cookies.push(WbCookie {
            name: name.to_string(),
            value: value.to_string(),
            path: ck.get("path").and_then(|v| v.as_str()).unwrap_or("/").to_string(),
            domain: dom,
        });
    }
    // 兜底：若全量接口无结果，按常见路径再取一次（包含 /billing，避免漏掉 Path 受限的 session）
    if cookies.is_empty() {
        let map = cdp::get_cookies_map(
            &mut client,
            &[
                "https://www.workbuddy.cn/",
                "https://www.workbuddy.cn/profile/plans-usage",
                "https://www.workbuddy.cn/billing/meter/get-user-resource-summary",
            ],
        )
        .await;
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                if !k.is_empty() && !val.is_empty() {
                    cookies.push(WbCookie {
                        name: k,
                        value: val.to_string(),
                        path: "/".to_string(),
                        domain: "www.workbuddy.cn".to_string(),
                    });
                }
            }
        }
    }
    client.close().await;
    if cookies.is_empty() {
        return Err("未捕获到 WorkBuddy 登录 Cookie，请在登录窗口完成登录后再关闭".to_string());
    }
    Ok(cookies)
}

pub fn save_captured_cookies(data_dir: &Path, cookies: &[WbCookie]) -> Result<(), String> {
    save_session(data_dir, cookies)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paid_account(id: &str, name: &str, code: &str, total: f64, remain: f64, end_ms: i64) -> Value {
        json!({
            "ResourceId": id,
            "PackageName": name,
            "PackageCode": code,
            "CapacitySizePrecise": total,
            "CapacityRemainPrecise": remain,
            "DeductionEndTime": end_ms,
            "AutoRenewFlag": 1
        })
    }

    #[test]
    fn parse_summary_and_packages_totals() {
        let now = 1_800_000_000.0;
        let summary = json!({
            "Packages": [
                {"PackageCode": "TCACA_code_002_AkiJS3ZHF5", "CycleTotalCapacity": 1000.0, "CycleRemainCapacity": 680.0, "CycleUsedCapacity": 320.0},
                {"PackageCode": "TCACA_code_001_PqouKr6QWV", "CycleTotalCapacity": 100.0, "CycleRemainCapacity": 20.0, "CycleUsedCapacity": 80.0}
            ],
            "SubscriptionPackageCode": "TCACA_code_002_AkiJS3ZHF5",
            "SubscriptionPackageName": "专业版月卡",
            "IsPaidUser": true
        });
        let paid = json!({
            "Accounts": [
                paid_account("r1", "专业版月卡", "TCACA_code_002_AkiJS3ZHF5", 1000.0, 680.0, ((now + 3.0 * 86400.0) * 1000.0) as i64)
            ]
        });
        let free = json!({
            "Accounts": [
                paid_account("r2", "免费额度", "TCACA_code_001_PqouKr6QWV", 100.0, 20.0, ((now + 20.0 * 86400.0) * 1000.0) as i64)
            ]
        });
        let b = build_billing(&summary, &paid, &free, now);
        assert!(b.logged_in);
        assert_eq!(b.plan_name, "专业版月卡");
        assert!((b.total - 1100.0).abs() < 1e-6, "total {}", b.total);
        assert!((b.remaining - 700.0).abs() < 1e-6, "remain {}", b.remaining);
        assert!((b.used - 400.0).abs() < 1e-6, "used {}", b.used);
        assert_eq!(b.packages.len(), 2);
        let near = b.nearest_expire_at.unwrap();
        assert!((near - (now + 3.0 * 86400.0)).abs() < 2.0);
        assert!(b.packages[0].auto_renew);
    }

    #[test]
    fn parse_slice_and_cycle_packages_and_fallbacks() {
        let now = 1_800_000_000.0;
        let summary = json!({ "Packages": [], "IsPaidUser": false });
        let free = json!({
            "Accounts": [
                {
                    "ResourceId": "s1",
                    "PackageName": "免费额度",
                    "PackageCode": "TCACA_code_001_PqouKr6QWV",
                    "CapacityType": 4,
                    "SlicePeriodUsageDetails": [{"SlicePeriodCapacitySizePrecise": 50.0, "SlicePeriodCapacityRemainPrecise": 45.0}],
                    "CycleEndTime": "2026-12-31 23:59:59"
                },
                {
                    "ResourceId": "s2",
                    "PackageCode": "TCACA_code_006_DbXS0lrypC",
                    "CapacityType": 0,
                    "CycleCapacitySizePrecise": 200.0,
                    "CycleCapacityRemainPrecise": 50.0,
                    "CycleEndTime": "2027-01-15 00:00:00"
                }
            ]
        });
        let b = build_billing(&summary, &Value::Null, &free, now);
        assert!((b.total - 250.0).abs() < 1e-6, "total {}", b.total);
        assert!((b.remaining - 95.0).abs() < 1e-6, "remain {}", b.remaining);
        let slice = b.packages.iter().find(|p| p.package_code.ends_with("001_PqouKr6QWV")).unwrap();
        assert!((slice.total - 50.0).abs() < 1e-6);
        assert!((slice.remaining - 45.0).abs() < 1e-6);
        assert!(slice.expire_at.is_some());
        let gift = b.packages.iter().find(|p| p.package_code.ends_with("006_DbXS0lrypC")).unwrap();
        assert_eq!(gift.name, "赠送额度");
        assert!((gift.used - 150.0).abs() < 1e-6);
    }

    #[test]
    fn auth_error_detection_and_time_parse() {
        let v = json!({"error": "invalid_token", "data": {"msg": "登录态已失效"}});
        assert!(auth_error(401, &v).is_some());
        assert!(auth_error(200, &v).is_some());
        let ok = json!({"code": 0, "data": {"Packages": []}});
        assert!(auth_error(200, &ok).is_none());
        assert!(parse_time_value(&json!("2026-12-31 23:59:59")).is_some());
        assert!(parse_time_value(&json!(1798732799000i64)).is_some());
        assert!(parse_time_value(&json!("")).is_none());
    }
}
