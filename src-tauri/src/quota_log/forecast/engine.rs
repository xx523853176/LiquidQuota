//! One report per pool and contiguous account/plan epoch. Counts, fits,
//! held-out predictions and timing all use the same immutable snapshot.
use super::*;
use crate::analytics::{self as math, RawCalibObs};
use crate::pricing::PricingCache;
use crate::providers::codex::valuation;
mod capacity;
use crate::providers::antigravity::{estimate_trimmed_pool_cap, joint, PoolCapSample};
use serde_json::{json, Value};
use std::collections::{BTreeMap as Map, BTreeSet};
const DAY: f64 = 86400.;
const M: f64 = 1e6;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    current: Current,
    web_ready: bool,
    #[serde(default)]
    epoch: f64,
    #[serde(default)]
    references: Vec<Option<Vec<Share>>>,
}
#[derive(Deserialize)]
struct Current {
    ts: f64,
    #[serde(default)]
    stale: bool,
    total: Option<f64>,
    windows: Vec<Option<Reading>>,
}
#[derive(Deserialize)]
struct Reading {
    label: String,
    minutes: Option<u64>,
    used: f64,
    reset: Option<f64>,
}
#[derive(Deserialize, Serialize, Clone)]
struct Share {
    id: String,
    share: f64,
}
#[derive(Deserialize, Serialize, Clone)]
pub(crate) struct Call {
    pub(crate) ts: f64,
    pub(crate) review_parent: Option<(String, Option<String>)>,
    model: String,
    input: u64,
    cache: u64,
    output: u64,
    credits: Option<f64>,
    #[serde(default)]
    usd: Option<f64>,
    pub(crate) speed: Option<String>,
    pub(crate) effort: Option<String>,
}
impl Call {
    pub(crate) fn new(
        ts: f64,
        model: String,
        input: u64,
        cache: u64,
        output: u64,
        credits: Option<f64>,
    ) -> Self {
        Self {
            ts,
            model,
            input,
            cache,
            output,
            credits,
            review_parent: None,
            usd: None,
            speed: None,
            effort: None,
        }
    }
    fn tokens(&self) -> f64 {
        self.input as f64 + self.cache as f64 + self.output as f64
    }
    fn known(&self) -> bool {
        !matches!(
            self.model.trim().to_ascii_lowercase().as_str(),
            "" | "?" | "unknown" | "n/a" | "unknown_model" | "unknown-model"
        )
    }
    fn id(&self) -> String {
        match self.speed.as_deref() {
            None => self.model.clone(),
            Some(v) => format!(
                "{} · {}",
                self.model,
                match v {
                    "fast" => "快速",
                    "standard" => "标准",
                    "ultrafast" => "超快",
                    _ => "速度未知",
                }
            ),
        }
    }
}
#[derive(Default, Clone, Serialize)]
struct Part {
    #[serde(skip)]
    usd: Option<f64>,
    #[serde(skip)]
    long: bool,
    #[serde(skip)]
    short: bool,
    id: String,
    share: f64,
    qty: [f64; 3],
    w: f64,
}
impl Part {
    fn total(&self) -> f64 {
        self.qty.iter().sum()
    }
    fn cost(&self, r: [f64; 3]) -> f64 {
        self.qty.iter().zip(r).map(|(n, x)| n * x).sum::<f64>() / M
    }
}
#[derive(Default, Serialize, Clone)]
struct Mix {
    tokens: f64,
    hit: f64,
    output: f64,
    parts: Vec<Part>,
    #[serde(skip)]
    mass: f64,
}
impl Mix {
    fn shares(&self) -> Vec<Share> {
        self.parts
            .iter()
            .map(|p| Share {
                id: p.id.clone(),
                share: p.share,
            })
            .collect()
    }
}
// Keep real totals in the UI. Only proportions and the conversion to personal
// capacity use recency weights. Calibration intervals themselves never decay here.
fn profile(calls: &[Call], web: bool, decay_at: Option<f64>) -> Mix {
    let mut by_id = Map::<String, Part>::new();
    let mut result = Mix::default();
    for c in calls {
        if c.tokens() == 0. {
            continue;
        }
        let weight = decay_at.map_or(1., |now| ((c.ts - now) / (5. * DAY)).exp());
        result.tokens += c.tokens();
        let p = by_id.entry(c.id()).or_insert_with(|| Part {
            usd: Some(0.),
            ..Default::default()
        });
        if c.input.saturating_add(c.cache) > 272000 {
            p.long = true
        } else {
            p.short = true
        }
        p.usd = p.usd.zip(c.usd).map(|(sum, v)| sum + weight * v);
        for (i, t) in [c.input, c.cache, c.output].iter().enumerate() {
            p.qty[i] += *t as f64 * weight;
        }
        p.w += weight
            * if web {
                c.tokens()
            } else {
                math::weighted_equiv_tokens(c.input, c.cache, c.output)
            };
    }
    result.mass = by_id.values().map(Part::total).sum();
    if result.mass <= 0. {
        return result;
    }
    let output = by_id.values().map(|p| p.qty[2]).sum::<f64>();
    result.output = output / result.mass;
    result.hit = by_id.values().map(|p| p.qty[1]).sum::<f64>() / (result.mass - output).max(1e-12);
    result.parts = by_id
        .into_iter()
        .map(|(id, mut p)| {
            p.id = id;
            p.share = p.total() / result.mass;
            p
        })
        .collect();
    result.parts.sort_by(|a, b| b.share.total_cmp(&a.share));
    result
}
fn standard(parts: &[Share], web: bool) -> Mix {
    let mut m = Mix {
        mass: M,
        tokens: M,
        ..Default::default()
    };
    for s in parts {
        let n = M * s.share;
        let qty = if web {
            [n, 0., 0.]
        } else {
            [
                math::COMPOSITE_IN_WEIGHT * n,
                math::COMPOSITE_CACHE_WEIGHT * n,
                math::COMPOSITE_OUT_WEIGHT * n,
            ]
        };
        m.parts.push(Part {
            usd: None,
            long: false,
            short: true,
            id: s.id.clone(),
            share: s.share,
            qty,
            w: if web {
                n
            } else {
                n * math::STANDARD_WEIGHTED_PER_REAL
            },
        });
    }
    m
}
fn distance(a: &[Share], b: &[Share]) -> f64 {
    let fraction: Map<_, _> = b.iter().map(|s| (&s.id, s.share)).collect();
    1. - a
        .iter()
        .map(|s| s.share.min(*fraction.get(&s.id).unwrap_or(&0.)))
        .sum::<f64>()
}
#[derive(Clone)]
struct Row {
    short_reset: f64,
    start: f64,
    ts: f64,
    delta: f64,
    mix: Mix,
}
#[derive(Clone, Copy)]
struct Step {
    start: f64,
    end: f64,
    delta: f64,
}
#[derive(Default)]
struct Measured {
    rows: Vec<Row>,
    pace: Vec<Step>,
    history: Vec<Step>,
    bills: Vec<(f64, f64)>,
    gaps: Vec<f64>,
    missing: usize,
    increases: usize,
    rebound_count: usize,
    events: Vec<(f64, String)>,
    trend: [(usize, usize); 2],
}
fn intervals(
    samples: &Samples,
    calls: &[Call],
    idx: usize,
    minutes: Option<u64>,
    pool: &str,
    now: f64,
) -> Measured {
    let wb = pool == "wb";
    let mut result = Measured::default();
    let mut anchor = (0., 0.);
    use crate::quota_log::events::{compare, label, Change};
    let mut previous: Option<(f64, &Window)> = None;
    let mut high = 0.;
    let mut ptr = 0;
    for (first, last, windows) in &samples.points {
        let (a, b) = (*first, *last);
        let Some(w) = windows[idx].as_ref().filter(|w| {
            let reset = w.reset_ts.unwrap_or_default();
            a <= b
                && b <= now + 5.
                && w.minutes == minutes
                && (wb
                    || (reset > 0.
                        && a >= reset - w.minutes.unwrap_or(0) as f64 * 60. - 1.
                        && b < reset))
        }) else {
            previous = None;
            result.pace.clear();
            continue;
        };
        let prev = previous.replace((b, w));
        let mut cut = true;
        if let Some((time, old)) = prev.filter(|(time, _)| a >= *time) {
            let movement = compare(high, w.used_pct, old.reset_ts, w.reset_ts, a);
            let boundary = old.reset_ts != w.reset_ts || (wb && w.reset_ts.is_some_and(|r| a >= r));
            if !wb {
                if let Some(msg) = label(movement, w.used_pct) {
                    result.events.push((a, msg));
                }
            }
            if !boundary
                && !matches!(
                    movement,
                    Change::Recovery(_) | Change::Reset | Change::Moved(_)
                )
                && !(wb && w.used_pct < high)
            {
                cut = false;
                if w.used_pct + 1e-8 < high {
                    // Do not advance either the amount or the start of the paired calls.
                    if a >= now - 14. * DAY {
                        result.rebound_count += 1;
                    }
                    previous = prev;
                    continue;
                }
                if let Change::Rise(delta) = movement {
                    if a > time {
                        let step = Step {
                            start: time,
                            end: a,
                            delta,
                        };
                        result.pace.push(step);
                        result.history.push(step);
                    }
                    high = w.used_pct;
                }
            }
        }
        if cut {
            high = w.used_pct;
            anchor = (a, high);
            result.pace.clear();
            continue;
        }
        let delta = w.used_pct - anchor.1;
        let threshold = if idx == 0 { 0.5 } else { 0.3 };
        if delta <= 0. || (!wb && delta + 1e-8 < threshold) {
            continue;
        }
        let start = anchor.0;
        anchor = (a, w.used_pct);
        if a <= start
            || a - start > if wb { 2. * DAY } else { 21600. }
            || (!wb && w.used_pct >= 99.9)
        {
            continue;
        }
        while ptr < calls.len() && calls[ptr].ts <= start {
            ptr += 1
        }
        let from = ptr;
        while ptr < calls.len() && calls[ptr].ts <= a {
            ptr += 1
        }
        let local = &calls[from..ptr];
        if wb {
            result
                .bills
                .push((delta, local.iter().filter_map(|c| c.credits).sum()));
        }
        let missing = local.is_empty() || local.iter().any(|c| !c.known() || c.tokens() == 0.);
        if missing {
            result.gaps.push(a);
        }
        if a >= now - 14. * DAY {
            result.increases += 1;
            result.missing += missing as usize;
        }
        if a >= now - 35. * DAY {
            let t = &mut result.trend[(a >= now - 7. * DAY) as usize];
            t.0 += 1;
            t.1 += missing as usize;
        }
        if !missing && !wb {
            result.rows.push(Row {
                short_reset: windows[0]
                    .as_ref()
                    .and_then(|v| v.reset_ts)
                    .unwrap_or_default(),
                start,
                ts: a,
                delta,
                mix: profile(local, pool == "gem", None),
            });
        }
    }
    result
}
pub(super) fn live(samples: &Samples, pool: &str, now: f64) -> [Option<Value>; 2] {
    std::array::from_fn(|i| {
        let w = samples.points.last()?.2[i].as_ref()?;
        if w.reset_ts? <= now || w.minutes? == 0 {
            return None;
        }
        let m = intervals(samples, &[], i, w.minutes, pool, now);
        let mut value = timing(&m.pace, w.used_pct, w.reset_ts, now, false, false);
        value["last"] = json!(m.pace.last().map(|s| s.end));
        Some(value)
    })
}
fn timing(steps: &[Step], used: f64, reset: Option<f64>, now: f64, wb: bool, daily: bool) -> Value {
    if used >= 100. {
        return json!({"state":"empty"});
    }
    let (pace, span) = if daily {
        // Only use days covered by quota observations. Missing days are not idle days.
        let mut days = Map::<i64, f64>::new();
        for s in steps
            .iter()
            .filter(|s| s.start >= now - 14. * DAY && s.end <= now && s.end - s.start <= DAY)
        {
            *days
                .entry(((now - s.end) / DAY).floor() as i64)
                .or_default() += s.delta;
        }
        if days.len() < 3 {
            return json!({"state":"collect"});
        }
        let span = days.len() as f64 * DAY;
        (days.values().sum::<f64>() / span, span)
    } else {
        let horizon = if wb { DAY } else { 10800. };
        if steps
            .last()
            .is_none_or(|s| now - s.end > if wb { 3600. } else { 1200. })
        {
            return json!({"state":"idle"});
        }
        let xs: Vec<_> = steps
            .iter()
            .filter(|s| s.start >= now - horizon && s.end <= now + 5.)
            .collect();
        if xs.len() < 2 || now - xs[0].start < 60. {
            return json!({"state":"collect"});
        }
        let tau = horizon / (3. * std::f64::consts::LN_2);
        let decay = |t: f64| ((t - now) / tau).exp();
        let seconds = tau * (1. - decay(xs[0].start));
        (
            xs.iter()
                .map(|s| s.delta * decay((s.start + s.end) / 2.))
                .sum::<f64>()
                / seconds,
            now - xs[0].start,
        )
    };
    if pace <= 0. {
        return json!({"state":"collect"});
    }
    let left = (100. - used) / pace;
    json!({"state":if reset.is_some_and(|r|now+left>=r){"reset"}else{"estimate"},"secondsLeft":left,"perHour":pace*3600.,"span":span})
}

struct Rate {
    r2: Option<f64>,
    display_r2: Option<f64>,
    confidence: Option<String>,
    coeff: [f64; 3],
    mode: &'static str,
    n: usize,
}
struct Fit {
    rates: Map<String, Rate>,
    pooled: Option<(Vec<Share>, f64)>,
}
impl Fit {
    fn cost(&self, m: &Mix) -> Option<f64> {
        if m.parts.is_empty() {
            return None;
        }
        let cost = if let Some((mean, k)) = &self.pooled {
            let total = m.parts.iter().map(|p| p.w).sum::<f64>();
            let shares: Vec<_> = m
                .parts
                .iter()
                .map(|p| Share {
                    id: p.id.clone(),
                    share: p.w / total,
                })
                .collect();
            if shares.iter().any(|p| !mean.iter().any(|a| a.id == p.id))
                || distance(&shares, mean) > 0.1
            {
                return None;
            }
            total * k / M
        } else {
            m.parts
                .iter()
                .map(|p| Some(p.cost(self.rates.get(&p.id)?.coeff)))
                .sum::<Option<f64>>()?
        };
        (cost > 0. && cost.is_finite()).then_some(cost)
    }
    fn capacity(&self, m: &Mix) -> Option<f64> {
        Some(m.mass * 100. / self.cost(m)?)
    }
}
#[derive(Clone, Copy, Default)]
struct Method<'a> {
    codex: bool,
    web: bool,
    week: bool,
    pricing: Option<&'a PricingCache>,
}
impl Method<'_> {
    fn price_boundary(&self, rows: &[Row], end: f64) -> f64 {
        let Some(sheet) = self.pricing.filter(|p| !p.snapshots.is_empty()) else {
            return 0.;
        };
        let mut seen = BTreeSet::new();
        let mut cutoff: f64 = 0.;
        for item in rows.iter().flat_map(|r| &r.mix.parts) {
            if self.codex {
                let Some((key, tier)) = item.id.rsplit_once(" · ") else {
                    continue;
                };
                let tier = match tier {
                    "快速" => Some("fast"),
                    "超快" => Some("ultrafast"),
                    _ => None,
                };
                for (on, length) in [(item.short, 0), (item.long, 272001)] {
                    if on && seen.insert((&item.id, length)) {
                        cutoff = cutoff
                            .max(sheet.since(end, |s| valuation::rates(s, key, tier, length)));
                    }
                }
            } else if seen.insert((&item.id, 0)) {
                cutoff = cutoff.max(sheet.model_since(&item.id, end));
            }
        }
        cutoff
    }
    fn price(&self, id: &str) -> Option<[f64; 3]> {
        let cache = self.pricing?;
        if self.codex {
            let (model, tier) = id.rsplit_once(" · ")?;
            let speed = match tier {
                "快速" => Some("fast"),
                "超快" => Some("ultrafast"),
                _ => None,
            };
            return valuation::rates(cache, model, speed, 0);
        }
        let (input, cache_read, output) = crate::pricing::lookup_model_rates(cache, id)?;
        let r = [input, cache_read, output];
        (r[0] > 0. && r[1] >= 0. && r[2] > 0.).then_some(r)
    }
    fn fit(&self, rows: &[Row]) -> Option<Fit> {
        if rows.len() < 3 {
            return None;
        }
        let mut direct = Map::<String, Vec<RawCalibObs>>::new();
        let mut counts = Map::<String, usize>::new();
        let mut mixed = false;
        for r in rows {
            for p in &r.mix.parts {
                *counts.entry(p.id.clone()).or_default() += 1;
            }
            if let [p] = r.mix.parts.as_slice() {
                direct.entry(p.id.clone()).or_default().push(RawCalibObs {
                    ts: r.ts,
                    d_in: p.qty[0],
                    d_cr: p.qty[1],
                    d_out: p.qty[2],
                    d_pct: r.delta,
                });
            } else {
                mixed = true;
            }
        }
        let default_coeff = |k: f64| {
            if self.web {
                [k, k, k]
            } else {
                [k, k * 0.1, k * 4.]
            }
        };
        let mut rates = Map::new();
        for (id, obs) in direct {
            let n = obs.len();
            if n < 3 {
                continue;
            }
            let prior = self.price(&id).map(|[a, b, c]| (a, b, c));
            let three = (!self.web)
                .then(|| math::fit_three_rates_with_prior(&obs, prior))
                .flatten()
                .filter(|f| {
                    f.three_rate_reliable
                        && f.display_r_squared >= 0.6
                        && (f.fit_mode == "three_rate" || prior.is_some())
                });
            let r2 = three.as_ref().map(|f| f.r_squared);
            let display_r2 = three.as_ref().map(|f| f.display_r_squared);
            let confidence = three.as_ref().map(|f| f.confidence.clone());
            // Before six samples there is no three-rate fit. With a known
            // price vector only estimate a single scale, including in the
            // training split. This is a conversion, not three observations.
            let scaled = prior
                .filter(|_| self.codex && n < math::MIN_THREE_RATE_FIT_SAMPLES)
                .and_then(|(a, b, c)| {
                    let cost = obs
                        .iter()
                        .map(|p| p.d_in * a + p.d_cr * b + p.d_out * c)
                        .sum::<f64>();
                    let delta = obs.iter().map(|p| p.d_pct).sum::<f64>();
                    if cost <= 0. || !cost.is_finite() {
                        return None;
                    }
                    Some([a, b, c].map(|p| p * M * delta / cost))
                });
            let (coeff, mode) = if let Some(f) = three {
                (
                    [f.in_per_m, f.cache_per_m, f.out_per_m],
                    if f.fit_mode == "three_rate" {
                        "三项拟合"
                    } else {
                        "价格辅助"
                    },
                )
            } else if let Some(coeff) = scaled {
                (coeff, "按价折算")
            } else {
                let ratios: Vec<_> = obs
                    .iter()
                    .map(|o| {
                        let w = if self.web {
                            o.d_in + o.d_out
                        } else {
                            o.d_in + o.d_cr * 0.1 + o.d_out * 4.
                        };
                        (M * o.d_pct / w, ((o.ts - obs[n - 1].ts) / (5. * DAY)).exp())
                    })
                    .collect();
                (
                    default_coeff(math::weighted_median_f64(&ratios)?),
                    if self.web {
                        "可见文本"
                    } else {
                        "综合消耗"
                    },
                )
            };
            rates.insert(
                id,
                Rate {
                    coeff,
                    mode,
                    n,
                    r2,
                    display_r2,
                    confidence,
                },
            );
        }
        if mixed && counts.len() > rates.len() {
            let samples: Vec<_> = rows
                .iter()
                .map(|r| joint::Sample {
                    ts: r.ts,
                    pct: r.delta,
                    weighted: r.mix.parts.iter().map(|p| (p.id.clone(), p.w)).collect(),
                })
                .collect();
            let end = rows.last()?.ts;
            for (id, e) in joint::fit_period(&samples, end, end - rows[0].ts, self.week) {
                rates.entry(id).or_insert_with(|| Rate {
                    r2: None,
                    display_r2: None,
                    confidence: None,
                    coeff: default_coeff(M / e.tpp),
                    mode: "联合推断",
                    n: e.count as usize,
                });
            }
        }
        if counts.keys().all(|id| rates.contains_key(id)) {
            return Some(Fit {
                rates,
                pooled: None,
            });
        }
        // A fixed combination has no identifiable individual prices.
        if !mixed || counts.values().any(|n| *n < 3) || counts.len() > 32 {
            return None;
        }
        let mut mean = Map::<String, f64>::new();
        let mut ratios = Vec::new();
        for r in rows {
            let sum = r.mix.parts.iter().map(|p| p.w).sum::<f64>();
            for p in &r.mix.parts {
                *mean.entry(p.id.clone()).or_default() += p.w / sum / rows.len() as f64;
            }
            ratios.push(M * r.delta / sum);
        }
        let parts = mean
            .into_iter()
            .map(|(id, share)| Share { id, share })
            .collect();
        Some(Fit {
            rates: Map::new(),
            pooled: Some((parts, math::median_f64(&mut ratios)?)),
        })
    }
    fn validate(&self, rows: &[Row]) -> Option<(usize, f64)> {
        let n = rows.len().div_ceil(5).max(2);
        if rows.len() < n + 3 {
            return None;
        }
        let (train, test) = rows.split_at(rows.len() - n);
        let fit = self.fit(train)?;
        let errors: Vec<_> = test
            .iter()
            .filter_map(|r| Some((fit.cost(&r.mix)? / r.delta - 1.).abs()))
            .collect();
        let count = errors.len();
        (count >= 2 && count * 5 >= n * 4)
            .then(|| (count, errors.iter().sum::<f64>() / count as f64))
    }
    // Evaluate successive, disjoint blocks. Mixed rows cannot verify any
    // individual rate, even when the aggregate prediction is accurate.
    fn rolling(&self, rows: &[Row]) -> Map<String, (usize, f64)> {
        let mut errors = Map::<String, (usize, f64)>::new();
        let block = rows.len().div_ceil(5).max(2);
        for end in (1..=3).rev().map(|i| rows.len().saturating_sub(i * block)) {
            if end < 3 {
                continue;
            }
            let Some(fit) = self.fit(&rows[..end]) else {
                continue;
            };
            if fit.pooled.is_some() {
                continue;
            }
            for r in &rows[end..(end + block).min(rows.len())] {
                let [p] = r.mix.parts.as_slice() else {
                    continue;
                };
                if let Some(cost) = fit.cost(&r.mix) {
                    let e = errors.entry(p.id.clone()).or_default();
                    e.0 += 1;
                    e.1 += (cost / r.delta - 1.).abs();
                }
            }
        }
        errors
    }
    fn fees(&self, rows: &[Row]) -> Option<f64> {
        self.pricing?;
        let obs: Vec<_> = rows
            .iter()
            .map(|r| {
                let usd = r
                    .mix
                    .parts
                    .iter()
                    .map(|p| {
                        if self.codex {
                            p.usd
                        } else {
                            Some(p.cost(self.price(&p.id)?))
                        }
                    })
                    .sum::<Option<f64>>()?;
                Some(PoolCapSample {
                    ts: r.ts,
                    delta_pct: r.delta,
                    delta_weighted: r.mix.parts.iter().map(|p| p.w).sum(),
                    delta_usd: usd,
                    ..Default::default()
                })
            })
            .collect::<Option<_>>()?;
        estimate_trimmed_pool_cap(&obs.iter().collect::<Vec<_>>(), self.week).1
    }
    fn trend(&self, rows: &[Row], reference: &Mix, now: f64) -> Option<Value> {
        let rows = &rows[rows.partition_point(|r| r.ts < now - 35. * DAY)..];
        let (before, after) = rows.split_at(rows.partition_point(|r| r.ts < now - 7. * DAY));
        let days = |rs: &[Row]| {
            rs.iter()
                .map(|r| (r.ts / DAY) as i64)
                .collect::<BTreeSet<_>>()
                .len()
        };
        if before.len() < 8 || after.len() < 6 || days(before) < 3 || days(after) < 3 {
            return None;
        }
        let base = self.fit(before)?;
        let recent = self.fit(after)?;
        if base.pooled.is_some()
            || recent.pooled.is_some()
            || self.validate(before)?.1 > 0.2
            || self.validate(after)?.1 > 0.25
        {
            return None;
        }
        let old = base.capacity(reference)?;
        let new = recent.capacity(reference)?;
        let delta = new / old - 1.;
        // Freeze the prior-period rates and replay the exact recent workload.
        let replay: Vec<_> = after
            .iter()
            .filter_map(|r| Some(base.cost(&r.mix)? / r.delta - 1.))
            .collect();
        if replay.len() * 10 < after.len() * 9 {
            return None;
        }
        let consistent = replay
            .iter()
            .filter(|x| x.signum() == delta.signum() && x.abs() > 0.1)
            .count()
            * 5
            >= replay.len() * 4;
        let habits = |rs: &[Row]| {
            let mut mix = Map::<String, f64>::new();
            let mut hits = 0.;
            let mut outputs = 0.;
            let mass = rs.iter().map(|r| r.mix.mass).sum::<f64>();
            for r in rs {
                for p in &r.mix.parts {
                    *mix.entry(p.id.clone()).or_default() += p.total() / mass;
                    hits += p.qty[1];
                    outputs += p.qty[2];
                }
            }
            (
                mix.into_iter()
                    .map(|(id, share)| Share { id, share })
                    .collect::<Vec<_>>(),
                hits / (mass - outputs).max(1.),
                outputs / mass,
            )
        };
        let (a, h1, o1) = habits(before);
        let (b, h2, o2) = habits(after);
        let habit = (h1 - h2).abs() > 0.08 || (o1 - o2).abs() > 0.04 || distance(&a, &b) > 0.15;
        let stable_method = base
            .rates
            .iter()
            .all(|(id, r)| recent.rates.get(id).is_some_and(|s| s.mode == r.mode))
            && base.rates.len() == recent.rates.len();
        Some(
            json!({"delta":delta,"signal":delta.abs()>=0.2 && consistent && !habit && stable_method,
    "habit":habit,"methodChanged":!stable_method,"oldCap":old,"newCap":new,"prior":before.len(),"recent":after.len()}),
        )
    }
}

fn reconcile(m: &Measured, full: f64) -> Value {
    let n = m.bills.len().min(12);
    if n == 0 {
        return Value::Null;
    }
    let recent = &m.bills[m.bills.len() - n..];
    let billed = recent.iter().map(|b| b.0).sum::<f64>() * full / 100.;
    let local = recent.iter().map(|b| b.1).sum::<f64>();
    let gap = billed - local;
    json!({"count":n,"billed":billed,"local":local,"gap":gap,"mismatch":gap.abs()>0.5_f64.max(billed*0.15)})
}
// Only compare deltas from identical, fully paired spans. Each span is used
// once. Blend only after both windows independently pass validation.
fn link(windows: &mut [Value], rows: &[Vec<Row>; 2], now: f64) {
    if windows.len() != 2 {
        return;
    }
    let (a, b) = windows.split_at_mut(1);
    let (short, week) = (&a[0], &mut b[0]);
    let (Some(cap), Some(raw)) = (short["personal"].as_f64(), week["personal"].as_f64()) else {
        return;
    };
    let mut pairs = Vec::new();
    let mut long = Map::<i64, (f64, f64)>::new();
    let mut latest = 0.;
    let mut short_rows = rows[0].iter().peekable();
    for r in rows[1].iter().filter(|r| r.ts >= now - 14. * DAY) {
        while short_rows.peek().is_some_and(|s| s.start < r.start) {
            short_rows.next();
        }
        let mut at = r.start;
        let mut d = 0.;
        while let Some(s) = short_rows.next_if(|s| s.start == at && s.ts <= r.ts) {
            d += s.delta;
            at = s.ts;
        }
        if r.short_reset <= 0. || at != r.ts || !(1.0..=50.).contains(&(d / r.delta)) {
            continue;
        }
        latest = r.ts;
        pairs.push((d, r.delta));
        let group = long.entry(r.short_reset as i64).or_default();
        group.0 += d;
        group.1 += r.delta;
    }
    let large: Vec<_> = long.values().copied().filter(|p| p.0 >= 15.).collect();
    let chosen = if large.len() >= 2 { &large } else { &pairs };
    let Some((k, n)) = math::estimate_weekly_ratio_k(chosen) else {
        return;
    };
    if n < if large.len() >= 2 { 2 } else { 5 } {
        return;
    }
    let scatter = chosen
        .iter()
        .map(|(s, w)| (s / w / k - 1.).abs())
        .sum::<f64>()
        / n as f64;
    let derived = cap * k;
    let diff = (derived / raw - 1.).abs();
    let quality = (1. - scatter * 4.).max(0.)
        * ((latest - now) / (5. * DAY)).exp()
        * (1. - short["check"]["error"].as_f64().unwrap_or(1.));
    let support = (chosen.iter().map(|p| p.1).sum::<f64>() / 3.).min(1.);
    let weight = if diff > 0.25 || scatter > 0.2 {
        0.
    } else {
        quality * support * 8. / (week["count"].as_f64().unwrap_or(0.) + 8.)
    };
    let estimate = raw * (1. - weight) + derived * weight;
    week["link"] = json!({"raw":raw,"ratio":k,"weight":weight,"pairs":n,"large":large.len()>=2,"derived":derived});
    week["personal"] = json!(estimate);
    week["remaining"] = json!(estimate * (1. - week["used"].as_f64().unwrap() / 100.).max(0.));
}

pub(super) fn analyze(
    pool: &str,
    mut samples: Samples,
    mut calls: Vec<Call>,
    req: &Request,
    now: f64,
    pricing: Option<&PricingCache>,
) -> Value {
    let web = pool == "gem";
    let wb = pool == "wb";
    let current = &req.current;
    let full = if wb {
        current.total.filter(|n| *n > 0.).unwrap_or_default()
    } else {
        100.
    };
    if wb && full <= 0. {
        return Value::Null;
    }
    let epoch = samples.epoch;
    calls.extend(
        std::mem::take(&mut samples.usage)
            .into_iter()
            .map(|(ts, id, i, c, o, b)| Call::new(ts, id, i, c, o, b)),
    );
    calls.retain(|c| {
        c.ts >= if pool == "codex" {
            epoch
        } else {
            epoch.max(now - 42. * DAY)
        } && c.ts <= now
            && (c.tokens() > 0. || c.credits.is_some_and(|v| v > 0.))
    });
    calls.sort_by(|a, b| a.ts.total_cmp(&b.ts));
    if pool == "codex" {
        for c in &mut calls {
            c.usd = pricing.and_then(|p| {
                valuation::usd(
                    p.at(c.ts),
                    &c.model,
                    c.speed.as_deref(),
                    c.input,
                    c.cache,
                    c.output,
                )
            });
            c.speed.get_or_insert_with(|| "unknown".into());
        }
    }
    let mut measured: Vec<_> = current
        .windows
        .iter()
        .take(2)
        .enumerate()
        .map(|(i, w)| {
            w.as_ref()
                .map(|v| intervals(&samples, &calls, i, v.minutes, pool, now))
        })
        .collect();
    if wb {
        calls.retain(|c| c.known() && c.tokens() > 0. && c.credits.is_some_and(|v| v > 0.));
    }
    let active = &calls[calls.partition_point(|c| c.ts < now - 14. * DAY)..];
    let personal = profile(active, web, Some(now));
    let mut modes = Map::<(String, String), (usize, f64, f64)>::new();
    if pool == "codex" {
        for c in active {
            let entry = modes
                .entry((c.id(), c.effort.clone().unwrap_or_else(|| "未知".into())))
                .or_default();
            entry.0 += 1;
            entry.1 += c.tokens();
            entry.2 += c.output as f64;
        }
    }
    let modes:Vec<_>=modes.into_iter().map(|((id,effort),(n,total,out))|json!({"id":id,"effort":effort,"n":n,"mean":total/n as f64,"output":out/n as f64})).collect();
    let mut windows = Vec::new();
    let capacities = if pool == "codex" && samples.verified && epoch > 0. {
        // This alternate view relabels an existing call exactly once. It never
        // changes measured usage, title data, the personal mix or the log.
        let mut combined = Vec::new();
        if calls.iter().any(|c| c.review_parent.is_some()) {
            let mut modeled = calls.clone();
            for c in &mut modeled {
                if !crate::providers::codex::local::is_review(&c.model) {
                    continue;
                }
                let Some((model, tier)) = c.review_parent.take() else {
                    continue;
                };
                c.model = model;
                c.speed = Some(tier.unwrap_or_else(|| "unknown".into()));
                c.usd = pricing.and_then(|p| {
                    valuation::usd(
                        p.at(c.ts),
                        &c.model,
                        c.speed.as_deref(),
                        c.input,
                        c.cache,
                        c.output,
                    )
                });
            }
            combined = current
                .windows
                .iter()
                .take(2)
                .enumerate()
                .map(|(idx, w)| {
                    w.as_ref()
                        .map(|win| intervals(&samples, &modeled, idx, win.minutes, pool, now))
                })
                .collect();
        }
        capacity::replay(&measured, &combined, current, pricing, now)
    } else {
        Value::Null
    };
    let mut rows_by_window: [Vec<Row>; 2] = Default::default();
    for (idx, window) in current.windows.iter().take(2).enumerate() {
        let Some(w) = window else { continue };
        let mut result =
            json!({"index":idx,"used":w.used,"reset":w.reset,"label":w.label,"full":full});
        let reason = (|| -> Option<&'static str> {
            if w.reset.is_some_and(|t| t <= now) {
                return Some(if wb {
                    "积分批次已变动，请刷新账单"
                } else {
                    "已到重置时间，请刷新额度"
                });
            }
            if current.stale {
                return Some(if wb {
                    "账单为缓存，请重新同步"
                } else {
                    "额度为缓存，请重新同步"
                });
            }
            if current.ts < now - if wb { 21600. } else { 7200. } {
                return Some(if wb {
                    "账单已超过 6 小时未更新"
                } else {
                    "额度已超过 2 小时未更新"
                });
            }
            if !wb && (w.reset.is_none() || w.minutes.unwrap_or(0) == 0) {
                return Some("周期不明");
            }
            if pool == "codex" && !samples.verified {
                return Some("账号待确认");
            }
            let Some((_, stamp, win)) = samples.points.last() else {
                return Some("等待额度采样");
            };
            let Some(reading) = &win[idx] else {
                return Some("等待额度采样");
            };
            if epoch <= 0.
                || (*stamp - current.ts).abs() > 1.
                || (reading.used_pct - w.used).abs() > 0.11
                || reading.minutes != w.minutes
                || match (reading.reset_ts, w.reset) {
                    (Some(a), Some(b)) => (a - b).abs() > 1e-5,
                    (None, None) => false,
                    _ => true,
                }
            {
                return Some("等待额度采样");
            }
            let m = measured[idx].as_mut().unwrap();
            let method = Method {
                codex: pool == "codex",
                web,
                week: idx == 1,
                pricing,
            };
            // Expose why a comparison is withheld even when too few new
            // samples have accumulated to report a personal capacity yet.
            let for_trend = &m.rows[m.rows.partition_point(|r| r.ts < now - 35. * DAY)..];
            let trend_price = method.price_boundary(for_trend, now);
            result["trendPriceSince"] = json!(trend_price);
            result["rebounds"] = json!(m.rebound_count);
            result["events"] = json!(m
                .events
                .iter()
                .filter(|(t, _)| *t >= now - 14. * DAY)
                .rev()
                .take(24)
                .collect::<Vec<_>>());
            let used = reading.used_pct;
            result["used"] = json!(used);
            result["eta"] = timing(&m.pace, used, w.reset, now, wb, false);
            result["daily"] = timing(&m.history, used, w.reset, now, wb, true);
            result["unmatched"] = json!(m.missing);
            if web && !req.web_ready {
                return Some("等待对话同步");
            }
            if wb {
                result["reconciled"] = reconcile(m, full);
                m.rows = calls
                    .iter()
                    .map(|c| Row {
                        start: c.ts,
                        ts: c.ts,
                        delta: c.credits.unwrap() * 100. / full,
                        mix: profile(std::slice::from_ref(c), false, None),
                        short_reset: 0.,
                    })
                    .collect();
            }
            let rows = &mut rows_by_window[idx];
            *rows = std::mem::take(&mut m.rows);
            let recent = &rows[rows.partition_point(|r| r.ts < now - 14. * DAY)..];
            let count = recent.len();
            result["count"] = json!(count);
            if wb && result["reconciled"]["mismatch"] == true {
                return Some("账单待核对");
            }
            if m.missing * 100 > 15 * m.increases {
                return Some(if wb {
                    "账单待核对"
                } else {
                    "存在未配对用量"
                });
            }
            if personal.mass <= 0. || count == 0 {
                return Some(if wb {
                    "等待付费明细"
                } else {
                    "等待用量配对"
                });
            }
            if count < 5 {
                return Some("样本不足");
            }
            let Some((tested, error)) = method.validate(recent) else {
                return Some("样本已达 5 个，待验证模型配比");
            };
            result["check"] = json!({"tested":tested,"error":error});
            result["confidence"] = json!(if error > 0.35 {
                "低"
            } else if tested >= 5
                && error <= 0.15
                && !web
                && !personal.parts.iter().any(|p| p.id.ends_with("速度未知"))
            {
                "较高"
            } else {
                "一般"
            });
            if error > 0.35 {
                return Some("预测偏差较大");
            }
            let Some(valid) = method.fit(recent) else {
                return Some("配比覆盖不足");
            };
            let proposed = personal.shares();
            let saved = req
                .references
                .get(idx)
                .and_then(Option::as_ref)
                .filter(|v| {
                    (req.epoch - epoch).abs() < 1e-6
                        && v.iter().all(|p| p.share > 0.)
                        && (v.iter().map(|p| p.share).sum::<f64>() - 1.).abs() < 1e-6
                });
            let reference = standard(saved.unwrap_or(&proposed), web);
            let fixed = valid.capacity(&reference);
            result["proposed"] = json!(proposed);
            result["standard"] = json!(fixed);
            result["pooled"] = json!(valid.pooled.is_some());
            let fee_since = method.price_boundary(recent, now);
            result["priceSince"] = json!(fee_since);
            let fee_estimate = if method.codex {
                capacities
                    .as_array()
                    .and_then(|v| v.iter().find(|v| v["index"] == idx))
                    .and_then(|v| v["latest"]["usd"].as_f64())
            } else {
                method.fees(&recent[recent.partition_point(|r| r.start < fee_since)..])
            };
            if let Some(fee) = fee_estimate {
                result["apiCapacity"] = json!(fee);
                let fee_cost = personal
                    .parts
                    .iter()
                    .map(|p| {
                        if method.codex {
                            p.usd
                        } else {
                            Some(p.cost(method.price(&p.id)?))
                        }
                    })
                    .sum::<Option<f64>>();
                if let Some(cost) = fee_cost.filter(|c| *c > 0. && fee_since <= now - 14. * DAY) {
                    result["feeTokens"] = json!(personal.mass * fee / cost);
                }
            }
            if trend_price < now - 35. * DAY
                && !m.events.iter().any(|(t, _)| *t >= now - 14. * DAY)
                && m.trend.iter().all(|(n, miss)| miss * 100 <= 15 * n)
            {
                result["change"] = json!(method.trend(rows, &reference, now));
            }
            let Some(cap) = valid.capacity(&personal) else {
                return Some("配比覆盖不足");
            };
            let remaining = cap * (1. - used / 100.).max(0.);
            result["personal"] = json!(cap);
            result["remaining"] = json!(remaining);
            result["canLock"] = json!(error <= 0.25 && fixed.is_some());
            if web && active.len() >= 8 {
                let mut sizes: Vec<_> = active
                    .iter()
                    .map(Call::tokens)
                    .filter(|n| *n > 0.)
                    .collect();
                sizes.sort_by(f64::total_cmp);
                if sizes.len() >= 8 {
                    result["turns"] = json!([
                        (remaining / sizes[sizes.len() * 3 / 4]).floor(),
                        (remaining / sizes[sizes.len() / 4]).floor()
                    ]);
                }
            }
            if error <= 0.25 {
                let errors = method.rolling(recent);
                let mut models = Vec::new();
                for (id, r) in &valid.rates {
                    let rate = if web {
                        r.coeff[0]
                    } else {
                        math::compute_composite_per_m(r.coeff[0], r.coeff[1], r.coeff[2])
                    };
                    let (n, sum) = errors.get(id).copied().unwrap_or_default();
                    let err = (n >= 2).then(|| sum / n as f64);
                    let usable = err.is_none_or(|v| v <= 0.35);
                    let detail = usable && matches!(r.mode, "三项拟合" | "价格辅助");
                    models.push(
                        json!({"id":id, "perMillion":usable.then_some(rate), "samples":r.n,
                      "mode":r.mode,"rates":detail.then_some(r.coeff),"tested":n,"error":err,
                      "standardTokens":(usable && rate>0.).then(||100.*M/rate)}),
                    );
                }
                result["modelRates"] = Value::Array(models);
            }
            None
        })();
        if let Some(reason) = reason {
            result["reason"] = json!(reason);
        }
        windows.push(result);
    }
    if !web
        && !wb
        && current
            .windows
            .first()
            .and_then(Option::as_ref)
            .and_then(|w| w.minutes)
            == Some(300)
        && current
            .windows
            .get(1)
            .and_then(Option::as_ref)
            .and_then(|w| w.minutes)
            == Some(10080)
    {
        link(&mut windows, &rows_by_window, now);
    }
    let limiting = windows
        .iter()
        .filter(|w| w["remaining"].is_number())
        .min_by(|a, b| {
            a["remaining"]
                .as_f64()
                .unwrap()
                .total_cmp(&b["remaining"].as_f64().unwrap())
        });
    json!({"capacities":capacities,"pool":pool,"epoch":epoch,"personal":(personal.mass>0.).then_some(&personal),"windows":windows,"limiting":limiting,"modes":modes})
}

#[cfg(test)]
mod tests;
