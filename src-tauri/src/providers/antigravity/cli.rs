//! Antigravity 官方 CLI (`agy usage --json`) 只读额度查询与缓存适配。
use crate::config::{AgyCache, AppConfig};
use crate::providers::cli::{query, Query as CliQuery};
use crate::providers::google_web::agy_cache_from_rows;
use crate::util::{now_unix_secs, parse_any_ts};
use serde_json::{json, Value};
use std::io::Read;

pub(crate) type Query<T> = CliQuery<T>;

fn agy_summary(data: &Value, cfg: &AppConfig) -> Option<AgyCache> {
    if data["status"] != "SUCCESS" || data["command"]["name"] != "usage" {
        return None;
    }
    let mut rows = Vec::new();
    for group in data.pointer("/command/data/groups")?.as_array()? {
        for bucket in group["buckets"].as_array()? {
            let Some(id) = bucket["id"].as_str() else {
                continue;
            };
            if !matches!(id, "gemini-5h" | "gemini-weekly" | "3p-5h" | "3p-weekly")
                || bucket["disabled"] == true
            {
                continue;
            }
            let Some(rem) = bucket["remaining_fraction"].as_f64() else {
                continue;
            };
            if !(0.0..=1.0).contains(&rem) {
                return None;
            }
            let reset = parse_any_ts(&bucket["reset_time"]).filter(|&t| t > 0.0);
            // Normalize into the existing quota row format for identical precision and thresholds.
            rows.push(json!([id, null, null, rem, null, reset]));
        }
    }
    let mut a = agy_cache_from_rows(&Value::Array(rows))?;
    if (cfg.show_ag_gemini && (a.gem_cur_pct.is_none() || a.gem_wk_pct.is_none()))
        || (cfg.show_ag_cg && (a.cg_cur_pct.is_none() || a.cg_wk_pct.is_none()))
    {
        return None;
    }
    a.mode = "cli".into();
    a.updated_at = now_unix_secs();
    Some(a)
}

pub(crate) async fn agy(cfg: &AppConfig, prev: &AgyCache) -> Query<AgyCache> {
    let custom = Some(cfg.agy_cli_path.as_str()).filter(|s| !s.trim().is_empty());
    let data = query("agy", custom, &["usage", "--json"], &[], |stdin, stdout| {
        drop(stdin);
        serde_json::from_reader(stdout.take(1024 * 1024))
            .map_err(|_| "CLI 未返回用量，请检查版本和登录状态")
    })
    .await?;
    let mut a = agy_summary(&data, cfg).ok_or("CLI 额度不完整或账号不支持")?;
    a.plan.clone_from(&prev.plan);
    a.gem_models.clone_from(&prev.gem_models);
    a.cg_models.clone_from(&prev.cg_models);
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_requires_enabled_pools_and_handles_empty_or_missing_windows() {
        let mut cfg = AppConfig::default();
        cfg.show_ag_cg = false;
        let data = json!({"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[
            {"id":"gemini-5h","remaining_fraction":0,"reset_time":"2027-01-01T00:00:00Z"},
            {"id":"gemini-weekly","remaining_fraction":0.75},
            {"id":"3p-5h","remaining_amount":10}
        ]}]}}});
        let a = agy_summary(&data, &cfg).unwrap();
        assert!(a.gem_cur_exhausted && a.gem_cur_reset_ts.is_some());
        assert_eq!(a.gem_wk_pct, Some(25.0));
        assert!(a.gem_wk_reset_ts.is_none());
        cfg.show_ag_cg = true;
        assert!(agy_summary(&data, &cfg).is_none());
        assert!(agy_summary(&json!({"status":"ERROR"}), &cfg).is_none());
    }
}
