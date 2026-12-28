use chrono::{DateTime, Datelike, Local, NaiveDateTime, Utc};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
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
