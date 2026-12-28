use super::{classify_model_pool, ModelPriceEntry};
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn is_dated_snapshot_suffix(key: &str) -> bool {
    let bytes = key.as_bytes();
    let len = bytes.len();
    if len >= 11 && bytes[len - 11] == b'-' && bytes[len - 6] == b'-' && bytes[len - 3] == b'-' {
        let y = &bytes[len - 10..len - 6];
        let m = &bytes[len - 5..len - 3];
        let d = &bytes[len - 2..len];
        if y.iter().all(|b| b.is_ascii_digit())
            && m.iter().all(|b| b.is_ascii_digit())
            && d.iter().all(|b| b.is_ascii_digit())
        {
            return true;
        }
    }
    if len >= 9 && matches!(bytes[len - 9], b'-' | b'@') {
        let tail = &bytes[len - 8..len];
        if tail.iter().all(|b| b.is_ascii_digit())
            && (tail.starts_with(b"20") || tail.starts_with(b"19"))
        {
            return true;
        }
    }
    if len >= 6 && bytes[len - 6] == b'-' && bytes[len - 3] == b'-' {
        let m = &bytes[len - 5..len - 3];
        let d = &bytes[len - 2..len];
        if m.iter().all(|b| b.is_ascii_digit()) && d.iter().all(|b| b.is_ascii_digit()) {
            if let (Ok(ms), Ok(ds)) = (std::str::from_utf8(m), std::str::from_utf8(d)) {
                if let (Ok(mv), Ok(dv)) = (ms.parse::<u8>(), ds.parse::<u8>()) {
                    if (1..=12).contains(&mv) && (1..=31).contains(&dv) {
                        return true;
                    }
                }
            }
        }
    }
    if len >= 5 && bytes[len - 5] == b'-' {
        let tail = &bytes[len - 4..len];
        if tail.iter().all(|b| b.is_ascii_digit()) {
            if let (Ok(ms), Ok(ds)) = (
                std::str::from_utf8(&tail[..2]),
                std::str::from_utf8(&tail[2..]),
            ) {
                if let (Ok(mv), Ok(dv)) = (ms.parse::<u8>(), ds.parse::<u8>()) {
                    if (1..=12).contains(&mv) && (1..=31).contains(&dv) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(super) fn wanted_pricing_prefixes() -> &'static [&'static str] {
    &[
        "gemini-2.5-pro",
        "gemini-2.5-flash",
        "gemini-2.0-flash",
        "gemini-3",
        "gemini-4",
        "claude-sonnet-",
        "claude-opus-",
        "claude-haiku-",
        "claude-3-",
        "gpt-4o",
        "gpt-4.1",
        "gpt-5",
        "o3",
        "o4-mini",
        "deepseek",
        "qwen",
        "kimi",
        "moonshot",
        "glm",
        "minimax",
        "hunyuan",
        "hy4",
        "grok",
        "llama",
        "mistral",
    ]
}

/// 按 3 级优先级解析 LiteLLM 模型价格（3=裸键或原厂，2=主流云厂商如 tencent/，1=其他单层前缀）
pub(crate) fn parse_litellm_pricing_map(
    obj: &serde_json::Map<String, Value>,
) -> HashMap<String, (u8, ModelPriceEntry)> {
    const FIRST_PARTY: &[&str] = &[
        "gemini",
        "anthropic",
        "openai",
        "deepseek",
        "minimax",
        "moonshot",
        "zai",
        "zhipu",
        "qwen",
        "xai",
    ];
    const MAJOR_CLOUD: &[&str] = &[
        "tencent",
        "dashscope",
        "volcengine",
        "vertex_ai",
        "bedrock",
        "azure",
    ];
    let wanted_prefixes = wanted_pricing_prefixes();
    let mut by_key: HashMap<String, (u8, ModelPriceEntry)> = HashMap::new();

    for (k, v) in obj {
        if k.contains(':') {
            continue;
        }
        if let Some(mode) = v.get("mode").and_then(|x| x.as_str()) {
            if !mode.is_empty() && !mode.eq_ignore_ascii_case("chat") {
                continue;
            }
        }
        let (prio, clean_key) = if let Some((provider, rest)) = k.split_once('/') {
            if rest.is_empty() || rest.contains('/') {
                continue;
            }
            let pl = provider.to_ascii_lowercase();
            let p = if FIRST_PARTY.contains(&pl.as_str()) {
                3u8
            } else if MAJOR_CLOUD.contains(&pl.as_str()) {
                2u8
            } else {
                1u8
            };
            (p, rest)
        } else {
            (3u8, k.as_str())
        };
        let kl = clean_key.to_ascii_lowercase();
        if !wanted_prefixes.iter().any(|p| kl.starts_with(p)) || is_dated_snapshot_suffix(&kl) {
            continue;
        }
        let Some(in_tok) = v.get("input_cost_per_token").and_then(|x| x.as_f64()) else {
            continue;
        };
        let Some(out_tok) = v.get("output_cost_per_token").and_then(|x| x.as_f64()) else {
            continue;
        };
        if in_tok <= 0.0 || out_tok <= 0.0 {
            continue;
        }
        let cr_tok = v
            .get("cache_read_input_token_cost")
            .or_else(|| v.get("input_cost_per_token_cache_hit"))
            .and_then(|x| x.as_f64())
            .unwrap_or(in_tok * 0.1);
        let max_inp = v
            .get("max_input_tokens")
            .or_else(|| v.get("max_tokens"))
            .and_then(|x| x.as_u64());
        let entry = ModelPriceEntry {
            display_name: clean_key.to_string(),
            pool: classify_model_pool(clean_key).to_string(),
            model_key: clean_key.to_string(),
            input_per_m: in_tok * 1_000_000.0,
            cache_read_per_m: cr_tok * 1_000_000.0,
            output_per_m: out_tok * 1_000_000.0,
            max_input_tokens: max_inp,
        };
        let should_insert = match by_key.get(&kl) {
            Some((prev_prio, _)) => prio > *prev_prio,
            None => true,
        };
        if should_insert {
            by_key.insert(kl, (prio, entry));
        }
    }
    by_key
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        if ch == '<' {
            in_tag = true;
            out.push(' ');
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            out.push(ch);
        }
    }
    out.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn parse_first_usd_price(text: &str) -> Option<f64> {
    let idx = text.find('$')?;
    let rest = &text[idx + 1..];
    let num_str: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v = num_str.parse::<f64>().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

pub(super) fn extract_html_blocks(haystack: &str, open_tag: &str, close_tag: &str) -> Vec<String> {
    let low = haystack.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(rel_start) = low[pos..].find(open_tag) {
        let start = pos + rel_start;
        let Some(open_end_rel) = low[start..].find('>') else {
            break;
        };
        let body_start = start + open_end_rel + 1;
        let Some(end_rel) = low[body_start..].find(close_tag) else {
            break;
        };
        let body_end = body_start + end_rel;
        out.push(haystack[body_start..body_end].to_string());
        pos = body_end + close_tag.len();
    }
    out
}

pub(super) fn extract_table_cells(tr_html: &str) -> Vec<String> {
    let low = tr_html.to_ascii_lowercase();
    let mut cells = Vec::new();
    let mut pos = 0usize;
    while pos < low.len() {
        let td_pos = low[pos..].find("<td");
        let th_pos = low[pos..].find("<th");
        let next = match (td_pos, th_pos) {
            (Some(a), Some(b)) => Some((a.min(b), a <= b)),
            (Some(a), None) => Some((a, true)),
            (None, Some(b)) => Some((b, false)),
            (None, None) => None,
        };
        let Some((rel, is_td)) = next else {
            break;
        };
        let start = pos + rel;
        let Some(open_end_rel) = low[start..].find('>') else {
            break;
        };
        let inner_start = start + open_end_rel + 1;
        let close = if is_td { "</td>" } else { "</th>" };
        let Some(end_rel) = low[inner_start..].find(close) else {
            break;
        };
        cells.push(strip_html_tags(
            &tr_html[inner_start..inner_start + end_rel],
        ));
        pos = inner_start + end_rel + close.len();
    }
    cells
}

fn extract_google_model_key(section: &str) -> Option<String> {
    let marker = "](/docs/models/";
    let pos = section.find(marker)?;
    let before = &section[..pos];
    let back_end = before.rfind('`')?;
    let back_start = before[..back_end].rfind('`')?;
    let id = before[back_start + 1..back_end].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_ascii_lowercase())
    }
}

/// 解析 Google AI Studio 官方 `pricing.md.txt`，仅提取每个模型章节下 `Standard` 表的 Paid Tier 单价。
pub fn parse_google_ai_studio_pricing_md(md: &str) -> Vec<ModelPriceEntry> {
    let mut entries: HashMap<String, ModelPriceEntry> = HashMap::new();
    for (idx, chunk) in md.split("\n## ").enumerate() {
        let section = if idx == 0 {
            match chunk.strip_prefix("## ") {
                Some(s) => s,
                None => continue,
            }
        } else {
            chunk
        };
        let first_line = section.lines().next().unwrap_or("").trim();
        let display_name = first_line
            .split("{#")
            .next()
            .unwrap_or(first_line)
            .trim()
            .to_string();
        let Some(model_key) = extract_google_model_key(section) else {
            continue;
        };
        let Some(std_pos) = section.find("Standard") else {
            continue;
        };
        let after_std = &section[std_pos + "Standard".len()..];
        let low_after = after_std.to_ascii_lowercase();
        let Some(tbl_rel) = low_after.find("<table") else {
            continue;
        };
        let before_tbl = &low_after[..tbl_rel];
        if before_tbl.contains("batch")
            || before_tbl.contains("flex")
            || before_tbl.contains("priority")
            || before_tbl.contains("contributor")
        {
            continue;
        }
        let tbl_slice = &after_std[tbl_rel..];
        let tbl_low = tbl_slice.to_ascii_lowercase();
        let Some(tbl_end_rel) = tbl_low.find("</table>") else {
            continue;
        };
        let table_html = &tbl_slice[..tbl_end_rel + "</table>".len()];
        let tbody_html = extract_html_blocks(table_html, "<tbody", "</tbody>")
            .into_iter()
            .next()
            .unwrap_or_else(|| table_html.to_string());

        let mut input_per_m: Option<f64> = None;
        let mut output_per_m: Option<f64> = None;
        let mut cache_per_m: Option<f64> = None;

        for tr in extract_html_blocks(&tbody_html, "<tr", "</tr>") {
            let cells = extract_table_cells(&tr);
            if cells.len() < 2 {
                continue;
            }
            let label = cells[0].to_ascii_lowercase();
            let paid_col = cells.last().map(|s| s.as_str()).unwrap_or("");
            if label.contains("input price") && input_per_m.is_none() {
                input_per_m = parse_first_usd_price(paid_col);
            } else if label.contains("output price") && output_per_m.is_none() {
                output_per_m = parse_first_usd_price(paid_col);
            } else if label.contains("context caching price") && cache_per_m.is_none() {
                cache_per_m = parse_first_usd_price(paid_col);
            }
        }

        let (Some(in_p), Some(out_p)) = (input_per_m, output_per_m) else {
            continue;
        };
        if !(in_p > 0.0 && out_p >= in_p) {
            continue;
        }
        let cr_p = cache_per_m.unwrap_or(in_p * 0.05);
        let max_input_tokens = Some(
            if model_key.contains("neon")
                || model_key.contains("hydrogen")
                || model_key.contains("helium")
                || model_key.contains("carbon")
            {
                512_000
            } else {
                1_000_000
            },
        );
        let base_entry = ModelPriceEntry {
            model_key: model_key.clone(),
            display_name: if display_name.is_empty() {
                model_key.clone()
            } else {
                display_name
            },
            pool: classify_model_pool(&model_key).to_string(),
            input_per_m: in_p,
            cache_read_per_m: cr_p,
            output_per_m: out_p,
            max_input_tokens,
        };
        entries.insert(model_key.clone(), base_entry.clone());

        let alias = match model_key.as_str() {
            "gemini-helium" => Some("gemini-4-helium"),
            "gemini-4-helium" => Some("gemini-helium"),
            "gemini-neon" => Some("gemini-4-neon"),
            "gemini-4-neon" => Some("gemini-neon"),
            "gemini-hydrogen" => Some("gemini-4-hydrogen"),
            "gemini-4-hydrogen" => Some("gemini-hydrogen"),
            "gemini-carbon" => Some("gemini-4-carbon"),
            "gemini-4-carbon" => Some("gemini-carbon"),
            _ => None,
        };
        if let Some(ak) = alias {
            entries
                .entry(ak.to_string())
                .or_insert_with(|| ModelPriceEntry {
                    model_key: ak.to_string(),
                    ..base_entry
                });
        }
    }
    let mut out: Vec<ModelPriceEntry> = entries.into_values().collect();
    out.sort_by(|a, b| a.model_key.cmp(&b.model_key));
    out
}
