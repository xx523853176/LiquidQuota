use crate::config::{AppConfig, QuotaCache, QuotaSnapshot};
use crate::providers::google_web::{format_reset_countdown, now_unix_secs};
use chrono::{Local, Timelike};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const FALLBACK_BUBBLES_JSON: &str = include_str!("../../bubbles.json");
const SMALL_CHANGE_COOLDOWN_SECS: u64 = 180;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToastItem {
    pub label: String,
    pub accent: String,
    pub pct: String,
    pub delta: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToastPayload {
    pub source_label: String,
    pub badge_text: String,
    pub text: String,
    pub accent: String,
    pub duration_ms: u64,
    pub anchor: String,
    pub pointer_offset: f64,
    #[serde(default)]
    pub items: Vec<ToastItem>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct BubbleSettings {
    streak_threshold: u32,
    streak_window_sec: u64,
    idle_interval_min: u64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct TimePeriod {
    id: String,
    label: String,
    start_hour: i32,
    end_hour: i32,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct BubblesDoc {
    settings: BubbleSettings,
    time_periods: Vec<TimePeriod>,
    refs: HashMap<String, Value>,
    scenes: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default)]
struct PrevSourceState {
    identity: String,
    cur: Option<f64>,
    cur_reset_ts: Option<f64>,
    wk: Option<f64>,
    wk_reset_ts: Option<f64>,
}

fn observation_identity(c: &QuotaCache, id: &str) -> String {
    match id {
        "codex" => format!(
            "{}:{}:{:?}:{:?}",
            c.codex.account_tag, c.codex.plan, c.codex.cur_minutes, c.codex.wk_minutes
        ),
        "ag_gem" | "ag_cg" => format!("{}:{}", c.agy.plan, c.agy.mode),
        "gem" => c.gemini_plan.clone().unwrap_or_default(),
        _ => String::new(),
    }
}

pub struct BubbleEngine {
    doc: BubblesDoc,
    loaded_mtime: Option<SystemTime>,
    rng_state: u64,
    last_indices: HashMap<String, usize>,
    initialized: bool,
    prev_sources: HashMap<String, PrevSourceState>,
    warn_levels: HashMap<String, u8>,
    countdown_sent_ts: HashMap<String, f64>,
    streak_count: u32,
    last_increase_ts: Option<Instant>,
    last_activity_ts: Instant,
    last_idle_bubble_ts: Option<Instant>,
    last_small_change_toast_ts: HashMap<String, Instant>,
    test_cycle_idx: usize,
}

impl BubbleEngine {
    pub fn new(data_dir: &Path) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let mut engine = Self {
            doc: Self::parse_fallback(),
            loaded_mtime: None,
            rng_state: seed ^ 0xA076_1D64_78BD_642F,
            last_indices: HashMap::new(),
            initialized: false,
            prev_sources: HashMap::new(),
            warn_levels: HashMap::new(),
            countdown_sent_ts: HashMap::new(),
            streak_count: 0,
            last_increase_ts: None,
            last_activity_ts: Instant::now(),
            last_idle_bubble_ts: None,
            last_small_change_toast_ts: HashMap::new(),
            test_cycle_idx: 0,
        };
        engine.reload_if_needed(data_dir);
        engine
    }

    fn parse_fallback() -> BubblesDoc {
        serde_json::from_str::<BubblesDoc>(FALLBACK_BUBBLES_JSON).unwrap_or_default()
    }

    pub fn reload_if_needed(&mut self, data_dir: &Path) {
        let path = data_dir.join("bubbles.json");
        let meta_mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
        match (meta_mtime, self.loaded_mtime) {
            (Some(mt), Some(prev)) if mt == prev => return,
            (Some(mt), _) => {
                if let Ok(text) = fs::read_to_string(&path) {
                    if let Ok(parsed) = serde_json::from_str::<BubblesDoc>(&text) {
                        self.doc = parsed;
                        self.loaded_mtime = Some(mt);
                        return;
                    }
                }
            }
            (None, Some(_)) => {
                self.doc = Self::parse_fallback();
                self.loaded_mtime = None;
            }
            (None, None) => {}
        }
    }

    fn next_rand(&mut self) -> usize {
        let mut x = self.rng_state;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = x;
        x as usize
    }

    fn pick_non_repeating(&mut self, key: &str, items: &[String]) -> Option<String> {
        if items.is_empty() {
            return None;
        }
        if items.len() == 1 {
            self.last_indices.insert(key.to_string(), 0);
            return Some(items[0].clone());
        }
        let mut idx = self.next_rand() % items.len();
        if let Some(&prev) = self.last_indices.get(key) {
            if idx == prev {
                idx = (idx + 1 + (self.next_rand() % (items.len() - 1))) % items.len();
            }
        }
        self.last_indices.insert(key.to_string(), idx);
        Some(items[idx].clone())
    }

    fn current_period(&self) -> (String, String, String, String) {
        let now = Local::now();
        let hour = now.hour() as i32;
        let time_str = now.format("%H:%M").to_string();
        let hour_str = hour.to_string();

        for p in &self.doc.time_periods {
            let matched = if p.start_hour < p.end_hour {
                hour >= p.start_hour && hour < p.end_hour
            } else if p.start_hour > p.end_hour {
                hour >= p.start_hour || hour < p.end_hour
            } else {
                true
            };
            if matched {
                return (p.id.clone(), p.label.clone(), time_str, hour_str);
            }
        }
        (
            "morning".to_string(),
            "今日".to_string(),
            time_str,
            hour_str,
        )
    }

    fn resolve_ref(&mut self, name: &str, period_id: &str) -> Option<String> {
        let val = self.doc.refs.get(name)?.clone();
        match val {
            Value::Array(arr) => {
                let strs: Vec<String> = arr
                    .into_iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                self.pick_non_repeating(&format!("ref:{name}"), &strs)
            }
            Value::Object(map) => {
                if let Some(arr) = map.get(period_id).and_then(|v| v.as_array()) {
                    let strs: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect();
                    return self.pick_non_repeating(&format!("ref:{name}:{period_id}"), &strs);
                }
                for (k, v) in map {
                    if let Some(arr) = v.as_array() {
                        let strs: Vec<String> = arr
                            .iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect();
                        if !strs.is_empty() {
                            return self.pick_non_repeating(&format!("ref:{name}:{k}"), &strs);
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn expand_refs(&mut self, input: &str, period_id: &str) -> String {
        let mut cur = input.to_string();
        for _ in 0..2 {
            let mut out = String::with_capacity(cur.len());
            let mut rest = cur.as_str();
            let mut changed = false;
            while let Some(start) = rest.find("{ref:") {
                out.push_str(&rest[..start]);
                let after = &rest[start + 5..];
                if let Some(end) = after.find('}') {
                    let ref_name = after[..end].trim();
                    if let Some(rep) = self.resolve_ref(ref_name, period_id) {
                        out.push_str(&rep);
                        changed = true;
                    } else {
                        out.push_str(&rest[start..start + 5 + end + 1]);
                    }
                    rest = &after[end + 1..];
                } else {
                    out.push_str(&rest[start..]);
                    rest = "";
                    break;
                }
            }
            out.push_str(rest);
            cur = out;
            if !changed {
                break;
            }
        }
        cur
    }

    fn render_scene(
        &mut self,
        scene: &str,
        extra_vars: &[(&str, String)],
        source_label: &str,
        badge_text: &str,
        accent: &str,
        duration_ms: u64,
    ) -> Option<ToastPayload> {
        let templates = self.doc.scenes.get(scene)?.clone();
        self.render_templates(
            &format!("scene:{scene}"),
            &templates,
            extra_vars,
            source_label,
            badge_text,
            accent,
            duration_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_templates(
        &mut self,
        pick_key: &str,
        templates: &[String],
        extra_vars: &[(&str, String)],
        source_label: &str,
        badge_text: &str,
        accent: &str,
        duration_ms: u64,
    ) -> Option<ToastPayload> {
        let raw = self.pick_non_repeating(pick_key, templates)?;
        let (period_id, period_label, time_str, hour_str) = self.current_period();

        let mut text = raw;
        if text.contains("{period_greeting}") {
            let greeting = self
                .resolve_ref("period_greeting", &period_id)
                .unwrap_or_else(|| "呼噜～你好呀".to_string());
            text = text.replace("{period_greeting}", &greeting);
        }
        text = self.expand_refs(&text, &period_id);

        let mut vars: HashMap<String, String> = HashMap::new();
        vars.insert("time".to_string(), time_str);
        vars.insert("hour".to_string(), hour_str);
        vars.insert("period".to_string(), period_label);
        vars.insert("period_id".to_string(), period_id);
        for (k, v) in extra_vars {
            vars.insert((*k).to_string(), v.clone());
        }

        let mut out = String::with_capacity(text.len() + 16);
        let mut rest = text.as_str();
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            if let Some(end) = after.find('}') {
                let key = &after[..end];
                if let Some(val) = vars.get(key) {
                    out.push_str(val);
                } else {
                    out.push('{');
                    out.push_str(key);
                    out.push('}');
                }
                rest = &after[end + 1..];
            } else {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
        out.push_str(rest);

        Some(ToastPayload {
            source_label: source_label.to_string(),
            badge_text: badge_text.to_string(),
            text: out,
            accent: accent.to_string(),
            duration_ms,
            anchor: "top".to_string(),
            pointer_offset: 0.0,
            items: Vec::new(),
        })
    }

    fn source_accent(id: &str) -> &'static str {
        match id {
            "gem" => "#5B9BFF",
            "ag_gem" => "#9D7BFF",
            "ag_cg" => "#F06A9E",
            "codex" => "#788493",
            "wb" => "#2ED1B2",
            "studio" => "#34C78A",
            _ => "#5B9BFF",
        }
    }

    fn format_pct(v: f64) -> String {
        if (v - v.round()).abs() < 0.05 {
            format!("{}%", v.round() as i64)
        } else {
            format!("{v:.1}%")
        }
    }

    fn format_delta(d: f64) -> String {
        if (d - d.round()).abs() < 0.05 {
            format!("+{}%", d.round() as i64)
        } else {
            format!("+{d:.1}%")
        }
    }

    fn source_reset_ts(cache: &QuotaCache, id: &str) -> (Option<f64>, Option<f64>) {
        match id {
            "gem" => (cache.current_reset_ts, cache.weekly_reset_ts),
            "ag_gem" => (cache.agy.gem_cur_reset_ts, cache.agy.gem_wk_reset_ts),
            "codex" => (cache.codex.cur_reset_ts, cache.codex.wk_reset_ts),
            "ag_cg" => (cache.agy.cg_cur_reset_ts, cache.agy.cg_wk_reset_ts),
            _ => (None, None),
        }
    }

    fn source_reset_str(cache: &QuotaCache, id: &str) -> (String, String) {
        match id {
            "gem" => (cache.current_reset.clone(), cache.weekly_reset.clone()),
            "ag_gem" => (
                cache.agy.gem_cur_reset.clone(),
                cache.agy.gem_wk_reset.clone(),
            ),
            "codex" => (cache.codex.reset(false), cache.codex.reset(true)),
            "ag_cg" => (
                cache.agy.cg_cur_reset.clone(),
                cache.agy.cg_wk_reset.clone(),
            ),
            _ => (String::new(), String::new()),
        }
    }

    pub fn on_quota_updated(
        &mut self,
        data_dir: &Path,
        cfg: &AppConfig,
        cache: &QuotaCache,
        snapshot: &QuotaSnapshot,
    ) -> Option<ToastPayload> {
        self.reload_if_needed(data_dir);

        if !self.initialized {
            for s in &snapshot.sources {
                if !s.has_data || s.stale {
                    continue;
                }
                let (cur_ts, wk_ts) = Self::source_reset_ts(cache, &s.id);
                self.prev_sources.insert(
                    s.id.clone(),
                    PrevSourceState {
                        identity: observation_identity(cache, &s.id),
                        cur: s.cur,
                        cur_reset_ts: cur_ts,
                        wk: s.wk,
                        wk_reset_ts: wk_ts,
                    },
                );
                let peak = s.cur.unwrap_or(0.0).max(s.wk.unwrap_or(0.0));
                let init_lvl = if s.exhausted {
                    3
                } else if peak >= 90.0 {
                    2
                } else if peak >= 75.0 {
                    1
                } else {
                    0
                };
                self.warn_levels.insert(s.id.clone(), init_lvl);
            }
            self.initialized = true;
            return None;
        }

        let now_unix = now_unix_secs();
        let mut recovery = Vec::new();
        let mut resets: Vec<(String, bool)> = Vec::new(); // (source_name, is_weekly)
        let mut reset_ids: Vec<String> = Vec::new();
        let mut warns: Vec<(String, f64, u8, String)> = Vec::new(); // (source_name, peak, lvl, reset_cd)
        let mut countdown_candidate: Option<(String, f64, i64, String)> = None;
        let mut increases: Vec<(String, String, &'static str, f64, f64)> = Vec::new(); // (source_id, source_name, accent, pct, delta)

        for s in &snapshot.sources {
            if !s.has_data || s.stale {
                continue;
            }
            let (cur_ts, wk_ts) = Self::source_reset_ts(cache, &s.id);
            let identity = observation_identity(cache, &s.id);
            let prev = self
                .prev_sources
                .get(&s.id)
                .filter(|p| p.identity == identity)
                .cloned()
                .unwrap_or_default();
            use crate::quota_log::events::{compare, label, Change};
            let mut did_reset = false;
            let mut high = [s.cur, s.wk];
            let mut rises = [0., 0.];
            for (i, (old, new, ot, nt)) in [
                (prev.cur, s.cur, prev.cur_reset_ts, cur_ts),
                (prev.wk, s.wk, prev.wk_reset_ts, wk_ts),
            ]
            .into_iter()
            .enumerate()
            {
                let (Some(a), Some(b)) = (old, new) else {
                    continue;
                };
                if !matches!(s.id.as_str(), "ag_gem" | "ag_cg" | "codex" | "gem") {
                    rises[i] = (b - a).max(0.);
                    continue;
                }
                let change = compare(a, b, ot, nt, now_unix);
                match change {
                    Change::Hold => high[i] = Some(a),
                    Change::Rise(delta) => rises[i] = delta,
                    Change::Reset if nt.is_some_and(|t| t > now_unix) => {
                        resets.push((s.name.clone(), i == 1));
                        did_reset = true;
                    }
                    _ => {
                        if let Some(note) = label(change, b) {
                            if let Some(t) = nt.filter(|_| matches!(change, Change::Moved(_))) {
                                let time = chrono::DateTime::from_timestamp(t as i64, 0)
                                    .map(|dt| {
                                        dt.with_timezone(&Local)
                                            .format("%m月%d日 %H:%M")
                                            .to_string()
                                    })
                                    .unwrap_or_default();
                                recovery.push(format!(
                                    "{} {} {note} · {time}",
                                    s.name,
                                    if i == 0 { "5h" } else { "7d" }
                                ));
                            } else {
                                recovery.push(format!(
                                    "{} {} {note}",
                                    s.name,
                                    if i == 0 { "5h" } else { "7d" }
                                ));
                            }
                        }
                    }
                }
            }
            if did_reset {
                reset_ids.push(s.id.clone());
                self.last_small_change_toast_ts.remove(&s.id);
            }

            // 高额预警（含等级 3 <95% 滞回防抖、普通 <70% 滞回防抖）
            let peak = s.cur.unwrap_or(0.0).max(s.wk.unwrap_or(0.0));
            let old_lvl = self.warn_levels.get(&s.id).copied().unwrap_or(0);
            let new_lvl = if s.exhausted {
                3
            } else if old_lvl == 3 && peak >= 95.0 {
                3
            } else if peak >= 90.0 {
                2
            } else if peak >= 75.0 {
                1
            } else if peak < 70.0 {
                0
            } else {
                old_lvl.min(1)
            };
            self.warn_levels.insert(s.id.clone(), new_lvl);
            if !did_reset && new_lvl > old_lvl {
                let mut cd_str = String::new();
                if new_lvl == 3 {
                    let (ts_opt, fb) = if s.cur_exhausted {
                        (cur_ts, s.cur_reset.as_str())
                    } else {
                        (wk_ts, s.wk_reset.as_str())
                    };
                    let raw_cd = format_reset_countdown(ts_opt, fb);
                    let trimmed = raw_cd.trim();
                    if !trimmed.is_empty()
                        && trimmed != "—"
                        && trimmed != "--"
                        && trimmed != "当前满额"
                    {
                        cd_str = trimmed.to_string();
                    }
                }
                warns.push((s.name.clone(), peak, new_lvl, cd_str));
            }

            // 5h 重置倒计时（5h 用量 >= 50% 且距重置 1~30 分钟，每周期一次）
            if s.has_weekly {
                if let (Some(cur_v), Some(ts)) = (s.cur, cur_ts) {
                    if cur_v >= 50.0 {
                        let left_secs = ts - now_unix;
                        let left_min = (left_secs / 60.0).ceil() as i64;
                        if (1..=30).contains(&left_min) {
                            let already = self
                                .countdown_sent_ts
                                .get(&s.id)
                                .map(|&pt| (ts - pt).abs() <= 120.0)
                                .unwrap_or(false);
                            if !already && countdown_candidate.is_none() {
                                self.countdown_sent_ts.insert(s.id.clone(), ts);
                                let cd = format_reset_countdown(Some(ts), &s.cur_reset);
                                countdown_candidate = Some((s.name.clone(), cur_v, left_min, cd));
                            }
                        }
                    }
                }
            }

            // 用量上涨变动
            if !did_reset {
                let [d_cur, d_wk] = rises;
                let best_delta = d_cur.max(d_wk);
                if best_delta >= 1.0 {
                    let display_pct = if d_cur >= d_wk {
                        s.cur.unwrap_or(peak)
                    } else {
                        s.wk.unwrap_or(peak)
                    };
                    increases.push((
                        s.id.clone(),
                        s.name.clone(),
                        Self::source_accent(&s.id),
                        display_pct,
                        best_delta,
                    ));
                }
            }

            self.prev_sources.insert(
                s.id.clone(),
                PrevSourceState {
                    identity,
                    cur: high[0],
                    cur_reset_ts: cur_ts,
                    wk: high[1],
                    wk_reset_ts: wk_ts,
                },
            );
        }

        if !increases.is_empty() {
            self.last_activity_ts = Instant::now();
            let window_sec = self.doc.settings.streak_window_sec.max(30);
            let within = self
                .last_increase_ts
                .map(|t| t.elapsed() <= Duration::from_secs(window_sec))
                .unwrap_or(false);
            self.streak_count = if within { self.streak_count + 1 } else { 1 };
            self.last_increase_ts = Some(Instant::now());
        }

        if !cfg.bubble_enabled {
            return None;
        }

        // 1. 额度重置庆祝
        if cfg.bubble_on_reset && !resets.is_empty() {
            if resets.len() >= 2 {
                let badge = format!("{} 源已重置", resets.len());
                return self.render_scene(
                    "multi_celebrate",
                    &[("count", resets.len().to_string())],
                    "多源汇总",
                    &badge,
                    "#34C78A",
                    6500,
                );
            }
            let (src, is_wk) = &resets[0];
            let (scene, badge) = if *is_wk {
                ("reset_wk", "每周已重置")
            } else {
                ("reset_5h", "5h 已重置")
            };
            return self.render_scene(
                scene,
                &[("source", src.clone())],
                src,
                badge,
                "#34C78A",
                6500,
            );
        }

        // 2. 高额预警（优先处理等级 3 已耗尽）
        if cfg.bubble_on_warn && !warns.is_empty() {
            let exhausted: Vec<&(String, f64, u8, String)> =
                warns.iter().filter(|w| w.2 == 3).collect();
            if !exhausted.is_empty() {
                if exhausted.len() >= 2 {
                    let first_cd = exhausted.iter().find_map(|w| {
                        if w.3.is_empty() {
                            None
                        } else {
                            Some(w.3.as_str())
                        }
                    });
                    let badge = if let Some(cd) = first_cd {
                        format!("100% · 已耗尽 ({cd})")
                    } else {
                        "100% · 已耗尽".to_string()
                    };
                    let templates = vec![
                        "{count} 处星域额度已彻底用尽，先休息一下等待重置满血复活吧~ {ref:kaomoji_sleepy}".to_string(),
                        "多线小鱼干已经 100% 见底啦（{count} 处），猫猫陪你歇一会儿等恢复喵✦".to_string(),
                        "{count} 处算力已全部耗尽，切换其他备用源或小憩片刻吧~ {ref:kaomoji_warn}".to_string(),
                    ];
                    return self.render_templates(
                        "scene:exhausted_multi",
                        &templates,
                        &[("count", exhausted.len().to_string())],
                        "多源汇总",
                        &badge,
                        "#F43F5E",
                        7400,
                    );
                }

                let (src, pct, _, cd) = exhausted[0];
                let p_str = Self::format_pct(*pct);
                let badge = if cd.is_empty() {
                    "100% · 已耗尽".to_string()
                } else {
                    format!("100% · 已耗尽 ({cd})")
                };
                let custom_scenes = self.doc.scenes.get("exhausted").cloned();
                let templates = if let Some(list) = custom_scenes.filter(|v| !v.is_empty()) {
                    list
                } else if !cd.is_empty() {
                    vec![
                        "{source} 额度已彻底用尽，先休息一下等 {countdown} 后满血复活吧~".to_string(),
                        "{source} 的小鱼干已经 100% 见底啦，还有 {countdown} 就重新补满，先喝口水歇会儿喵 {ref:kaomoji_sleepy}".to_string(),
                        "{source} 已完全触顶耗尽，距离下轮满血恢复还剩 {countdown} ✦".to_string(),
                        "呼噜…{source} 已经乖乖进入省电待机啦，等 {countdown} 后再一起出发吧~".to_string(),
                    ]
                } else {
                    vec![
                        "{source} 额度已彻底用尽，先休息一下或切换备用星域吧~ {ref:kaomoji_sleepy}".to_string(),
                        "{source} 的小鱼干已经 100% 见底啦，先歇一会儿等重置满血复活喵✦".to_string(),
                        "呼噜…{source} 已完全用尽，猫猫先打个盹等你切换其他模型咯 {ref:kaomoji_sleepy}".to_string(),
                    ]
                };
                let pick_key = if cd.is_empty() {
                    "scene:exhausted_nocd"
                } else {
                    "scene:exhausted"
                };
                return self.render_templates(
                    pick_key,
                    &templates,
                    &[
                        ("source", src.clone()),
                        ("pct", p_str.clone()),
                        ("val", p_str),
                        ("countdown", cd.clone()),
                    ],
                    src,
                    &badge,
                    "#F43F5E",
                    7400,
                );
            }

            let danger_cnt = warns.iter().filter(|w| w.2 >= 2).count();
            if danger_cnt >= 2 {
                let badge = format!("{danger_cnt} 源告急");
                return self.render_scene(
                    "multi_danger",
                    &[("count", danger_cnt.to_string())],
                    "多源汇总",
                    &badge,
                    "#FF6B7A",
                    7200,
                );
            }
            if warns.len() >= 2 {
                let badge = format!("{} 源注意", warns.len());
                return self.render_scene(
                    "multi_warn",
                    &[("count", warns.len().to_string())],
                    "多源汇总",
                    &badge,
                    "#FBBF24",
                    6800,
                );
            }
            let (src, pct, lvl, _) = &warns[0];
            let p_str = Self::format_pct(*pct);
            let (scene, accent, dur, badge) = if *lvl >= 2 {
                ("warn_90", "#FF6B7A", 7200, format!("{pct:.1}% · 告急"))
            } else {
                ("warn_75", "#FBBF24", 6600, format!("{pct:.1}% · 注意"))
            };
            return self.render_scene(
                scene,
                &[
                    ("source", src.clone()),
                    ("pct", p_str.clone()),
                    ("val", p_str),
                ],
                src,
                &badge,
                accent,
                dur,
            );
        }

        if cfg.bubble_on_change && !recovery.is_empty() {
            return Some(ToastPayload {
                source_label: "额度变化".into(),
                badge_text: "余额已更新".into(),
                text: recovery.join(" · "),
                accent: Self::source_accent("gem").into(),
                duration_ms: 5200,
                anchor: String::new(),
                pointer_offset: 0.,
                items: Vec::new(),
            });
        }
        // 3. 重置倒计时
        if cfg.bubble_on_countdown {
            if let Some((src, pct, left_min, cd)) = countdown_candidate {
                let p_str = Self::format_pct(pct);
                let m_str = left_min.to_string();
                let badge = format!("{left_min}m 后重置");
                return self.render_scene(
                    "countdown",
                    &[
                        ("source", src.clone()),
                        ("pct", p_str.clone()),
                        ("val", p_str),
                        ("left_min", m_str.clone()),
                        ("mins", m_str),
                        ("countdown", cd),
                    ],
                    &src,
                    &badge,
                    "#5B9BFF",
                    6400,
                );
            }
        }

        // 4. 用量上涨变动 & 专注连击（分源 180s 小幅变动防打扰冷却；大幅跳变 >=15% 豁免）
        if cfg.bubble_on_change && !increases.is_empty() {
            let now_inst = Instant::now();
            let cooldown = Duration::from_secs(SMALL_CHANGE_COOLDOWN_SECS);
            let eligible_increases: Vec<&(String, String, &'static str, f64, f64)> = increases
                .iter()
                .filter(|(id, _, _, _, delta)| {
                    *delta >= 15.0
                        || self
                            .last_small_change_toast_ts
                            .get(id)
                            .map(|t| now_inst.saturating_duration_since(*t) >= cooldown)
                            .unwrap_or(true)
                })
                .collect();

            if eligible_increases.is_empty() {
                return None;
            }

            if eligible_increases.len() >= 2 {
                let badge = format!("{} 源变动", eligible_increases.len());
                let items: Vec<ToastItem> = eligible_increases
                    .iter()
                    .map(|(_, name, accent, pct, delta)| ToastItem {
                        label: name.clone(),
                        accent: (*accent).to_string(),
                        pct: format!("{pct:.1}%"),
                        delta: format!("+{delta:.1}%"),
                    })
                    .collect();
                if let Some(mut payload) = self.render_scene(
                    "change_multi",
                    &[("count", eligible_increases.len().to_string())],
                    "多源汇总",
                    &badge,
                    "#5B9BFF",
                    6400,
                ) {
                    for (id, _, _, _, _) in &eligible_increases {
                        self.last_small_change_toast_ts.insert(id.clone(), now_inst);
                    }
                    payload.items = items;
                    return Some(payload);
                }
                return None;
            }
            let (src_id, src, _, pct, delta) = eligible_increases[0];
            let p_str = Self::format_pct(*pct);
            let d_str = Self::format_delta(*delta);
            let badge = format!("+{delta:.1}% → {pct:.1}%");
            let streak_thr = self.doc.settings.streak_threshold.max(2);
            if self.streak_count >= streak_thr {
                let res = self.render_scene(
                    "streak",
                    &[
                        ("streak", self.streak_count.to_string()),
                        ("source", src.clone()),
                        ("pct", p_str.clone()),
                        ("val", p_str),
                        ("delta", d_str),
                    ],
                    src,
                    &badge,
                    "#9D7BFF",
                    6400,
                );
                if res.is_some() {
                    self.last_small_change_toast_ts
                        .insert(src_id.clone(), now_inst);
                }
                return res;
            }
            let (scene, accent) = if *delta >= 15.0 {
                ("change_big", "#9D7BFF")
            } else {
                ("change_small", "#5B9BFF")
            };
            let res = self.render_scene(
                scene,
                &[
                    ("source", src.clone()),
                    ("pct", p_str.clone()),
                    ("val", p_str),
                    ("delta", d_str),
                ],
                src,
                &badge,
                accent,
                5800,
            );
            if res.is_some() {
                self.last_small_change_toast_ts
                    .insert(src_id.clone(), now_inst);
            }
            return res;
        }

        None
    }

    pub fn on_idle_tick(&mut self, data_dir: &Path, cfg: &AppConfig) -> Option<ToastPayload> {
        self.reload_if_needed(data_dir);
        if !cfg.bubble_enabled || !cfg.bubble_on_idle {
            return None;
        }
        let iv_min = self.doc.settings.idle_interval_min.max(1);
        let iv_dur = Duration::from_secs(iv_min * 60);
        if self.last_activity_ts.elapsed() < iv_dur {
            return None;
        }
        if let Some(last_idle) = self.last_idle_bubble_ts {
            if last_idle.elapsed() < iv_dur {
                return None;
            }
        }
        self.last_idle_bubble_ts = Some(Instant::now());
        let idle_min = (self.last_activity_ts.elapsed().as_secs() / 60).max(iv_min);
        let badge = format!("静默 {idle_min}m");
        self.render_scene(
            "idle_companion",
            &[("idle_min", idle_min.to_string())],
            "桌面陪伴",
            &badge,
            "#9D7BFF",
            6400,
        )
    }

    pub fn poke_hakimi(
        &mut self,
        data_dir: &Path,
        cache: &QuotaCache,
        snapshot: &QuotaSnapshot,
    ) -> Option<ToastPayload> {
        self.reload_if_needed(data_dir);
        self.last_activity_ts = Instant::now();

        let has_any_data = snapshot.sources.iter().any(|s| s.has_data);
        if !has_any_data {
            return self.render_scene("poke_unauth", &[], "未登录", "需配置会话", "#9D7BFF", 6400);
        }

        let now_unix = now_unix_secs();
        let mut nearest: Option<(f64, String, String)> = None; // (left_secs, source_name, countdown)
        let mut best_src: Option<(f64, String)> = None;

        for s in &snapshot.sources {
            if !s.has_data || s.stale {
                continue;
            }
            let sp = s.cur.unwrap_or(0.0).max(s.wk.unwrap_or(0.0));
            if best_src.as_ref().map(|b| sp > b.0).unwrap_or(true) {
                best_src = Some((sp, s.name.clone()));
            }
            let (cur_ts, wk_ts) = Self::source_reset_ts(cache, &s.id);
            let (cur_fb, wk_fb) = Self::source_reset_str(cache, &s.id);
            for (ts_opt, fb) in [(cur_ts, cur_fb), (wk_ts, wk_fb)] {
                if let Some(ts) = ts_opt {
                    let left = ts - now_unix;
                    if left > 0.0 && nearest.as_ref().map(|n| left < n.0).unwrap_or(true) {
                        let cd = format_reset_countdown(Some(ts), &fb);
                        nearest = Some((left, s.name.clone(), cd));
                    }
                }
            }
        }

        let peak_val = best_src
            .as_ref()
            .map(|b| b.0)
            .or(snapshot.peak)
            .unwrap_or(0.0);
        let pct_str = Self::format_pct(peak_val);
        let top_src = best_src
            .map(|b| b.1)
            .unwrap_or_else(|| "Gemini".to_string());

        let is_exhausted = snapshot.sources.iter().any(|s| s.has_data && s.exhausted);
        let poke_accent = if is_exhausted { "#F43F5E" } else { "#9D7BFF" };

        if let Some((left_secs, near_label, countdown)) = nearest {
            let left_min = (left_secs / 60.0).ceil().max(1.0) as i64;
            let mins_str = left_min.to_string();
            let (scene, src_label, default_badge) = if left_min <= 30 {
                (
                    "poke_near_reset",
                    near_label.clone(),
                    format!("{left_min}m 后重置"),
                )
            } else {
                (
                    "poke_normal",
                    top_src.clone(),
                    format!("当前用量 {peak_val:.1}%"),
                )
            };
            let badge = if is_exhausted {
                "100% · 已耗尽".to_string()
            } else {
                default_badge
            };
            return self.render_scene(
                scene,
                &[
                    ("near_label", near_label),
                    ("countdown", countdown),
                    ("left_min", mins_str.clone()),
                    ("mins", mins_str),
                    ("pct", pct_str.clone()),
                    ("val", pct_str),
                    ("source", top_src),
                ],
                &src_label,
                &badge,
                poke_accent,
                6400,
            );
        }

        let badge = if is_exhausted {
            "100% · 已耗尽".to_string()
        } else {
            format!("当前用量 {peak_val:.1}%")
        };
        self.render_scene(
            "poke_steady",
            &[
                ("pct", pct_str.clone()),
                ("val", pct_str),
                ("source", top_src.clone()),
            ],
            &top_src,
            &badge,
            poke_accent,
            6000,
        )
    }

    pub fn next_test_toast(&mut self, data_dir: &Path) -> ToastPayload {
        self.reload_if_needed(data_dir);
        let idx = self.test_cycle_idx % 6;
        self.test_cycle_idx = (idx + 1) % 6;

        match idx {
            0 => self
                .render_scene(
                    "change_small",
                    &[
                        ("source", "Gemini".to_string()),
                        ("pct", "32.0%".to_string()),
                        ("val", "32.0%".to_string()),
                        ("delta", "+4.2%".to_string()),
                    ],
                    "Gemini",
                    "用量 32.0%",
                    "#60A5FA",
                    5800,
                )
                .unwrap_or_else(|| ToastPayload {
                    source_label: "Gemini".to_string(),
                    badge_text: "用量 32.0%".to_string(),
                    text: "Gemini 算力轻步前进到 32.0%（+4.2%），节奏稳稳的 (=^･ω･^=)".to_string(),
                    accent: "#60A5FA".to_string(),
                    duration_ms: 5800,
                    anchor: "top".to_string(),
                    pointer_offset: 0.0,
                    items: Vec::new(),
                }),
            1 => {
                let items = vec![
                    ToastItem {
                        label: "Gemini".to_string(),
                        accent: "#5B9BFF".to_string(),
                        pct: "13.2%".to_string(),
                        delta: "+1.2%".to_string(),
                    },
                    ToastItem {
                        label: "Antigravity · Gemini".to_string(),
                        accent: "#9D7BFF".to_string(),
                        pct: "92.1%".to_string(),
                        delta: "+3.4%".to_string(),
                    },
                    ToastItem {
                        label: "Antigravity · Claude".to_string(),
                        accent: "#F06A9E".to_string(),
                        pct: "46.8%".to_string(),
                        delta: "+2.1%".to_string(),
                    },
                ];
                let mut payload = self
                    .render_scene(
                        "change_multi",
                        &[("count", items.len().to_string())],
                        "多源汇总",
                        "3 源变动",
                        "#A78BFA",
                        6400,
                    )
                    .unwrap_or_else(|| ToastPayload {
                        source_label: "多源汇总".to_string(),
                        badge_text: "3 源变动".to_string(),
                        text: "哈基米同时监测到 3 处算力同步波动，正在高速发光喵✦".to_string(),
                        accent: "#A78BFA".to_string(),
                        duration_ms: 6400,
                        anchor: "top".to_string(),
                        pointer_offset: 0.0,
                        items: Vec::new(),
                    });
                payload.items = items;
                payload
            }
            2 => self
                .render_scene(
                    "warn_75",
                    &[
                        ("source", "Antigravity · Gemini".to_string()),
                        ("pct", "82.4%".to_string()),
                        ("val", "82.4%".to_string()),
                    ],
                    "Antigravity · Gemini",
                    "注意 82.4%",
                    "#FBBF24",
                    6400,
                )
                .unwrap_or_else(|| ToastPayload {
                    source_label: "Antigravity · Gemini".to_string(),
                    badge_text: "注意 82.4%".to_string(),
                    text: "琥珀星灯亮起：Antigravity · Gemini 已用 82.4%，注意分配剩余小鱼干喵✦".to_string(),
                    accent: "#FBBF24".to_string(),
                    duration_ms: 6400,
                    anchor: "top".to_string(),
                    pointer_offset: 0.0,
                    items: Vec::new(),
                }),
            3 => self
                .render_scene(
                    "warn_90",
                    &[
                        ("source", "Antigravity · Gemini".to_string()),
                        ("pct", "94.6%".to_string()),
                        ("val", "94.6%".to_string()),
                    ],
                    "Antigravity · Gemini",
                    "告急 94.6%",
                    "#FB7185",
                    6800,
                )
                .unwrap_or_else(|| ToastPayload {
                    source_label: "Antigravity · Gemini".to_string(),
                    badge_text: "告急 94.6%".to_string(),
                    text: "高危红灯！Antigravity · Gemini 飙升至 94.6%，建议切换备用星域缓一缓喵 ( >﹏<。)".to_string(),
                    accent: "#FB7185".to_string(),
                    duration_ms: 6800,
                    anchor: "top".to_string(),
                    pointer_offset: 0.0,
                    items: Vec::new(),
                }),
            4 => {
                let custom_scenes = self.doc.scenes.get("exhausted").cloned();
                let templates = custom_scenes.filter(|v| !v.is_empty()).unwrap_or_else(|| {
                    vec![
                        "{source} 额度已彻底用尽，先休息一下等 {countdown} 后满血复活吧~".to_string(),
                        "{source} 的小鱼干已经 100% 见底啦，还有 {countdown} 就重新补满，先喝口水歇会儿喵 {ref:kaomoji_sleepy}".to_string(),
                    ]
                });
                self.render_templates(
                    "scene:test_exhausted",
                    &templates,
                    &[
                        ("source", "Antigravity · Gemini".to_string()),
                        ("pct", "100%".to_string()),
                        ("val", "100%".to_string()),
                        ("countdown", "2h 15m".to_string()),
                    ],
                    "Antigravity · Gemini",
                    "已耗尽 100%",
                    "#E11D48",
                    7000,
                )
                .unwrap_or_else(|| ToastPayload {
                    source_label: "Antigravity · Gemini".to_string(),
                    badge_text: "已耗尽 100%".to_string(),
                    text: "Antigravity · Gemini 额度已彻底用尽，先休息一下等 2h 15m 后满血复活吧~".to_string(),
                    accent: "#E11D48".to_string(),
                    duration_ms: 7000,
                    anchor: "top".to_string(),
                    pointer_offset: 0.0,
                    items: Vec::new(),
                })
            }
            _ => self
                .render_scene(
                    "reset_5h",
                    &[("source", "Gemini".to_string())],
                    "Gemini",
                    "已重置 0.0%",
                    "#34D399",
                    6400,
                )
                .unwrap_or_else(|| ToastPayload {
                    source_label: "Gemini".to_string(),
                    badge_text: "已重置 0.0%".to_string(),
                    text: "叮咚✦ Gemini 睡醒伸个懒腰～5 小时额度满血复活，继续起飞喵 (=^･ω･^=)".to_string(),
                    accent: "#34D399".to_string(),
                    duration_ms: 6400,
                    anchor: "top".to_string(),
                    pointer_offset: 0.0,
                    items: Vec::new(),
                }),
        }
    }
}

pub fn agy_auth_disconnect_toast() -> ToastPayload {
    ToastPayload {
        source_label: "Antigravity".to_string(),
        badge_text: "需重新登录".to_string(),
        text: "登录已过期，当前显示旧缓存。右键挂件打开「偏好设置」→ 点击蓝色「登录 / 切换账号」重新登录即可恢复。"
            .to_string(),
        accent: BubbleEngine::source_accent("ag_gem").to_string(),
        duration_ms: 9000,
        anchor: "top".to_string(),
        pointer_offset: 0.0,
        items: Vec::new(),
    }
}
