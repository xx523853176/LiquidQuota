//! WorkBuddy 云端账单（路线 A）：通过网页账号 Cookie 重放只读账单接口，
//! 获取积分余额与各批次到期时间。仅读取，不进行任何购买/领取/修改操作。

use crate::cdp;
use crate::config::atomic_write_json;
use crate::providers::google_web as api_client;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

pub const WB_ORIGIN: &str = "https://www.workbuddy.cn";
const WB_LOGIN_URL: &str = "https://www.workbuddy.cn/profile/plans-usage";
pub(crate) const SESSION_FILE: &str = "wb_billing_session.json";
const CACHE_FILE: &str = "wb_billing.json";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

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
    /// 周期基础包的本周期下次刷新时间（如月度刷新 CycleEndTime + 1s），非周期包为 None
    pub reset_at: Option<f64>,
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
    /// nearest_expire_at 对应的是否为周期刷新时间（true=刷新，false=到期）
    pub nearest_is_reset: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SavedWbReq {
    pub url: String,
    pub method: String,
    pub headers: Value,
    pub post_data: Option<String>,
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

fn deserialize_cookies_flex<'de, D>(deserializer: D) -> Result<HashMap<String, String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Value::deserialize(deserializer)?;
    match &val {
        Value::Object(_) => Ok(api_client::read_cookies_map(Some(&val))),
        Value::Array(arr) => {
            let mut list: Vec<WbCookie> = arr
                .iter()
                .filter_map(|item| serde_json::from_value::<WbCookie>(item.clone()).ok())
                .filter(|c| !c.name.is_empty() && !c.value.is_empty())
                .collect();
            // Path 较浅的先写入，较深的覆盖，保证受限 Path Cookie 在 Map 中优先
            list.sort_by_key(|c| c.path.len());
            let mut map = HashMap::new();
            for c in list {
                map.insert(c.name, c.value);
            }
            Ok(map)
        }
        _ => Ok(HashMap::new()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WbSession {
    pub saved_at: f64,
    pub summary_req: Option<SavedWbReq>,
    pub paid_req: Option<SavedWbReq>,
    pub free_req: Option<SavedWbReq>,
    #[serde(deserialize_with = "deserialize_cookies_flex")]
    pub cookies: HashMap<String, String>,
    pub cookie_header: String,
}

pub enum WbLoginOutcome {
    Captured(WbBilling),
    Cancelled,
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
    let mut billing = serde_json::from_str::<WbBilling>(&text).unwrap_or_default();
    // Historical balances survive a local sign-out, authentication does not.
    billing.logged_in &= has_saved_session(data_dir);
    billing
}

pub fn has_saved_session(data_dir: &Path) -> bool {
    load_session(data_dir).is_some()
}

fn save_billing(data_dir: &Path, billing: &WbBilling) {
    let _ = atomic_write_json(&cache_path(data_dir), billing);
    crate::quota_log::forecast::record_billing(data_dir, billing);
}

fn load_session(data_dir: &Path) -> Option<WbSession> {
    let text = fs::read_to_string(session_path(data_dir)).ok()?;
    let mut sess = serde_json::from_str::<WbSession>(&text).ok()?;
    if sess.cookies.is_empty() && !sess.cookie_header.trim().is_empty() {
        sess.cookies = parse_cookie_header_to_map(&sess.cookie_header);
    }
    if sess.cookies.is_empty()
        && sess.cookie_header.trim().is_empty()
        && sess.summary_req.is_none()
    {
        None
    } else {
        Some(sess)
    }
}

fn save_session_struct(data_dir: &Path, sess: &WbSession) -> Result<(), String> {
    atomic_write_json(&session_path(data_dir), sess)
}

pub fn clear_session(data_dir: &Path) {
    let _ = fs::remove_file(session_path(data_dir));
}

fn parse_cookie_header_to_map(header: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    // 倒序解析：cookie_header 中靠前的是更深 Path，最后覆盖进 HashMap
    for part in header.split(';').rev() {
        if let Some((k, v)) = part.trim().split_once('=') {
            let name = k.trim();
            let val = v.trim();
            if !name.is_empty() && !val.is_empty() {
                map.insert(name.to_string(), val.to_string());
            }
        }
    }
    map
}

fn count_cookie_pairs(header: &str) -> usize {
    header
        .split(';')
        .filter(|part| {
            part.trim()
                .split_once('=')
                .map(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
                .unwrap_or(false)
        })
        .count()
}

fn build_cookies_from_list(list: &[WbCookie]) -> (HashMap<String, String>, String) {
    let mut valid: Vec<&WbCookie> = list
        .iter()
        .filter(|c| !c.name.is_empty() && !c.value.is_empty())
        .collect();
    // 1) cookie_header：Path 更深的排在前面，按 (name, value) 去重，保留同名不同 Path
    valid.sort_by(|a, b| {
        b.path
            .len()
            .cmp(&a.path.len())
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut parts = Vec::new();
    for c in &valid {
        if seen.insert((c.name.as_str(), c.value.as_str())) {
            parts.push(format!("{}={}", c.name, c.value));
        }
    }
    let header = parts.join("; ");

    // 2) HashMap：Path 浅的先插、深的覆盖，供 exec_saved_req 与 Set-Cookie 续期使用
    valid.sort_by_key(|c| c.path.len());
    let mut map = HashMap::new();
    for c in valid {
        map.insert(c.name.clone(), c.value.clone());
    }
    (map, header)
}

fn refresh_cookie_header_from_map(existing: &str, cookies: &HashMap<String, String>) -> String {
    if existing.trim().is_empty() {
        return cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ");
    }
    let mut seen = HashSet::new();
    let mut parts = Vec::new();
    for part in existing.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            let name = k.trim();
            let val = v.trim();
            if name.is_empty() || val.is_empty() {
                continue;
            }
            let next_val = if !seen.contains(name) {
                cookies.get(name).map(|s| s.as_str()).unwrap_or(val)
            } else {
                val
            };
            seen.insert(name.to_string());
            parts.push(format!("{name}={next_val}"));
        }
    }
    for (k, v) in cookies {
        if !seen.contains(k) && !k.is_empty() && !v.is_empty() {
            parts.push(format!("{k}={v}"));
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
        "ExpireTime",
        "EndTime",
        "CycleEndTime",
    ] {
        if let Some(v) = p.get(key) {
            if let Some(t) = parse_time_value(v) {
                return Some(t);
            }
        }
    }
    None
}

fn is_cycle_package(p: &Value) -> bool {
    let cap_type = field_num_zero(p, &["CapacityType"]);
    if (cap_type - 4.0).abs() < 0.5 {
        return true;
    }
    let cycle_total = field_num(
        p,
        &[
            "CycleCapacitySizePrecise",
            "CycleCapacitySize",
            "CycleTotalCapacity",
        ],
    )
    .unwrap_or(0.0);
    cycle_total > 0.0
}

fn normalize_cycle_end_to_reset(raw: &Value, ts: f64) -> f64 {
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.ends_with("23:59:59") {
            return ts + 1.0;
        }
    }
    ts
}

fn parse_reset_at(p: &Value) -> Option<f64> {
    if !is_cycle_package(p) {
        return None;
    }
    if let Some(v) = p.get("CycleEndTime") {
        if let Some(t) = parse_time_value(v) {
            return Some(normalize_cycle_end_to_reset(v, t));
        }
    }
    if let Some(slice) = p
        .get("SlicePeriodUsageDetails")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
    {
        for key in ["SlicePeriodEndTime", "EndTime", "CycleEndTime"] {
            if let Some(v) = slice.get(key) {
                if let Some(t) = parse_time_value(v) {
                    return Some(normalize_cycle_end_to_reset(v, t));
                }
            }
        }
    }
    None
}

fn effective_deadline(p: &WbPackage) -> Option<(f64, bool)> {
    match (p.reset_at, p.expire_at) {
        (Some(r), Some(e)) => {
            if r <= e {
                Some((r, true))
            } else {
                Some((e, false))
            }
        }
        (Some(r), None) => Some((r, true)),
        (None, Some(e)) => Some((e, false)),
        (None, None) => None,
    }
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
                reset_at: parse_reset_at(p),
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
                reset_at: parse_reset_at(p),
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
                && e.reset_at.map(|x| x.round() as i64) == p.reset_at.map(|x| x.round() as i64)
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
        let ta = effective_deadline(a).map(|(t, _)| t).unwrap_or(f64::MAX);
        let tb = effective_deadline(b).map(|(t, _)| t).unwrap_or(f64::MAX);
        ta.partial_cmp(&tb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.remaining
                    .partial_cmp(&a.remaining)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    let nearest_pair = display_pkgs
        .iter()
        .filter(|p| p.remaining > 0.01)
        .filter_map(effective_deadline)
        .filter(|(t, _)| *t > now - 300.0)
        .fold(None::<(f64, bool)>, |acc, item| match acc {
            None => Some(item),
            Some(cur) if item.0 < cur.0 => Some(item),
            Some(cur) => Some(cur),
        });
    let nearest_expire_at = nearest_pair.map(|(t, _)| t);
    let nearest_is_reset = nearest_pair.map(|(_, is_rst)| is_rst).unwrap_or(false);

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
        nearest_is_reset,
        error: None,
    }
}

fn is_invalid_token_value(v: &Value) -> bool {
    if v.get("error").is_some() {
        return true;
    }
    let code_str = v.get("code").and_then(|c| c.as_str()).unwrap_or("");
    let msg_str = v
        .get("msg")
        .or_else(|| v.get("message"))
        .or_else(|| v.get("data").and_then(|d| d.get("msg")))
        .and_then(|m| m.as_str())
        .unwrap_or("");
    let combined = format!("{code_str} {msg_str}").to_ascii_lowercase();
    combined.contains("invalid_token")
        || combined.contains("unauthorized")
        || combined.contains("token expired")
        || combined.contains("登录态已失效")
        || combined.contains("未登录")
}

fn auth_error(status: u16, v: &Value) -> Option<String> {
    let server_msg = v
        .get("data")
        .and_then(|d| d.get("msg"))
        .or_else(|| v.get("msg"))
        .or_else(|| v.get("message"))
        .and_then(|m| m.as_str())
        .filter(|s| !s.trim().is_empty());
    if status == 401 || status == 403 || is_invalid_token_value(v) {
        let detail = server_msg
            .map(|m| format!("：{m}"))
            .unwrap_or_default();
        return Some(format!(
            "WorkBuddy 登录态已失效{detail}，请在设置中重新登录 WorkBuddy 账号"
        ));
    }
    None
}

fn validate_wb_response(
    status: u16,
    body: &str,
    require_data_field: bool,
) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body)
        .map_err(|e| format!("WorkBuddy 账单响应非有效 JSON (HTTP {status}): {e}"))?;
    if let Some(msg) = auth_error(status, &v) {
        return Err(msg);
    }
    if !(200..300).contains(&status) {
        return Err(format!("WorkBuddy 账单接口 HTTP {status}"));
    }
    if let Some(code_val) = v.get("code") {
        if let Some(code) = code_val.as_i64() {
            if code != 0 {
                let msg = v
                    .get("msg")
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("");
                return Err(format!("WorkBuddy 账单接口返回 code={code} {msg}").trim().to_string());
            }
        } else if let Some(cs) = code_val.as_str() {
            let low = cs.trim().to_ascii_lowercase();
            if !low.is_empty() && low != "0" && low != "ok" && low != "success" {
                let msg = v
                    .get("msg")
                    .or_else(|| v.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("");
                return Err(format!("WorkBuddy 账单接口返回 code={cs} {msg}").trim().to_string());
            }
        }
    }
    if let Some(data) = v.get("data").filter(|d| d.is_object()) {
        return Ok(data.clone());
    }
    if !require_data_field && (v.get("Packages").is_some() || v.get("Accounts").is_some()) {
        return Ok(v);
    }
    Err("WorkBuddy 账单响应缺少 data 对象".to_string())
}

fn default_wb_req(path: &str, body: Value) -> Value {
    json!({
        "url": format!("{WB_ORIGIN}{path}"),
        "method": "POST",
        "headers": {
            "Content-Type": "application/json",
            "Accept": "application/json, text/plain, */*",
            "X-Client-Platform": "web",
            "Language": "zh-CN",
            "Accept-Language": "zh",
            "Origin": WB_ORIGIN,
            "Referer": WB_LOGIN_URL,
            "User-Agent": UA
        },
        "post_data": body.to_string()
    })
}

fn should_retry_with_cookie_fallback(status: u16, body: &str, cookie_header_fallback: &str) -> bool {
    if cookie_header_fallback.trim().is_empty() || count_cookie_pairs(cookie_header_fallback) == 0 {
        return false;
    }
    if status == 401 || status == 403 {
        return true;
    }
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| auth_error(status, &v))
        .is_some()
}

async fn exec_wb_req_with_fallback(
    client_lock: &Arc<AsyncMutex<reqwest::Client>>,
    req_val: &Value,
    cookies: &mut HashMap<String, String>,
    cookie_header_fallback: &str,
) -> Result<(u16, String, bool), String> {
    let has_exact_header = !cookie_header_fallback.trim().is_empty()
        && count_cookie_pairs(cookie_header_fallback) > 0;
    if has_exact_header {
        let effective_cookie = refresh_cookie_header_from_map(cookie_header_fallback, cookies);
        let mut req_with_header = req_val.clone();
        if let Some(obj) = req_with_header.as_object_mut() {
            let headers = obj.entry("headers").or_insert_with(|| json!({}));
            if let Some(hobj) = headers.as_object_mut() {
                let stale_keys: Vec<String> = hobj
                    .keys()
                    .filter(|k| k.eq_ignore_ascii_case("cookie"))
                    .cloned()
                    .collect();
                for k in stale_keys {
                    hobj.remove(&k);
                }
                hobj.insert("Cookie".to_string(), Value::String(effective_cookie));
            }
        }
        let mut temp_map = HashMap::new();
        let (status, text, changed) =
            api_client::exec_saved_req(client_lock, &req_with_header, &mut temp_map, WB_ORIGIN)
                .await?;
        if changed {
            for (k, v) in temp_map {
                cookies.insert(k, v);
            }
        }
        if should_retry_with_cookie_fallback(status, &text, cookie_header_fallback)
            && !cookies.is_empty()
        {
            if let Ok((st2, txt2, ch2)) =
                api_client::exec_saved_req(client_lock, req_val, cookies, WB_ORIGIN).await
            {
                return Ok((st2, txt2, changed || ch2));
            }
        }
        return Ok((status, text, changed));
    }

    api_client::exec_saved_req(client_lock, req_val, cookies, WB_ORIGIN).await
}

pub async fn fetch_billing(
    client_lock: &Arc<AsyncMutex<reqwest::Client>>,
    data_dir: &Path,
    progress: crate::sync_progress::Reporter,
) -> Result<WbBilling, String> {
    progress("wb", "检查登录");
    let Some(mut sess) = load_session(data_dir) else {
        return Err("尚未登录 WorkBuddy 账号".to_string());
    };
    let mut cookies = sess.cookies.clone();
    if cookies.is_empty() && !sess.cookie_header.trim().is_empty() {
        cookies = parse_cookie_header_to_map(&sess.cookie_header);
    }
    if cookies.is_empty() && sess.summary_req.is_none() {
        return Err("WorkBuddy 登录会话为空".to_string());
    }

    let summary_req_val = match sess.summary_req.as_ref() {
        Some(r) => serde_json::to_value(r).map_err(|e| format!("序列化 summary 请求失败: {e}"))?,
        None => default_wb_req("/billing/meter/get-user-resource-summary", json!({})),
    };
    let paid_req_val = match sess.paid_req.as_ref() {
        Some(r) => serde_json::to_value(r).unwrap_or_else(|_| Value::Null),
        None => default_wb_req(
            "/billing/meter/get-user-resource-paid-packages",
            json!({
                "PageNumber": 1,
                "PageSize": 100,
                "PackageCodes": PAID_CODES,
                "Status": [0, 3],
                "IsDisplayTotalInfo": true,
                "NeedRenewInfo": true
            }),
        ),
    };
    let free_req_val = match sess.free_req.as_ref() {
        Some(r) => serde_json::to_value(r).unwrap_or_else(|_| Value::Null),
        None => default_wb_req(
            "/billing/meter/get-user-resource-free-packages",
            json!({
                "PageNumber": 1,
                "PageSize": 100,
                "PackageCodes": FREE_CODES,
                "Status": [0, 3],
                "IsDisplayTotalInfo": true,
                "OnlyValidPeriod": true
            }),
        ),
    };

    progress("wb", "读取积分余额");
    let (sum_status, sum_text, mut any_cookies_changed) = exec_wb_req_with_fallback(
        client_lock,
        &summary_req_val,
        &mut cookies,
        &sess.cookie_header,
    )
    .await
    .map_err(|e| format!("请求 WorkBuddy 账单失败: {e}"))?;
    let summary = validate_wb_response(sum_status, &sum_text, false)?;

    let paid = if paid_req_val.is_object() {
        progress("wb", "读取付费批次");
        match exec_wb_req_with_fallback(
            client_lock,
            &paid_req_val,
            &mut cookies,
            &sess.cookie_header,
        )
        .await
        {
            Ok((st, txt, changed)) => {
                any_cookies_changed |= changed;
                validate_wb_response(st, &txt, false).unwrap_or(Value::Null)
            }
            Err(_) => Value::Null,
        }
    } else {
        Value::Null
    };

    let free = if free_req_val.is_object() {
        progress("wb", "读取赠送批次");
        match exec_wb_req_with_fallback(
            client_lock,
            &free_req_val,
            &mut cookies,
            &sess.cookie_header,
        )
        .await
        {
            Ok((st, txt, changed)) => {
                any_cookies_changed |= changed;
                validate_wb_response(st, &txt, false).unwrap_or(Value::Null)
            }
            Err(_) => Value::Null,
        }
    } else {
        Value::Null
    };

    if any_cookies_changed {
        sess.cookie_header = refresh_cookie_header_from_map(&sess.cookie_header, &cookies);
        sess.cookies = cookies;
        sess.saved_at = now_secs();
        let _ = save_session_struct(data_dir, &sess);
    }

    let now = now_secs();
    let billing = build_billing(&summary, &paid, &free, now);
    save_billing(data_dir, &billing);
    Ok(billing)
}

pub fn save_error_billing(data_dir: &Path, prev: &WbBilling, msg: &str) -> WbBilling {
    let mut next = prev.clone();
    next.error = Some(msg.to_string());
    if msg.contains("登录态已失效") || msg.contains("尚未登录") || msg.contains("会话为空") {
        next.logged_in = false;
        clear_session(data_dir);
    }
    save_billing(data_dir, &next);
    next
}

// ================= 登录窗口（复用 CDP 浏览器 + 真抓包） =================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WbEndpointKind {
    Summary,
    Paid,
    Free,
}

#[derive(Debug, Clone)]
struct PendingWbReq {
    kind: WbEndpointKind,
    req: SavedWbReq,
    has_post_data: bool,
    status: Option<u16>,
    finished: bool,
}

fn classify_wb_endpoint(url: &str) -> Option<WbEndpointKind> {
    if url.contains("get-user-resource-summary") {
        Some(WbEndpointKind::Summary)
    } else if url.contains("get-user-resource-paid-packages") {
        Some(WbEndpointKind::Paid)
    } else if url.contains("get-user-resource-free-packages") {
        Some(WbEndpointKind::Free)
    } else {
        None
    }
}

pub fn open_login_window(data_dir: &Path) -> Result<(Child, u16), String> {
    let exe = cdp::find_browser_exe()
        .ok_or_else(|| "未检测到 Edge 或 Chrome 浏览器，请先安装其中之一".to_string())?;
    let port = cdp::free_local_port()?;
    let profile_dir = data_dir.join("wb_browser_profile");
    fs::create_dir_all(&profile_dir).map_err(|e| format!("创建 WorkBuddy 登录配置目录失败: {e}"))?;
    cdp::cleanup_profile_browsers(&profile_dir);
    std::thread::sleep(Duration::from_millis(150));

    let mut cmd = Command::new(&exe);
    cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-allow-origins=*")
        .arg("--disable-component-update")
        .arg("--disable-background-networking")
        .arg("--disable-background-mode")
        .arg("--disable-sync")
        .arg("--disable-extensions")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--new-window")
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

async fn capture_cookies_from_cdp(cdp: &mut cdp::MiniCdpClient) -> (HashMap<String, String>, String) {
    let all = cdp::get_all_cookie_objects(cdp).await;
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
    if cookies.is_empty() {
        let map = cdp::get_cookies_map(
            cdp,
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
    build_cookies_from_list(&cookies)
}

fn build_wb_trigger_fetch_js() -> String {
    let paid_body = json!({
        "PageNumber": 1,
        "PageSize": 100,
        "PackageCodes": PAID_CODES,
        "Status": [0, 3],
        "IsDisplayTotalInfo": true,
        "NeedRenewInfo": true
    })
    .to_string();
    let free_body = json!({
        "PageNumber": 1,
        "PageSize": 100,
        "PackageCodes": FREE_CODES,
        "Status": [0, 3],
        "IsDisplayTotalInfo": true,
        "OnlyValidPeriod": true
    })
    .to_string();
    let paid_lit = serde_json::to_string(&paid_body).unwrap_or_else(|_| "\"{}\"".to_string());
    let free_lit = serde_json::to_string(&free_body).unwrap_or_else(|_| "\"{}\"".to_string());
    format!(
        r#"(() => {{
  const opts = (b) => ({{
    method: 'POST',
    credentials: 'include',
    headers: {{ 'Content-Type': 'application/json', 'X-Client-Platform': 'web' }},
    body: b
  }});
  try {{ fetch('/billing/meter/get-user-resource-summary', opts('{{}}')); }} catch (e) {{}}
  try {{ fetch('/billing/meter/get-user-resource-paid-packages', opts({paid_lit})); }} catch (e) {{}}
  try {{ fetch('/billing/meter/get-user-resource-free-packages', opts({free_lit})); }} catch (e) {{}}
  return true;
}})()"#
    )
}

fn pick_wb_target(pages: &[(String, String)]) -> Option<(String, String)> {
    pages
        .iter()
        .find(|(u, _)| u.contains("workbuddy.cn/profile/plans-usage"))
        .or_else(|| pages.iter().find(|(u, _)| u.contains("workbuddy.cn")))
        .cloned()
}

async fn is_wb_login_cancelled(child: &mut Child, port: u16) -> bool {
    if matches!(child.try_wait(), Ok(Some(_))) {
        let has_pages = cdp::fetch_page_targets(port)
            .await
            .map(|pages| !pages.is_empty())
            .unwrap_or(false);
        return !has_pages;
    }
    false
}

pub async fn watch_and_capture_billing<F>(
    mut child: Child,
    port: u16,
    data_dir: &Path,
    on_status: F,
) -> Result<WbLoginOutcome, String>
where
    F: Fn(&str),
{
    let overall_deadline = Instant::now() + Duration::from_secs(900);

    while Instant::now() < overall_deadline {
        if is_wb_login_cancelled(&mut child, port).await {
            return Ok(WbLoginOutcome::Cancelled);
        }

        let Some(pages) = cdp::fetch_page_targets(port).await else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        let Some((init_url, ws_url)) = pick_wb_target(&pages) else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };

        let Ok(mut cdp_client) = cdp::MiniCdpClient::connect(&ws_url).await else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        let _ = cdp_client
            .call("Network.enable", json!({}), Duration::from_secs(3))
            .await;

        let mut pending: HashMap<String, PendingWbReq> = HashMap::new();
        let mut extra_headers_by_rid: HashMap<String, Value> = HashMap::new();
        let mut exact_cookie_header: Option<String> = None;
        let mut captured_summary: Option<(SavedWbReq, Value)> = None;
        let mut captured_paid: Option<(SavedWbReq, Value)> = None;
        let mut captured_free: Option<(SavedWbReq, Value)> = None;
        let mut summary_captured_at: Option<Instant> = None;

        let mut triggered_fetch_once = false;
        let mut reloaded_once = false;
        let mut navigated_to_plans_once = false;
        let mut navigating_emitted = false;
        let mut plans_page_since = if init_url.contains("workbuddy.cn/profile/plans-usage")
            && !init_url.contains("/login")
        {
            navigating_emitted = true;
            on_status("navigating");
            Some(Instant::now())
        } else {
            None
        };
        let mut wb_other_page_since = if init_url.contains("workbuddy.cn")
            && !init_url.contains("/login")
            && !init_url.contains("workbuddy.cn/profile/plans-usage")
        {
            navigating_emitted = true;
            on_status("navigating");
            Some(Instant::now())
        } else {
            None
        };
        let mut last_target_check = Instant::now();

        loop {
            if is_wb_login_cancelled(&mut child, port).await {
                cdp_client.close().await;
                return Ok(WbLoginOutcome::Cancelled);
            }
            if Instant::now() >= overall_deadline {
                cdp_client.close().await;
                return Ok(WbLoginOutcome::Cancelled);
            }

            if cdp_client.pump_events(Duration::from_millis(200)).await.is_err() {
                break;
            }

            let events = std::mem::take(&mut cdp_client.events);
            let mut finished_ids: Vec<String> = Vec::new();
            for ev in events {
                let method = ev.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let Some(params) = ev.get("params") else {
                    continue;
                };
                let Some(rid) = params.get("requestId").and_then(|v| v.as_str()) else {
                    continue;
                };
                match method {
                    "Network.requestWillBeSent" => {
                        let Some(req) = params.get("request") else {
                            continue;
                        };
                        let url = req.get("url").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(kind) = classify_wb_endpoint(url) else {
                            extra_headers_by_rid.remove(rid);
                            continue;
                        };
                        let has_post_data = req
                            .get("hasPostData")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let mut saved = SavedWbReq {
                            url: url.to_string(),
                            method: req
                                .get("method")
                                .and_then(|v| v.as_str())
                                .unwrap_or("POST")
                                .to_string(),
                            headers: req.get("headers").cloned().unwrap_or_else(|| json!({})),
                            post_data: req
                                .get("postData")
                                .and_then(|v| v.as_str())
                                .map(|s| s.to_string()),
                        };
                        if let Some(extra) = extra_headers_by_rid.remove(rid) {
                            if let Some(ck) = cdp::merge_cdp_extra_headers(&mut saved.headers, &extra) {
                                exact_cookie_header = Some(ck);
                            }
                        }
                        pending.insert(
                            rid.to_string(),
                            PendingWbReq {
                                kind,
                                req: saved,
                                has_post_data,
                                status: None,
                                finished: false,
                            },
                        );
                    }
                    "Network.requestWillBeSentExtraInfo" => {
                        let Some(extra_headers) = params.get("headers") else {
                            continue;
                        };
                        if let Some(entry) = pending.get_mut(rid) {
                            if let Some(ck) =
                                cdp::merge_cdp_extra_headers(&mut entry.req.headers, extra_headers)
                            {
                                exact_cookie_header = Some(ck);
                            }
                        } else if extra_headers.is_object() {
                            let buf = extra_headers_by_rid
                                .entry(rid.to_string())
                                .or_insert_with(|| json!({}));
                            let _ = cdp::merge_cdp_extra_headers(buf, extra_headers);
                        }
                    }
                    "Network.responseReceived" => {
                        if let Some(entry) = pending.get_mut(rid) {
                            entry.status = params
                                .get("response")
                                .and_then(|r| r.get("status"))
                                .and_then(|s| s.as_u64())
                                .map(|s| s as u16);
                        }
                    }
                    "Network.loadingFinished" => {
                        if let Some(entry) = pending.get_mut(rid) {
                            entry.finished = true;
                            finished_ids.push(rid.to_string());
                        }
                    }
                    _ => {}
                }
            }

            for rid in finished_ids {
                let Some(mut entry) = pending.remove(&rid) else {
                    continue;
                };
                if entry.status != Some(200) {
                    continue;
                }
                if entry.req.post_data.is_none() && entry.has_post_data {
                    if let Ok(pd_res) = cdp_client
                        .call(
                            "Network.getRequestPostData",
                            json!({ "requestId": rid }),
                            Duration::from_secs(2),
                        )
                        .await
                    {
                        if let Some(pd) = pd_res
                            .get("result")
                            .and_then(|r| r.get("postData"))
                            .and_then(|v| v.as_str())
                        {
                            entry.req.post_data = Some(pd.to_string());
                        }
                    }
                }
                let Ok(body_res) = cdp_client
                    .call(
                        "Network.getResponseBody",
                        json!({ "requestId": rid }),
                        Duration::from_secs(3),
                    )
                    .await
                else {
                    continue;
                };
                let body = cdp::extract_cdp_body(&body_res);
                let Ok(data) = validate_wb_response(200, &body, false) else {
                    continue;
                };
                match entry.kind {
                    WbEndpointKind::Summary => {
                        captured_summary = Some((entry.req, data));
                        if summary_captured_at.is_none() {
                            summary_captured_at = Some(Instant::now());
                            on_status("capturing");
                        }
                    }
                    WbEndpointKind::Paid => {
                        if captured_paid.is_none() {
                            captured_paid = Some((entry.req, data));
                        }
                    }
                    WbEndpointKind::Free => {
                        if captured_free.is_none() {
                            captured_free = Some((entry.req, data));
                        }
                    }
                }
            }

            if let Some(cap_at) = summary_captured_at {
                if (captured_paid.is_some() && captured_free.is_some())
                    || cap_at.elapsed() >= Duration::from_millis(1500)
                {
                    let (mut cookies_map, cdp_cookie_header) =
                        capture_cookies_from_cdp(&mut cdp_client).await;
                    let cookie_header =
                        if let Some(exact_ck) = exact_cookie_header.filter(|s| !s.trim().is_empty())
                        {
                            for (k, v) in parse_cookie_header_to_map(&exact_ck) {
                                cookies_map.insert(k, v);
                            }
                            exact_ck
                        } else {
                            cdp_cookie_header
                        };
                    cdp_client.close().await;
                    cdp::close_browser_on_port(port).await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    let _ = tauri::async_runtime::spawn_blocking(move || {
                        let _ = child.kill();
                        let _ = child.wait();
                    })
                    .await;

                    let (summary_req, summary_data) = captured_summary.unwrap();
                    let (paid_req, paid_data) = match captured_paid {
                        Some((r, d)) => (Some(r), d),
                        None => (None, Value::Null),
                    };
                    let (free_req, free_data) = match captured_free {
                        Some((r, d)) => (Some(r), d),
                        None => (None, Value::Null),
                    };

                    let sess = WbSession {
                        saved_at: now_secs(),
                        summary_req: Some(summary_req),
                        paid_req,
                        free_req,
                        cookies: cookies_map,
                        cookie_header,
                    };
                    on_status("verifying");
                    save_session_struct(data_dir, &sess)?;

                    let billing = build_billing(&summary_data, &paid_data, &free_data, now_secs());
                    crate::quota_log::forecast::boundary(data_dir, "wb", billing.updated_at);
                    save_billing(data_dir, &billing);
                    return Ok(WbLoginOutcome::Captured(billing));
                }
                continue;
            }

            if last_target_check.elapsed() >= Duration::from_millis(500) {
                last_target_check = Instant::now();
                if let Some(cur_pages) = cdp::fetch_page_targets(port).await {
                    let cur_entry = cur_pages.iter().find(|(_, ws)| ws == &ws_url);
                    let cur_url = cur_entry.map(|(u, _)| u.as_str()).unwrap_or("");
                    if cur_entry.is_none()
                        || (!cur_url.contains("workbuddy.cn")
                            && cur_pages.iter().any(|(u, _)| u.contains("workbuddy.cn")))
                    {
                        break;
                    }
                    if cur_url.contains("workbuddy.cn/profile/plans-usage")
                        && !cur_url.contains("/login")
                    {
                        if !navigating_emitted {
                            navigating_emitted = true;
                            on_status("navigating");
                        }
                        wb_other_page_since = None;
                        let since = plans_page_since.get_or_insert_with(Instant::now);
                        if !reloaded_once
                            && summary_captured_at.is_none()
                            && since.elapsed() >= Duration::from_secs_f64(1.5)
                        {
                            reloaded_once = true;
                            let _ = cdp_client
                                .call(
                                    "Page.reload",
                                    json!({ "ignoreCache": true }),
                                    Duration::from_secs(5),
                                )
                                .await;
                        }
                        if !triggered_fetch_once
                            && summary_captured_at.is_none()
                            && since.elapsed() >= Duration::from_secs_f64(4.0)
                        {
                            triggered_fetch_once = true;
                            let _ = cdp_client
                                .call(
                                    "Runtime.evaluate",
                                    json!({
                                        "expression": build_wb_trigger_fetch_js(),
                                        "awaitPromise": false,
                                        "returnByValue": false
                                    }),
                                    Duration::from_secs(3),
                                )
                                .await;
                        }
                    } else if cur_url.contains("workbuddy.cn") && !cur_url.contains("/login") {
                        plans_page_since = None;
                        let since = wb_other_page_since.get_or_insert_with(Instant::now);
                        if !navigated_to_plans_once
                            && summary_captured_at.is_none()
                            && since.elapsed() >= Duration::from_secs_f64(2.5)
                        {
                            navigated_to_plans_once = true;
                            if !navigating_emitted {
                                navigating_emitted = true;
                                on_status("navigating");
                            }
                            let _ = cdp_client
                                .call(
                                    "Page.navigate",
                                    json!({ "url": WB_LOGIN_URL }),
                                    Duration::from_secs(5),
                                )
                                .await;
                        }
                    } else {
                        plans_page_since = None;
                        wb_other_page_since = None;
                    }
                }
            }
        }
        cdp_client.close().await;
    }

    Ok(WbLoginOutcome::Cancelled)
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

        // 体验版周期刷新时间（CycleEndTime="2026-12-31 23:59:59" -> 2027-01-01 00:00:00）
        // 应独立于 8 年总有效期 DeductionEndTime，且排序优先于 01-19 奖励包
        let now_dec24 = parse_time_value(&json!("2026-12-24 22:00:00")).unwrap();
        let reward_exp = parse_time_value(&json!("2027-01-19 10:24:41")).unwrap();
        let expected_reset = parse_time_value(&json!("2027-01-01 00:00:00")).unwrap();
        let free_exp = json!({
            "Accounts": [
                {
                    "PackageName": "Buddy AI个人国内运营裂变包",
                    "PackageCode": "TCACA_code_007_nzdH5h4Nl0",
                    "CapacityType": 0,
                    "CapacitySizePrecise": "100",
                    "CapacityRemainPrecise": "100",
                    "DeductionEndTime": (reward_exp * 1000.0) as i64
                },
                {
                    "PackageName": "Buddy AI个人体验版",
                    "PackageCode": "TCACA_code_008_cfWoLwvjU4",
                    "CapacityType": 4,
                    "CycleStartTime": "2026-12-01 00:00:00",
                    "CycleEndTime": "2026-12-31 23:59:59",
                    "DeductionEndTime": 2055717231000_i64,
                    "CycleCapacitySizePrecise": "500",
                    "CycleCapacityRemainPrecise": "467.8"
                }
            ]
        });
        let b2 = build_billing(&summary, &Value::Null, &free_exp, now_dec24);
        assert_eq!(b2.packages.len(), 2);
        assert_eq!(b2.packages[0].name, "Buddy AI个人体验版");
        assert!((b2.packages[0].reset_at.unwrap() - expected_reset).abs() < 1.5);
        assert!(b2.packages[0].expire_at.unwrap() > 2_000_000_000.0);
        assert!(b2.packages[1].reset_at.is_none());
        assert!(b2.nearest_is_reset);
        assert!((b2.nearest_expire_at.unwrap() - expected_reset).abs() < 1.5);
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

    #[test]
    fn session_save_load_and_legacy_array_compat() {
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_wb_session_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        fs::create_dir_all(&tmp_root).unwrap();

        let (cookies_map, cookie_header) = build_cookies_from_list(&[
            WbCookie {
                name: "sid".to_string(),
                value: "root_val".to_string(),
                path: "/".to_string(),
                domain: "www.workbuddy.cn".to_string(),
            },
            WbCookie {
                name: "sid".to_string(),
                value: "billing_val".to_string(),
                path: "/billing".to_string(),
                domain: "www.workbuddy.cn".to_string(),
            },
            WbCookie {
                name: "uid".to_string(),
                value: "u123".to_string(),
                path: "/".to_string(),
                domain: "www.workbuddy.cn".to_string(),
            },
        ]);
        assert_eq!(cookies_map.get("sid").map(String::as_str), Some("billing_val"));
        assert!(cookie_header.starts_with("sid=billing_val"));
        assert!(cookie_header.contains("sid=root_val"));
        assert!(cookie_header.contains("uid=u123"));

        let sess = WbSession {
            saved_at: 1_800_000_000.0,
            summary_req: Some(SavedWbReq {
                url: "https://www.workbuddy.cn/billing/meter/get-user-resource-summary".to_string(),
                method: "POST".to_string(),
                headers: json!({"X-Client-Platform": "web", "Content-Type": "application/json"}),
                post_data: Some("{}".to_string()),
            }),
            paid_req: Some(SavedWbReq {
                url: "https://www.workbuddy.cn/billing/meter/get-user-resource-paid-packages".to_string(),
                method: "POST".to_string(),
                headers: json!({"Content-Type": "application/json"}),
                post_data: Some("{\"PageNumber\":1}".to_string()),
            }),
            free_req: None,
            cookies: cookies_map,
            cookie_header: cookie_header.clone(),
        };
        save_session_struct(&tmp_root, &sess).unwrap();
        assert!(has_saved_session(&tmp_root));
        let loaded = load_session(&tmp_root).unwrap();
        assert_eq!(
            loaded.summary_req.as_ref().unwrap().url,
            "https://www.workbuddy.cn/billing/meter/get-user-resource-summary"
        );
        assert_eq!(loaded.paid_req.as_ref().unwrap().post_data.as_deref(), Some("{\"PageNumber\":1}"));
        assert!(loaded.free_req.is_none());
        assert_eq!(loaded.cookies.get("uid").map(String::as_str), Some("u123"));
        assert_eq!(loaded.cookie_header, cookie_header);

        // 兼容旧版数组格式 cookies 的 wb_billing_session.json
        let legacy_json = json!({
            "saved_at": 1799999999.0,
            "cookies": [
                {"name": "tok", "value": "shallow", "path": "/", "domain": "www.workbuddy.cn"},
                {"name": "tok", "value": "deep", "path": "/billing", "domain": "www.workbuddy.cn"}
            ]
        });
        atomic_write_json(&session_path(&tmp_root), &legacy_json).unwrap();
        let legacy_loaded = load_session(&tmp_root).unwrap();
        assert_eq!(legacy_loaded.cookies.get("tok").map(String::as_str), Some("deep"));

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn validate_response_and_error_session_invalidation() {
        // 1) code == 0 与无 code 均可正确解析
        let with_code = r#"{"code":0,"data":{"Packages":[{"PackageCode":"TCACA_code_002_AkiJS3ZHF5","CycleTotalCapacity":500,"CycleRemainCapacity":300}]}}"#;
        let d1 = validate_wb_response(200, with_code, true).unwrap();
        assert!(d1.get("Packages").is_some());

        let no_code = r#"{"data":{"Accounts":[]}}"#;
        let d2 = validate_wb_response(200, no_code, true).unwrap();
        assert!(d2.get("Accounts").is_some());

        // 2) 拒绝 401/403、error 字段、invalid_token、非 0 code、缺 data
        assert!(validate_wb_response(401, r#"{"data":{"msg":"unauthorized"}}"#, true).is_err());
        assert!(validate_wb_response(200, r#"{"error":"invalid_token"}"#, true).is_err());
        assert!(validate_wb_response(200, r#"{"code":1001,"msg":"bad"}"#, true).is_err());
        assert!(validate_wb_response(200, r#"{"code":0}"#, true).is_err());
        assert!(validate_wb_response(200, "not-json", true).is_err());

        // 3) save_error_billing 在鉴权失效时清理会话并置 logged_in=false
        let tmp_root = std::env::temp_dir().join(format!(
            "gem_quota_wb_err_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_root);
        fs::create_dir_all(&tmp_root).unwrap();
        let sess = WbSession {
            saved_at: 1_800_000_000.0,
            cookies: HashMap::from([("sid".to_string(), "x".to_string())]),
            ..Default::default()
        };
        save_session_struct(&tmp_root, &sess).unwrap();
        assert!(has_saved_session(&tmp_root));
        let prev = WbBilling {
            logged_in: true,
            remaining: 100.0,
            ..Default::default()
        };
        let err_msg = auth_error(401, &json!({"error": "invalid_token"})).unwrap();
        let next = save_error_billing(&tmp_root, &prev, &err_msg);
        assert!(!next.logged_in);
        assert!(!has_saved_session(&tmp_root));

        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn extra_info_merge_cookie_fallback_and_top_level_validate() {
        // 1) merge_cdp_extra_headers：跳过 : 伪头、大小写覆盖旧键、提取 Cookie
        let mut base = json!({
            "User-Agent": "old-ua",
            "Cookie": "a=1",
            "Accept": "application/json"
        });
        let extra = json!({
            ":method": "POST",
            ":path": "/billing/meter/get-user-resource-summary",
            "user-agent": "new-ua",
            "cookie": "a=2; sid=xyz"
        });
        let ck = cdp::merge_cdp_extra_headers(&mut base, &extra);
        assert_eq!(ck.as_deref(), Some("a=2; sid=xyz"));
        let obj = base.as_object().unwrap();
        assert!(!obj.contains_key(":method"));
        assert!(!obj.contains_key(":path"));
        assert!(!obj.contains_key("User-Agent"));
        assert_eq!(obj.get("user-agent").and_then(|v| v.as_str()), Some("new-ua"));
        assert!(!obj.contains_key("Cookie"));
        assert_eq!(obj.get("cookie").and_then(|v| v.as_str()), Some("a=2; sid=xyz"));
        assert_eq!(obj.get("Accept").and_then(|v| v.as_str()), Some("application/json"));

        // 无 cookie 时返回 None
        let no_ck = cdp::merge_cdp_extra_headers(&mut base, &json!({"X-Test": "1"}));
        assert!(no_ck.is_none());

        // 2) HTTP 200 + invalid_token / 登录态已失效 触发 fallback 重试判定
        assert!(should_retry_with_cookie_fallback(
            200,
            r#"{"error":"invalid_token","msg":"登录态已失效"}"#,
            "sid=abc; uid=1"
        ));
        assert!(should_retry_with_cookie_fallback(401, "{}", "sid=abc"));
        assert!(!should_retry_with_cookie_fallback(
            200,
            r#"{"code":0,"data":{"Packages":[]}}"#,
            "sid=abc"
        ));
        assert!(!should_retry_with_cookie_fallback(401, "{}", "   "));

        // 3) require_data_field = false 兼容顶层直接含 Packages / Accounts
        let top_level = r#"{"Packages":[],"IsPaidUser":false}"#;
        assert!(validate_wb_response(200, top_level, true).is_err());
        let ok = validate_wb_response(200, top_level, false).unwrap();
        assert!(ok.get("Packages").is_some());

        // 4) Runtime.evaluate 主动触发 fetch 脚本包含三个只读接口、凭据与 PackageCodes
        let js = build_wb_trigger_fetch_js();
        assert!(js.contains("/billing/meter/get-user-resource-summary"));
        assert!(js.contains("/billing/meter/get-user-resource-paid-packages"));
        assert!(js.contains("/billing/meter/get-user-resource-free-packages"));
        assert!(js.contains("credentials: 'include'"));
        assert!(js.contains("X-Client-Platform"));
        assert!(js.contains(PAID_CODES[0]));
        assert!(js.contains(FREE_CODES[0]));
    }
}
