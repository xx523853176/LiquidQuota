//! API-equivalent cost, never a conversion of subscription points to money.
//! https://developers.openai.com/api/docs/pricing/ (2026-12-26).
use crate::pricing::PricingCache;

pub(crate) fn rates(
    cache: &PricingCache,
    model: &str,
    speed: Option<&str>,
    prompt: u64,
) -> Option<[f64; 3]> {
    let raw = model.trim().strip_prefix("openai/").unwrap_or(model.trim());
    let id = raw.to_ascii_lowercase();
    let key = if id.len() > 11
        && id.as_bytes()[id.len() - 11] == b'-'
        && chrono::NaiveDate::parse_from_str(&id[id.len() - 10..], "%Y-%m-%d").is_ok()
    {
        &id[..id.len() - 11]
    } else {
        &id
    };
    let long = prompt > 272_000;
    if let Some(sheet) = cache.tables.get("openai") {
        let tier = match speed {
            Some("fast") => "fast",
            Some("ultrafast") => "ultrafast",
            _ => "standard",
        };
        let id = format!("{key}|{tier}|{}", if long { "long" } else { "short" });
        if let Some(r) = sheet.rates.get(&id) {
            return Some(*r);
        }
        if sheet.rates.contains_key(&format!("{key}|standard|short")) {
            return None;
        }
    }
    let short = match key {
        "gpt-6.3-astra" => [8., 0.4, 40.],
        "gpt-6.2-sol" => [2., 0.1, 10.],
        "gpt-6.1-terra" => [1., 0.05, 5.],
        "gpt-6-luna" => [0.1, 0.01, 0.5],
        _ => {
            // Never let an unknown revision silently inherit a partial name match.
            if matches!(speed, Some("fast" | "ultrafast")) {
                return None;
            }
            let p = cache
                .prices
                .iter()
                .find(|p| p.model_key.eq_ignore_ascii_case(key))?;
            return (p.input_per_m > 0. && p.output_per_m > 0. && p.cache_read_per_m >= 0.)
                .then_some([p.input_per_m, p.cache_read_per_m, p.output_per_m]);
        }
    };
    let factor = match speed {
        Some("fast") => 2.,
        Some("ultrafast") if key == "gpt-6.2-sol" => 3.,
        Some("ultrafast") => return None,
        _ => 1.,
    };
    let context = if long { [2., 2., 1.5] } else { [1.; 3] };
    Some(std::array::from_fn(|i| short[i] * factor * context[i]))
}

pub(crate) fn usd(
    prices: &PricingCache,
    model: &str,
    speed: Option<&str>,
    input: u64,
    cache: u64,
    output: u64,
) -> Option<f64> {
    let [a, b, c] = rates(prices, model, speed, input.saturating_add(cache))?;
    Some((input as f64 * a + cache as f64 * b + output as f64 * c) / 1e6)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fee_by_request_context_and_speed() {
        let p = PricingCache::default();
        let m = "gpt-6.3-astra";
        assert_eq!(usd(&p, m, None, 1000, 271000, 100), Some(0.1204));
        assert_eq!(rates(&p, m, Some("fast"), 272001), Some([32., 1.6, 120.]));
        assert_eq!(
            rates(&p, "gpt-6.3-astra-2026-12-01", None, 100),
            Some([8., 0.4, 40.])
        );
        assert_eq!(rates(&p, "gpt-6.3-astra-new", None, 100), None);
        assert_eq!(rates(&p, m, Some("ultrafast"), 10), None);
    }
}
