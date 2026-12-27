use super::*;
use std::collections::HashSet;

pub(crate) const MAX_DOC_BYTES: usize = 2_000_000;
pub(crate) const MAX_INDEX_BYTES: usize = 1_000_000;
pub(crate) const MAX_DISCOVERY_PROBES: usize = 3;
pub(crate) const DEFAULT_QWEN_REGION: &str = "beijing";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QwenRegionTable {
    pub label: String,
    pub currency: String,
    pub rates: HashMap<String, [f64; 3]>,
}

#[derive(Debug, Clone, Copy)]
pub struct FeedSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub currency: &'static str,
    #[allow(dead_code)]
    pub region: Option<&'static str>,
    pub primary_url: &'static str,
    pub md_suffix: &'static str,
    pub allowed_hosts: &'static [&'static str],
    pub fallback_urls: &'static [&'static str],
    pub discovery_index_urls: &'static [&'static str],
    pub discovery_keywords: &'static [&'static str],
}

pub const GOOGLE_FEED: FeedSpec = FeedSpec {
    id: "google",
    label: "Google AI Studio",
    currency: "USD",
    region: Some("global"),
    primary_url: GOOGLE_AI_STUDIO_PRICING_URL,
    md_suffix: ".md.txt",
    allowed_hosts: &["aistudio.google.com", "ai.google.dev"],
    fallback_urls: &["https://ai.google.dev/gemini-api/docs/pricing.md.txt"],
    discovery_index_urls: &[
        "https://aistudio.google.com/llms.txt",
        "https://ai.google.dev/llms.txt",
        "https://ai.google.dev/sitemap.xml",
    ],
    discovery_keywords: &["pricing", "price"],
};

pub const FEEDS: [FeedSpec; 10] = [
    FeedSpec {
        id: "openai",
        label: "OpenAI",
        currency: "USD",
        region: Some("global"),
        primary_url: "https://developers.openai.com/api/docs/pricing",
        md_suffix: ".md",
        allowed_hosts: &["developers.openai.com", "platform.openai.com"],
        fallback_urls: &["https://developers.openai.com/api/docs/pricing.md"],
        discovery_index_urls: &[
            "https://developers.openai.com/llms.txt",
            "https://developers.openai.com/sitemap.xml",
        ],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "anthropic",
        label: "Anthropic",
        currency: "USD",
        region: Some("global"),
        primary_url: "https://platform.claude.com/docs/en/about-claude/pricing",
        md_suffix: ".md",
        allowed_hosts: &["platform.claude.com", "docs.anthropic.com"],
        fallback_urls: &["https://docs.anthropic.com/en/docs/about-claude/models/all-models.md"],
        discovery_index_urls: &[
            "https://platform.claude.com/llms.txt",
            "https://docs.anthropic.com/llms.txt",
        ],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "bigmodel",
        label: "智谱国内",
        currency: "CNY",
        region: Some("cn"),
        primary_url: "https://docs.bigmodel.cn/cn/guide/start/pricing",
        md_suffix: ".md",
        allowed_hosts: &["docs.bigmodel.cn"],
        fallback_urls: &["https://docs.bigmodel.cn/cn/guide/start/model-overview.md"],
        discovery_index_urls: &[
            "https://docs.bigmodel.cn/llms.txt",
            "https://docs.bigmodel.cn/sitemap.xml",
        ],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "zai",
        label: "Z.AI 国际",
        currency: "USD",
        region: Some("global"),
        primary_url: "https://docs.z.ai/guides/overview/pricing",
        md_suffix: ".md",
        allowed_hosts: &["docs.z.ai"],
        fallback_urls: &["https://docs.z.ai/guides/overview/pricing.md"],
        discovery_index_urls: &[
            "https://docs.z.ai/llms.txt",
            "https://docs.z.ai/sitemap.xml",
        ],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "deepseek",
        label: "DeepSeek",
        currency: "CNY",
        region: Some("cn"),
        primary_url: "https://api-docs.deepseek.com/zh-cn/quick_start/pricing",
        md_suffix: ".md",
        allowed_hosts: &["api-docs.deepseek.com"],
        fallback_urls: &["https://api-docs.deepseek.com/zh-cn/quick_start/pricing.md"],
        discovery_index_urls: &["https://api-docs.deepseek.com/sitemap.xml"],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "minimax",
        label: "MiniMax",
        currency: "CNY",
        region: Some("cn"),
        primary_url: "https://platform.minimax.cn/docs/pricing/overview",
        md_suffix: ".md",
        allowed_hosts: &["platform.minimax.cn", "platform.minimaxi.com"],
        fallback_urls: &["https://platform.minimaxi.com/docs/pricing/overview.md"],
        discovery_index_urls: &["https://platform.minimax.cn/docs/llms.txt"],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "kimi",
        label: "Kimi",
        currency: "CNY",
        region: Some("cn"),
        primary_url: "https://platform.kimi.com/docs/pricing/chat",
        md_suffix: "",
        allowed_hosts: &["platform.kimi.com", "platform.kimi.ai"],
        fallback_urls: &["https://platform.kimi.ai/docs/pricing/chat"],
        discovery_index_urls: &["https://platform.kimi.com/docs/llms.txt"],
        discovery_keywords: &["pricing", "price"],
    },
    FeedSpec {
        id: "qwen",
        label: "千问",
        currency: "CNY",
        region: Some("beijing"),
        primary_url: "https://platform.qianwenai.com/docs/developer-guides/getting-started/model-prices",
        md_suffix: ".md",
        allowed_hosts: &["platform.qianwenai.com"],
        fallback_urls: &["https://platform.qianwenai.com/docs/developer-guides/getting-started/model-prices.md"],
        discovery_index_urls: &["https://platform.qianwenai.com/docs/llms.txt"],
        discovery_keywords: &["pricing", "price", "model-prices"],
    },
    FeedSpec {
        id: "ark",
        label: "火山方舟",
        currency: "CNY",
        region: Some("cn-beijing"),
        primary_url: "https://ark.volcengine.com/region:cn-beijing/docs/model-pricing",
        md_suffix: ".md",
        allowed_hosts: &["ark.volcengine.com", "www.volcengine.com"],
        fallback_urls: &["https://ark.volcengine.com/region:cn-beijing/docs/model-pricing.md"],
        discovery_index_urls: &["https://ark.volcengine.com/llms.txt"],
        discovery_keywords: &["pricing", "model-pricing"],
    },
    FeedSpec {
        id: "xai",
        label: "xAI",
        currency: "USD",
        region: Some("global"),
        primary_url: "https://docs.grok.com/developers/models",
        md_suffix: ".md",
        allowed_hosts: &["docs.grok.com", "docs.x.ai"],
        fallback_urls: &["https://docs.x.ai/docs/models.md"],
        discovery_index_urls: &["https://docs.grok.com/llms.txt"],
        discovery_keywords: &["models", "pricing", "price"],
    },
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    pub fetched: f64,
    pub rates: HashMap<String, [f64; 3]>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct FeedOutcome {
    pub status_kind: String,
    pub http_status: u16,
    pub effective_url: String,
    pub healed_via: String,
    pub needs_attention: bool,
    pub resolved_canonical_url: Option<String>,
}

/// 严格同域 HTTPS 安全校验：拒绝 http://、@ userinfo 欺骗、IP/localhost、.. 路径穿越、非 443 端口及跨域 URL。
pub(crate) fn is_safe_same_host_https(url: &str, allowed_hosts: &[&str]) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return false;
    }
    if trimmed.contains('@')
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('[') || authority.contains(']') {
        return false;
    }
    let host_raw = if let Some((h, port)) = authority.split_once(':') {
        if port != "443" {
            return false;
        }
        h
    } else {
        authority
    };
    let host = host_raw.to_ascii_lowercase();
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return false;
    }
    allowed_hosts
        .iter()
        .any(|allowed| host == allowed.to_ascii_lowercase())
}

pub(crate) fn classify_fetch_failure(http_status: u16, parsed_empty: bool) -> (&'static str, bool) {
    if matches!(http_status, 404 | 410) {
        ("not_found", true)
    } else if (200..=299).contains(&http_status) && parsed_empty {
        ("empty_parse", true)
    } else {
        ("network_error", false)
    }
}

fn strip_doc_suffix(url: &str) -> String {
    let no_frag = url.split(['?', '#']).next().unwrap_or(url);
    no_frag
        .strip_suffix(".md.txt")
        .or_else(|| no_frag.strip_suffix(".md"))
        .unwrap_or(no_frag)
        .to_string()
}

fn is_noise_url(lower: &str) -> bool {
    ["/blog/", "/changelog", "/release-notes", "/news/", "/legal/", "/terms", "/privacy"]
        .iter()
        .any(|bad| lower.contains(bad))
}

fn score_candidate(url: &str, keywords: &[&str]) -> Option<(u8, usize)> {
    let lower = url.to_ascii_lowercase();
    if is_noise_url(&lower) {
        return None;
    }
    if !keywords.iter().any(|kw| lower.contains(&kw.to_ascii_lowercase())) {
        return None;
    }
    let canon = strip_doc_suffix(&lower);
    let tier = if canon.ends_with("/pricing") || canon.ends_with("/model-prices") || canon.ends_with("/model-pricing") {
        3u8
    } else if canon.contains("/pricing") {
        2u8
    } else {
        1u8
    };
    Some((tier, canon.len()))
}

fn rank_and_limit_candidates(raw: Vec<String>, allowed_hosts: &[&str], keywords: &[&str]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut scored: Vec<(u8, usize, String)> = Vec::new();
    for u in raw {
        let cleaned = u
            .trim()
            .trim_end_matches(|c: char| matches!(c, ')' | ']' | '>' | '"' | '\'' | ',' | ';'));
        if !is_safe_same_host_https(cleaned, allowed_hosts) {
            continue;
        }
        let Some((tier, len)) = score_candidate(cleaned, keywords) else {
            continue;
        };
        let norm = cleaned.to_string();
        if seen.insert(norm.clone()) {
            scored.push((tier, len, norm));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)).then_with(|| a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(MAX_DISCOVERY_PROBES)
        .map(|(_, _, u)| u)
        .collect()
}

pub(crate) fn discover_pricing_urls_from_llms_txt(
    body: &str,
    allowed_hosts: &[&str],
    keywords: &[&str],
) -> Vec<String> {
    let mut raw = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = body[pos..].find("https://") {
        let start = pos + rel;
        let rest = &body[start..];
        let end = rest
            .find(|c: char| {
                c.is_whitespace() || matches!(c, ')' | ']' | '>' | '"' | '\'' | '<' | '(' | '[')
            })
            .unwrap_or(rest.len());
        let cand = &rest[..end];
        if !cand.is_empty() {
            raw.push(cand.to_string());
        }
        pos = start + end.max(8);
    }
    rank_and_limit_candidates(raw, allowed_hosts, keywords)
}

pub(crate) fn discover_pricing_urls_from_sitemap_xml(
    body: &str,
    allowed_hosts: &[&str],
    keywords: &[&str],
) -> Vec<String> {
    let mut raw = Vec::new();
    let lower = body.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("<loc>") {
        let start = pos + rel + "<loc>".len();
        let Some(end_rel) = lower[start..].find("</loc>") else {
            break;
        };
        let cand = body[start..start + end_rel].trim();
        if !cand.is_empty() {
            raw.push(cand.to_string());
        }
        pos = start + end_rel + "</loc>".len();
    }
    rank_and_limit_candidates(raw, allowed_hosts, keywords)
}

enum FetchRaw {
    Ok { final_url: String, body: String },
    HttpErr { status: u16, final_url: String },
    NetErr,
}

fn accept_header_for_url(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url).to_ascii_lowercase();
    if path.ends_with(".md") || path.ends_with(".md.txt") || path.ends_with(".txt") {
        "text/markdown, text/plain, */*;q=0.8"
    } else if path.ends_with(".xml") {
        "application/xml, text/xml, */*;q=0.8"
    } else {
        "text/html, application/xhtml+xml, */*;q=0.8"
    }
}

async fn fetch_text_limited(client: &Client, url: &str, max_bytes: usize, timeout_secs: u64) -> FetchRaw {
    let resp = match client
        .get(url)
        .header("Accept", accept_header_for_url(url))
        .header("User-Agent", "LiquidQuota/2.5")
        .timeout(Duration::from_secs(timeout_secs))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return FetchRaw::NetErr,
    };
    let status = resp.status().as_u16();
    let final_url = resp.url().to_string();
    if !resp.status().is_success() {
        return FetchRaw::HttpErr { status, final_url };
    }
    if resp.content_length().unwrap_or(0) > max_bytes as u64 {
        return FetchRaw::NetErr;
    }
    let Ok(body) = resp.text().await else {
        return FetchRaw::NetErr;
    };
    if body.len() > max_bytes {
        return FetchRaw::NetErr;
    }
    FetchRaw::Ok { final_url, body }
}

fn ensure_doc_url(canonical_or_doc: &str, md_suffix: &str) -> String {
    let clean = canonical_or_doc.split(['?', '#']).next().unwrap_or(canonical_or_doc);
    if clean.ends_with(".md") || clean.ends_with(".md.txt") {
        clean.to_string()
    } else {
        format!("{clean}{md_suffix}")
    }
}

/// 统一执行 L1 重定向持久化 + L2（仅 404/410 或 200 零条）自动发现自愈。
pub(crate) async fn fetch_and_parse_with_healing<T, F>(
    client: &Client,
    spec: &FeedSpec,
    prev_resolved: Option<&str>,
    parse_fn: F,
) -> (FeedOutcome, Option<T>)
where
    F: Fn(&str) -> Option<T>,
{
    let primary_doc = ensure_doc_url(spec.primary_url, spec.md_suffix);
    let mut initial_urls: Vec<String> = Vec::with_capacity(2);
    if let Some(cached) = prev_resolved.filter(|u| is_safe_same_host_https(u, spec.allowed_hosts)) {
        let cached_doc = ensure_doc_url(cached, spec.md_suffix);
        if cached_doc != primary_doc {
            initial_urls.push(cached_doc);
        }
    }
    initial_urls.push(primary_doc.clone());

    let mut last_http_status: u16 = 0;
    let mut last_effective_url = primary_doc.clone();
    let mut last_empty_parse = false;
    let mut trigger_l2 = false;

    for target in initial_urls {
        match fetch_text_limited(client, &target, MAX_DOC_BYTES, 18).await {
            FetchRaw::Ok { final_url, body } => {
                let safe_final = is_safe_same_host_https(&final_url, spec.allowed_hosts);
                if let Some(parsed) = parse_fn(&body) {
                    let final_canon = if safe_final {
                        strip_doc_suffix(&final_url)
                    } else {
                        strip_doc_suffix(&target)
                    };
                    let primary_canon = strip_doc_suffix(spec.primary_url);
                    let was_redirected = safe_final
                        && final_canon != primary_canon
                        && strip_doc_suffix(&target) != final_canon;
                    let resolved = if safe_final && final_canon != primary_canon {
                        Some(final_canon.clone())
                    } else if strip_doc_suffix(&target) != primary_canon {
                        Some(strip_doc_suffix(&target))
                    } else {
                        None
                    };
                    let outcome = FeedOutcome {
                        status_kind: if was_redirected {
                            "redirected".to_string()
                        } else {
                            "ok".to_string()
                        },
                        http_status: 200,
                        effective_url: if safe_final { final_canon } else { target },
                        healed_via: if was_redirected {
                            "redirect".to_string()
                        } else {
                            String::new()
                        },
                        needs_attention: false,
                        resolved_canonical_url: resolved,
                    };
                    return (outcome, Some(parsed));
                } else {
                    last_http_status = 200;
                    last_effective_url = final_url;
                    last_empty_parse = true;
                    trigger_l2 = true;
                }
            }
            FetchRaw::HttpErr { status, final_url } => {
                last_http_status = status;
                last_effective_url = final_url;
                if matches!(status, 404 | 410) {
                    trigger_l2 = true;
                }
            }
            FetchRaw::NetErr => {
                if last_http_status == 0 {
                    last_effective_url = target;
                }
            }
        }
    }

    if trigger_l2 {
        for fb in spec.fallback_urls {
            if !is_safe_same_host_https(fb, spec.allowed_hosts) {
                continue;
            }
            let fb_doc = ensure_doc_url(fb, spec.md_suffix);
            if let FetchRaw::Ok { final_url, body } =
                fetch_text_limited(client, &fb_doc, MAX_DOC_BYTES, 14).await
            {
                if let Some(parsed) = parse_fn(&body) {
                    let canon = if is_safe_same_host_https(&final_url, spec.allowed_hosts) {
                        strip_doc_suffix(&final_url)
                    } else {
                        strip_doc_suffix(&fb_doc)
                    };
                    return (
                        FeedOutcome {
                            status_kind: "redirected".to_string(),
                            http_status: 200,
                            effective_url: canon.clone(),
                            healed_via: "fallback_url".to_string(),
                            needs_attention: false,
                            resolved_canonical_url: Some(canon),
                        },
                        Some(parsed),
                    );
                }
            }
        }

        let mut probed = 0usize;
        for idx_url in spec.discovery_index_urls {
            if probed >= MAX_DISCOVERY_PROBES {
                break;
            }
            if !is_safe_same_host_https(idx_url, spec.allowed_hosts) {
                continue;
            }
            let FetchRaw::Ok { body: idx_body, .. } =
                fetch_text_limited(client, idx_url, MAX_INDEX_BYTES, 10).await
            else {
                continue;
            };
            let is_sitemap = idx_url.to_ascii_lowercase().contains("sitemap");
            let cands = if is_sitemap {
                discover_pricing_urls_from_sitemap_xml(
                    &idx_body,
                    spec.allowed_hosts,
                    spec.discovery_keywords,
                )
            } else {
                discover_pricing_urls_from_llms_txt(
                    &idx_body,
                    spec.allowed_hosts,
                    spec.discovery_keywords,
                )
            };
            let via = if is_sitemap { "sitemap_xml" } else { "llms_txt" };
            for cand in cands {
                if probed >= MAX_DISCOVERY_PROBES {
                    break;
                }
                probed += 1;
                let cand_doc = ensure_doc_url(&cand, spec.md_suffix);
                if let FetchRaw::Ok { final_url, body } =
                    fetch_text_limited(client, &cand_doc, MAX_DOC_BYTES, 14).await
                {
                    if let Some(parsed) = parse_fn(&body) {
                        let canon = if is_safe_same_host_https(&final_url, spec.allowed_hosts) {
                            strip_doc_suffix(&final_url)
                        } else {
                            strip_doc_suffix(&cand_doc)
                        };
                        return (
                            FeedOutcome {
                                status_kind: "redirected".to_string(),
                                http_status: 200,
                                effective_url: canon.clone(),
                                healed_via: via.to_string(),
                                needs_attention: false,
                                resolved_canonical_url: Some(canon),
                            },
                            Some(parsed),
                        );
                    }
                }
            }
        }
    }

    let (kind, attn) = classify_fetch_failure(last_http_status, last_empty_parse);
    (
        FeedOutcome {
            status_kind: kind.to_string(),
            http_status: last_http_status,
            effective_url: last_effective_url,
            healed_via: String::new(),
            needs_attention: attn,
            resolved_canonical_url: None,
        },
        None,
    )
}

pub(crate) async fn fetch_official_feed(
    client: &Client,
    idx: usize,
    prev_resolved: Option<&str>,
) -> (FeedOutcome, Option<HashMap<String, [f64; 3]>>) {
    let spec = &FEEDS[idx];
    fetch_and_parse_with_healing(client, spec, prev_resolved, |text| {
        let rates = parse(idx, text);
        let good =
            !rates.is_empty() && (spec.id != "openai" || rates.keys().any(|k| k.ends_with("|standard|short")));
        good.then_some(rates)
    })
    .await
}

pub(crate) async fn fetch_qwen_feed(
    client: &Client,
    prev_resolved: Option<&str>,
) -> (FeedOutcome, Option<HashMap<String, QwenRegionTable>>) {
    let idx = FEEDS.iter().position(|f| f.id == "qwen").unwrap();
    fetch_and_parse_with_healing(client, &FEEDS[idx], prev_resolved, |text| {
        let regions = parse_qwen_regions(text);
        let has_any = regions.values().any(|t| !t.rates.is_empty());
        has_any.then_some(regions)
    })
    .await
}

fn money(s: &str, cny: bool) -> Option<f64> {
    let s = s.trim().trim_start_matches('\\');
    let value = if cny { s } else { s.strip_prefix('$')? };
    let amount = value.split(" / MTok").next()?.trim().parse::<f64>().ok()?;
    (amount.is_finite() && amount >= 0. && amount < 100000.).then_some(amount)
}

fn parse_cny_num(s: &str) -> Option<f64> {
    let clean = s
        .trim()
        .trim_matches('*')
        .replace(['¥', '￥', ',', '元'], "")
        .replace("/M token", "")
        .replace("/百万", "")
        .trim()
        .to_string();
    let num: String = clean
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    if num.is_empty() {
        return None;
    }
    let v = num.parse::<f64>().ok()?;
    (v.is_finite() && v >= 0.0 && v < 100_000.0).then_some(v)
}

fn strip_md_footnote(s: &str) -> String {
    let trimmed = s.trim().trim_matches('*').trim_matches('`').trim();
    if let Some(pos) = trimmed.find('(') {
        if trimmed[pos + 1..].trim_end_matches(')').chars().all(|c| c.is_ascii_digit()) {
            return trimmed[..pos].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// DeepSeek 中文官方转置定价表（严格取高峰时段标准价，绝不取空闲半价）。
pub fn parse_deepseek(text: &str) -> HashMap<String, [f64; 3]> {
    let mut out = HashMap::new();
    let mut models: Vec<String> = Vec::new();
    let mut hit: Vec<Option<f64>> = Vec::new();
    let mut miss: Vec<Option<f64>> = Vec::new();
    let mut outp: Vec<Option<f64>> = Vec::new();
    let mut in_detail = false;

    for line in text.lines().map(str::trim) {
        if line.starts_with("## ") {
            in_detail = line.contains("模型细节");
            if !in_detail && !models.is_empty() {
                break;
            }
            continue;
        }
        if !in_detail || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 4 {
            continue;
        }
        if models.is_empty() && cells[0] == "模型" {
            for cell in &cells[3..] {
                let m = strip_md_footnote(cell).to_ascii_lowercase();
                if m.starts_with("deepseek") {
                    models.push(m);
                } else {
                    models.push(String::new());
                }
            }
            hit = vec![None; models.len()];
            miss = vec![None; models.len()];
            outp = vec![None; models.len()];
            continue;
        }
        if models.is_empty() {
            continue;
        }
        let metric = cells[1];
        let period = cells[2];
        // 严格只取高峰时段（标准价）
        if !period.contains("高峰") {
            continue;
        }
        for (i, m) in models.iter().enumerate() {
            if m.is_empty() {
                continue;
            }
            let Some(raw_val) = cells.get(3 + i) else {
                continue;
            };
            let Some(v) = parse_cny_num(raw_val) else {
                continue;
            };
            if metric.contains("缓存命中") {
                hit[i] = Some(v);
            } else if metric.contains("缓存未命中") {
                miss[i] = Some(v);
            } else if metric.contains("输出") {
                outp[i] = Some(v);
            }
        }
    }

    for (i, m) in models.into_iter().enumerate() {
        if m.is_empty() {
            continue;
        }
        if let (Some(mi), Some(hi), Some(ou)) = (miss[i], hit[i], outp[i]) {
            if mi > 0.0 && hi <= mi && ou > 0.0 {
                out.insert(format!("deepseek/{m}"), [mi, hi, ou]);
            }
        }
    }
    out
}

/// MiniMax 中文官方表：严格只取 `## 语言模型` -> `### 官方模型`，过滤三方/历史/视频/音频。
pub fn parse_minimax(text: &str) -> HashMap<String, [f64; 3]> {
    let mut out = HashMap::new();
    let mut in_lang = false;
    let mut in_official = false;
    let mut header_ok = false;

    for line in text.lines().map(str::trim) {
        if line.starts_with("## ") {
            if in_lang {
                break;
            }
            in_lang = line.contains("语言模型");
            in_official = false;
            header_ok = false;
            continue;
        }
        if !in_lang {
            continue;
        }
        if line.starts_with("### ") {
            in_official = line.contains("官方模型");
            header_ok = false;
            continue;
        }
        if line.starts_with("> [accordion]") {
            in_official = false;
            header_ok = false;
            continue;
        }
        if !in_official || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 4 {
            continue;
        }
        let h0 = cells[0].replace('*', "");
        if h0.contains("模型") {
            header_ok = cells[1].contains("输入")
                && cells[2].contains("输出")
                && cells[3].contains("缓存读取");
            continue;
        }
        if !header_ok || cells[0].starts_with(":-") || cells[0].starts_with("---") {
            continue;
        }
        let raw_name = cells[0].replace(['*', '`'], "").trim().to_ascii_lowercase();
        if !raw_name.starts_with("minimax-") {
            continue;
        }
        let (Some(inp), Some(outp), Some(cr)) = (
            parse_cny_num(cells[1]),
            parse_cny_num(cells[2]),
            parse_cny_num(cells[3]),
        ) else {
            continue;
        };
        if inp > 0.0 && cr <= inp && outp > 0.0 {
            out.entry(format!("minimax/{raw_name}"))
                .or_insert([inp, cr, outp]);
        }
    }
    out
}

fn kimi_map_header_cols(headers: &[String]) -> (Option<usize>, Option<usize>, Option<usize>, Option<usize>) {
    let mut col_model: Option<usize> = None;
    let mut col_in: Option<usize> = None;
    let mut col_hit: Option<usize> = None;
    let mut col_out: Option<usize> = None;
    for (i, raw) in headers.iter().enumerate() {
        let c = raw.replace(['*', '`'], "");
        let cl = c.to_ascii_lowercase();
        if i == 0 && (c.contains("模型") || cl.contains("model")) {
            col_model = Some(i);
        } else if c.contains("缓存写入") || cl.contains("write") || cl.contains("5min") || cl.contains("1h") {
            continue;
        } else if c.contains("缓存命中") || cl.contains("cache hit") || cl.contains("cached") {
            col_hit = Some(i);
        } else if c.contains("输入") || cl.contains("input") {
            col_in = Some(i);
        } else if c.contains("输出") || cl.contains("output") {
            col_out = Some(i);
        }
    }
    (col_model, col_in, col_hit, col_out)
}

fn kimi_insert_row(out: &mut HashMap<String, [f64; 3]>, model_raw: &str, inp_s: &str, hit_s: &str, out_s: &str) {
    let raw = model_raw
        .replace(['*', '`'], "")
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if !raw.starts_with("kimi") {
        return;
    }
    let (Some(inp), Some(hit), Some(outp)) = (parse_cny_num(inp_s), parse_cny_num(hit_s), parse_cny_num(out_s)) else {
        return;
    };
    if inp > 0.0 && hit <= inp && outp > 0.0 {
        out.entry(format!("kimi/{raw}")).or_insert([inp, hit, outp]);
    }
}

/// 提取 JS 字符串字面量（支持反引号 `` `...` `` 或双引号 `"..."`）
fn extract_js_literal_text(raw: &str) -> String {
    let s = raw.trim();
    // 若包含 _jsx(..., children: `...`) 或 children: "..."，取最后一个 children 值
    let target = if let Some(idx) = s.rfind("children:") {
        s[idx + "children:".len()..].trim()
    } else {
        s
    };
    if let Some(rest) = target.strip_prefix('`') {
        rest.split('`').next().unwrap_or("").trim().to_string()
    } else if let Some(rest) = target.strip_prefix('"') {
        rest.split('"').next().unwrap_or("").trim().to_string()
    } else if let Some(rest) = target.strip_prefix("\\\"") {
        rest.split("\\\"").next().unwrap_or("").trim().to_string()
    } else {
        target.trim_matches(|c| matches!(c, '`' | '"' | '\'' | ' ' | '\t')).to_string()
    }
}

/// 拆分 JS 数组顶层元素（尊重嵌套 `[]`、`{}`、`()` 以及反引号/双引号字符串）
fn split_js_top_level(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth_sq = 0i32;
    let mut depth_br = 0i32;
    let mut depth_pa = 0i32;
    let mut in_tick = false;
    let mut in_dq = false;
    let mut esc = false;
    let mut start = 0usize;

    for (idx, ch) in inner.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' && (in_tick || in_dq) {
            esc = true;
            continue;
        }
        if ch == '`' && !in_dq {
            in_tick = !in_tick;
            continue;
        }
        if ch == '"' && !in_tick {
            in_dq = !in_dq;
            continue;
        }
        if in_tick || in_dq {
            continue;
        }
        match ch {
            '[' => depth_sq += 1,
            ']' => depth_sq -= 1,
            '{' => depth_br += 1,
            '}' => depth_br -= 1,
            '(' => depth_pa += 1,
            ')' => depth_pa -= 1,
            ',' if depth_sq == 0 && depth_br == 0 && depth_pa == 0 => {
                out.push(inner[start..idx].trim().to_string());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = inner[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// 提取从 `open_pos`（指向 `[`）开始匹配的闭合 `]` 内部切片
fn extract_bracket_slice(s: &str, open_pos: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(open_pos) != Some(&b'[') {
        return None;
    }
    let mut depth = 0i32;
    let mut in_tick = false;
    let mut in_dq = false;
    let mut esc = false;
    for (rel, ch) in s[open_pos..].char_indices() {
        if esc {
            esc = false;
            continue;
        }
        if ch == '\\' && (in_tick || in_dq) {
            esc = true;
            continue;
        }
        if ch == '`' && !in_dq {
            in_tick = !in_tick;
            continue;
        }
        if ch == '"' && !in_tick {
            in_dq = !in_dq;
            continue;
        }
        if in_tick || in_dq {
            continue;
        }
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some((&s[open_pos + 1..open_pos + rel], open_pos + rel + 1));
                }
            }
            _ => {}
        }
    }
    None
}

/// 解析 Mintlify 编译产物中的 `DocTable`（`columns:[...],rows:[[...]]`），严格按列标题映射。
fn parse_kimi_doctables(text: &str, out: &mut HashMap<String, [f64; 3]>) {
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find("columns:[") {
        let col_open = pos + rel + "columns:".len();
        let Some((cols_inner, after_cols)) = extract_bracket_slice(text, col_open) else {
            break;
        };
        pos = after_cols;
        let headers: Vec<String> = split_js_top_level(cols_inner)
            .into_iter()
            .map(|c| {
                // 提取对象中的 title: 字段
                let t_slice = if let Some(ti) = c.find("title:") {
                    let after_t = c[ti + "title:".len()..].trim();
                    if let Some(wi) = after_t.rfind(",width:") {
                        &after_t[..wi]
                    } else {
                        after_t.trim_end_matches('}')
                    }
                } else {
                    c.as_str()
                };
                extract_js_literal_text(t_slice)
            })
            .collect();
        if headers.len() < 4 {
            continue;
        }
        let (Some(cm), Some(ci), Some(ch), Some(co)) = kimi_map_header_cols(&headers) else {
            continue;
        };
        let search_window = &text[after_cols..(after_cols + 400).min(text.len())];
        let Some(rows_rel) = search_window.find("rows:[") else {
            continue;
        };
        let rows_open = after_cols + rows_rel + "rows:".len();
        let Some((rows_inner, after_rows)) = extract_bracket_slice(text, rows_open) else {
            continue;
        };
        pos = after_rows;
        for row_expr in split_js_top_level(rows_inner) {
            let trimmed = row_expr.trim();
            if !trimmed.starts_with('[') {
                continue;
            }
            let Some((row_inner, _)) = extract_bracket_slice(trimmed, 0) else {
                continue;
            };
            let cells: Vec<String> = split_js_top_level(row_inner)
                .into_iter()
                .map(|c| extract_js_literal_text(&c))
                .collect();
            if let (Some(m), Some(inp), Some(hit), Some(outp)) =
                (cells.get(cm), cells.get(ci), cells.get(ch), cells.get(co))
            {
                kimi_insert_row(out, m, inp, hit, outp);
            }
        }
    }
}

/// Kimi 官方定价解析器：支持 Mintlify `DocTable` SSR 源码、HTML `<table>` 及传统 Markdown 表格。
/// 严格按列标题动态映射（Kimi 表头中 `输出` 在 `缓存命中` 之前），跳过 5min/1h 缓存写入与 Batch。
pub fn parse_kimi(text: &str) -> HashMap<String, [f64; 3]> {
    let mut out = HashMap::new();

    // 1. 优先解析 Mintlify DocTable SSR 区块（columns:[...] + rows:[[...]]）
    parse_kimi_doctables(text, &mut out);
    if !out.is_empty() {
        return out;
    }

    // 2. 解析 HTML <table>
    for tbl_html in extract_html_blocks(text, "<table", "</table>") {
        let thead_html = extract_html_blocks(&tbl_html, "<thead", "</thead>")
            .into_iter()
            .next()
            .unwrap_or_default();
        let mut headers: Vec<String> = Vec::new();
        for tr in extract_html_blocks(&thead_html, "<tr", "</tr>") {
            let ths = extract_table_cells(&tr);
            if ths.len() >= 4 {
                headers = ths;
                break;
            }
        }
        if headers.len() < 4 {
            continue;
        }
        let (Some(cm), Some(ci), Some(ch), Some(co)) = kimi_map_header_cols(&headers) else {
            continue;
        };
        let tbody_html = extract_html_blocks(&tbl_html, "<tbody", "</tbody>")
            .into_iter()
            .next()
            .unwrap_or_default();
        for tr in extract_html_blocks(&tbody_html, "<tr", "</tr>") {
            let tds = extract_table_cells(&tr);
            if let (Some(m), Some(inp), Some(hit), Some(outp)) = (tds.get(cm), tds.get(ci), tds.get(ch), tds.get(co)) {
                kimi_insert_row(&mut out, m, inp, hit, outp);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }

    // 3. 兼容传统 Markdown 表格
    let mut col_in: Option<usize> = None;
    let mut col_hit: Option<usize> = None;
    let mut col_out: Option<usize> = None;
    let mut in_batch = false;

    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            let low = line.to_ascii_lowercase();
            in_batch = low.contains("batch") || line.contains("批量");
            col_in = None;
            col_hit = None;
            col_out = None;
            continue;
        }
        if in_batch || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<String> = line
            .trim_matches('|')
            .split('|')
            .map(|s| s.trim().to_string())
            .collect();
        if cells.len() < 4 {
            continue;
        }
        let h0 = cells[0].replace(['*', '`'], "");
        if h0.contains("模型") || h0.eq_ignore_ascii_case("Model") {
            let (_cm, ci, ch, co) = kimi_map_header_cols(&cells);
            col_in = ci;
            col_hit = ch;
            col_out = co;
            continue;
        }
        if let (Some(ci), Some(ch), Some(co)) = (col_in, col_hit, col_out) {
            if let (Some(inp), Some(hit), Some(outp)) = (cells.get(ci), cells.get(ch), cells.get(co)) {
                kimi_insert_row(&mut out, &h0, inp, hit, outp);
            }
        }
    }
    out
}

/// 火山方舟（Ark）：严格只取 `### 在线推理（常规）`，跳过低延迟/低优/批量/视频/音频/缓存存储。
pub fn parse_ark(text: &str) -> HashMap<String, [f64; 3]> {
    let mut out = HashMap::new();
    let mut in_std = false;
    let mut in_table = false;
    let mut cur_model = String::new();

    for line in text.lines().map(str::trim) {
        if line.starts_with("## ") {
            if in_std {
                break;
            }
            continue;
        }
        if line.starts_with("### ") {
            in_std = line.contains("在线推理（常规）");
            in_table = false;
            cur_model.clear();
            continue;
        }
        if !in_std || !line.starts_with('|') {
            continue;
        }
        let cleaned = line.trim_end_matches('\\').trim();
        let cells: Vec<&str> = cleaned.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 7 {
            continue;
        }
        if cells[0].contains("模型名称") {
            in_table = true;
            continue;
        }
        if !in_table
            || cells[0].starts_with(":-")
            || cells[0].is_empty()
            || cells[0] == "^^"
            || cells[1].contains("K token")
        {
            // 若是 ^^ 续行，保留 cur_model 用于查找高峰时段行
            if cells[0].is_empty() && !cur_model.is_empty() && cells[1].contains("高峰") {
                if let (Some(inp), Some(outp)) = (parse_cny_num(cells[2]), parse_cny_num(cells[6])) {
                    let cr = parse_cny_num(cells[4]).unwrap_or(0.0);
                    if inp > 0.0 && cr <= inp && outp > 0.0 {
                        out.insert(format!("ark/{cur_model}"), [inp, cr, outp]);
                    }
                }
            }
            continue;
        }
        let model = cells[0].trim().to_ascii_lowercase();
        if model.is_empty() {
            continue;
        }
        cur_model = model.clone();
        // 空闲时段行先记，若后面遇到高峰时段行会覆盖为标准价
        if let (Some(inp), Some(outp)) = (parse_cny_num(cells[2]), parse_cny_num(cells[6])) {
            let cr = parse_cny_num(cells[4]).unwrap_or(0.0);
            if inp > 0.0 && cr <= inp && outp > 0.0 {
                let key = format!("ark/{model}");
                if cells[1].contains("高峰") || !out.contains_key(&key) {
                    out.insert(key, [inp, cr, outp]);
                }
            }
        }
    }
    out
}

/// xAI（docs.grok.com/developers/models.md）：严格只取 `### Text API Pricing` 短上下文标准行。
pub fn parse_xai(text: &str) -> HashMap<String, [f64; 3]> {
    let mut out = HashMap::new();
    let mut in_text = false;
    let mut header_ok = false;

    for line in text.lines().map(str::trim) {
        if line.starts_with("### ") {
            in_text = line.to_ascii_lowercase().contains("text api pricing");
            header_ok = false;
            continue;
        }
        if !in_text || !line.starts_with('|') {
            continue;
        }
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 5 {
            continue;
        }
        if cells[0].eq_ignore_ascii_case("Model") {
            let c2 = cells[2].to_ascii_lowercase();
            let c3 = cells[3].to_ascii_lowercase();
            let c4 = cells[4].to_ascii_lowercase();
            header_ok = c2.contains("input") && c3.contains("cached") && c4.contains("output");
            continue;
        }
        if !header_ok || cells[0].starts_with("---") {
            continue;
        }
        let raw_model = cells[0].trim();
        // 跳过长上下文高价档行
        if raw_model.contains('≥') || raw_model.contains(">=") {
            continue;
        }
        let clean = raw_model
            .split(" (")
            .next()
            .unwrap_or(raw_model)
            .trim()
            .to_ascii_lowercase();
        if !clean.starts_with("grok-") {
            continue;
        }
        let (Some(inp), Some(cr), Some(outp)) = (
            money(cells[2], false),
            money(cells[3], false),
            money(cells[4], false),
        ) else {
            continue;
        };
        if inp > 0.0 && cr <= inp && outp > 0.0 {
            out.entry(format!("xai/{clean}")).or_insert([inp, cr, outp]);
        }
    }
    out
}

fn map_qwen_region(tab_title: &str) -> (&'static str, &'static str) {
    let t = tab_title.trim();
    if t.contains("北京") {
        ("beijing", "北京")
    } else if t.contains("弗吉尼亚") || t.contains("美国") {
        ("virginia", "弗吉尼亚")
    } else if t.contains("新加坡") {
        ("singapore", "新加坡")
    } else if t.contains("法兰克福") || t.contains("欧洲") {
        ("frankfurt", "法兰克福")
    } else {
        ("global", "国际")
    }
}

/// 千问（Qwen）多地域 HTML `<Tab title="...">` 文本生成定价表解析器。
pub fn parse_qwen_regions(md: &str) -> HashMap<String, QwenRegionTable> {
    let mut regions: HashMap<String, QwenRegionTable> = HashMap::new();
    let mut pos = 0usize;

    // 仅扫描文本生成-千问章节，避免混入视频/语音/图像/向量等非文本按量模型
    let sec_start = md
        .find("## 文本生成-千问")
        .unwrap_or(0);
    let after_start = &md[sec_start..];
    let sec_end = after_start
        .find("\n## 语音")
        .or_else(|| after_start.find("\n## 视频"))
        .or_else(|| after_start.find("\n## 图像"))
        .or_else(|| after_start.find("\n## 向量"))
        .unwrap_or(after_start.len());
    let scope = &after_start[..sec_end];

    while let Some(rel) = scope[pos..].find("<Tab title=\"") {
        let title_start = pos + rel + "<Tab title=\"".len();
        let Some(title_end_rel) = scope[title_start..].find('"') else {
            break;
        };
        let title = &scope[title_start..title_start + title_end_rel];
        let body_start = title_start + title_end_rel + 1;
        let Some(tab_end_rel) = scope[body_start..].find("</Tab>") else {
            break;
        };
        let tab_body = &scope[body_start..body_start + tab_end_rel];
        pos = body_start + tab_end_rel + "</Tab>".len();

        let (r_key, r_label) = map_qwen_region(title);
        let entry = regions.entry(r_key.to_string()).or_insert_with(|| QwenRegionTable {
            label: r_label.to_string(),
            currency: "CNY".to_string(),
            rates: HashMap::new(),
        });

        for tbl_html in extract_html_blocks(tab_body, "<table", "</table>") {
            let thead_html = extract_html_blocks(&tbl_html, "<thead", "</thead>")
                .into_iter()
                .next()
                .unwrap_or_default();
            let mut col_model: Option<usize> = None;
            let mut col_in: Option<usize> = None;
            let mut col_out: Option<usize> = None;
            let mut col_cr: Option<usize> = None;
            for tr in extract_html_blocks(&thead_html, "<tr", "</tr>") {
                let ths = extract_table_cells(&tr);
                for (i, th) in ths.iter().enumerate() {
                    if th.contains("模型 ID") || th.to_ascii_lowercase().contains("model id") {
                        col_model = Some(i);
                    } else if th.contains("输入单价") {
                        col_in = Some(i);
                    } else if th.contains("输出单价") {
                        col_out = Some(i);
                    } else if th.contains("缓存命中") || th.contains("缓存读取") {
                        col_cr = Some(i);
                    }
                }
            }
            let (Some(cm), Some(ci), Some(co)) = (col_model, col_in, col_out) else {
                continue;
            };
            let tbody_html = extract_html_blocks(&tbl_html, "<tbody", "</tbody>")
                .into_iter()
                .next()
                .unwrap_or_default();
            for tr in extract_html_blocks(&tbody_html, "<tr", "</tr>") {
                let tds = extract_table_cells(&tr);
                let Some(raw_m) = tds.get(cm) else {
                    continue;
                };
                let model_id = raw_m
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if !model_id.starts_with("qwen") || !model_id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')) {
                    continue;
                }
                let (Some(inp), Some(outp)) = (
                    tds.get(ci).and_then(|s| parse_cny_num(s)),
                    tds.get(co).and_then(|s| parse_cny_num(s)),
                ) else {
                    continue;
                };
                if inp <= 0.0 || outp <= 0.0 {
                    continue;
                }
                let cr = col_cr
                    .and_then(|idx| tds.get(idx))
                    .and_then(|s| parse_cny_num(s))
                    .unwrap_or(inp * 0.1);
                entry
                    .rates
                    .entry(format!("qwen/{model_id}"))
                    .or_insert([inp, cr.min(inp), outp]);
            }
        }
    }

    regions.retain(|_, v| !v.rates.is_empty());
    regions
}

// Use only complete, explicitly identified text tables. Never substitute cache
// writes or storage prices for cache reads, nor a batch price for standard.
pub fn parse(idx: usize, text: &str) -> HashMap<String, [f64; 3]> {
    let feed = &FEEDS[idx];
    match feed.id {
        "deepseek" => return parse_deepseek(text),
        "minimax" => return parse_minimax(text),
        "kimi" => return parse_kimi(text),
        "ark" => return parse_ark(text),
        "xai" => return parse_xai(text),
        "qwen" => {
            let mut regions = parse_qwen_regions(text);
            return regions
                .remove(DEFAULT_QWEN_REGION)
                .or_else(|| regions.into_values().next())
                .map(|t| t.rates)
                .unwrap_or_default();
        }
        _ => {}
    }

    let is_cny = feed.currency == "CNY";
    let mut out = HashMap::new();
    let mut tier = "";
    let mut format = 0;
    let mut anthropic_done = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') {
            tier = match line {
                "### Standard pricing data" => "standard",
                "### Fast pricing data" => "fast",
                "### Ultrafast pricing data" => "ultrafast",
                _ => "",
            };
            format = 0;
        }
        if !line.starts_with('|') {
            format = 0;
            continue;
        }
        let cells: Vec<_> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells.len() < 4 {
            continue;
        }
        let head = cells[0];
        if head == "Model" || head == "模型名称" {
            format = match feed.id {
                "openai" if !tier.is_empty()
                    && cells.len() >= 9
                    && cells[1] == "Short context input"
                    && cells[2] == "Short context output"
                    && cells[3] == "Short context cached input"
                    && cells[6] == "Long context input"
                    && cells[7] == "Long context output"
                    && cells[8] == "Long context cached input" =>
                {
                    1
                }
                "openai" if !tier.is_empty() && cells[1..4] == ["Input", "Output", "Cached input"] => 2,
                "anthropic" if !anthropic_done
                    && cells.len() == 6
                    && cells[1] == "Base input tokens"
                    && cells[4].starts_with("Cache hits")
                    && cells[5] == "Output tokens" =>
                {
                    anthropic_done = true;
                    3
                }
                "bigmodel" if cells.len() >= 6
                    && cells[2].starts_with("输入单价（元/百万")
                    && cells[3].starts_with("输出单价（元/百万")
                    && cells[5].starts_with("缓存命中（元/百万") =>
                {
                    4
                }
                "zai" if cells.len() >= 5
                    && cells[1] == "Input"
                    && cells[2] == "Cached Input"
                    && cells[4] == "Output" =>
                {
                    5
                }
                _ => 0,
            };
            continue;
        }
        let cols = |a: usize, b: usize, c: usize| -> Option<[f64; 3]> {
            let read = |i| money(*cells.get(i)?, is_cny);
            let r = [read(a)?, read(b)?, read(c)?];
            (r[0] > 0. && r[1] <= r[0] && r[2] > 0.).then_some(r)
        };
        let raw = head.trim_matches('`').to_ascii_lowercase();
        let mut put = |key: String, r: Option<[f64; 3]>| {
            if let Some(r) = r {
                out.entry(key).or_insert(r);
            }
        };
        match format {
            1 | 2 if raw.starts_with("gpt-") || raw.starts_with("o3") || raw.starts_with("o4") => {
                put(format!("{raw}|{tier}|short"), cols(1, 3, 2));
                if format == 1 {
                    put(format!("{raw}|{tier}|long"), cols(6, 8, 7));
                }
            }
            3 if raw.starts_with("claude ") => {
                let key = raw.split(" (").next().unwrap().replace([' ', '.'], "-");
                if key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                    put(key, cols(1, 4, 5));
                }
            }
            4 | 5
                if raw.starts_with("glm-")
                    && raw
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'.') =>
            {
                put(
                    format!("{}/{raw}", feed.id),
                    if is_cny {
                        cols(2, 5, 3)
                    } else {
                        cols(1, 2, 4)
                    },
                );
            }
            _ => (),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolation_and_malformed_cells() {
        let s = "### Standard pricing data\n| Model | Input | Output | Cached input |\n| gpt-test | $1 | $4 | $0.1 |\n| gpt-bad | $2 | $4 | - |\n### Batch pricing data\n| Model | Input | Output | Cached input |\n| gpt-test | $0.5 | $2 | $0.05 |";
        let p = parse(0, s);
        assert_eq!(p.len(), 1);
        assert_eq!(p["gpt-test|standard|short"], [1., 0.1, 4.]);
        assert!(parse(1, s).is_empty());
        assert!(parse(2, "<html>invalid</html>").is_empty());
    }

    #[test]
    fn test_zai_real_table_format() {
        let zai = r#"
### Latest Models
| Model | Input | Cached Input | Cached Input Storage | Output |
| :- | :- | :- | :- | :- |
| GLM-5.4 | \$1.4 | \$0.26 | Limited-time Free | \$4.4 |
| GLM-4.7-Flash | Free | Free | Free | Free |
"#;
        let r = parse(3, zai);
        assert_eq!(r.len(), 1);
        assert_eq!(r["zai/glm-5.4"], [1.4, 0.26, 4.4]);
    }

    #[test]
    fn test_deepseek_real_table_peak_only() {
        let ds = r#"
## 模型细节
| 模型 | 模型 | 模型 | deepseek-flash(1) | deepseek-v4-pro |
| --- | --- | --- | --- | --- |
| 价格(2) | 百万tokens输入 / （缓存命中） | 空闲时段 | 0.02元 | 0.15元 |
| 价格(2) | 百万tokens输入 / （缓存命中） | 高峰时段 | 0.04元 | 0.30元 |
| 价格(2) | 百万tokens输入 / （缓存未命中） | 空闲时段 | 1元 | 4.5元 |
| 价格(2) | 百万tokens输入 / （缓存未命中） | 高峰时段 | 2元 | 9.0元 |
| 价格(2) | 百万tokens输出 | 空闲时段 | 4元 | 13.5元 |
| 价格(2) | 百万tokens输出 | 高峰时段 | 8元 | 27.0元 |
"#;
        let r = parse_deepseek(ds);
        assert_eq!(r.len(), 2);
        assert_eq!(r["deepseek/deepseek-flash"], [2.0, 0.04, 8.0]);
        assert_eq!(r["deepseek/deepseek-v4-pro"], [9.0, 0.30, 27.0]);
    }

    #[test]
    fn test_minimax_official_only_ignores_third_party_and_history() {
        let mm = r#"
## 语言模型
### 官方模型
| **模型** | **输入价格** 元/百万 tokens | **输出价格** 元/百万 tokens | **缓存读取** 元/百万 tokens |
| :- | :-: | :-: | :-: |
| **MiniMax-M4** | 5.00 | 20.00 | 0.30 |
### 三方模型
| **模型** | **输入价格** 元/百万 tokens | **输出价格** 元/百万 tokens | **缓存读取** 元/百万 tokens |
| :- | :-: | :-: | :-: |
| **DeepSeek-Flash**（高峰） | 2.00 | 8.00 | 0.04 |
> [accordion] 历史模型
| **MiniMax-M3** | 2.10 | 8.40 | 0.42 |
## 视频
"#;
        let r = parse_minimax(mm);
        assert_eq!(r.len(), 1);
        assert_eq!(r["minimax/minimax-m4"], [5.0, 0.30, 20.0]);
    }

    #[test]
    fn test_ark_standard_only_ignores_audio_and_cache_storage() {
        let ark = r#"
## 大语言模型
### 在线推理（常规）
|模型名称 |条件 |输入 |输入 |缓存命中 |缓存命中 |输出 |缓存存储 | \
| |K token |元/M token |元/M token |元/M token |元/M token |元/M token |元/M token/小时 |
|:---|:---|---:|---:|---:|---:|---:|---:|
|Doubao-Seed-2.2-turbo |输入长度 [0, 1024] |3.00 |45.00 |0.15 |2.25 |15.00 |0.017 |
|DeepSeek-V4.1-Flash |空闲时段 |1.00 |\- |0.02 |\- |4.00 |0.017 |
|^^| | | | | | | | \
| |高峰时段 |2.00 |\- |0.04 |\- |8.00 |0.017 |
### 在线推理（低优）
|Doubao-Seed-2.2-turbo |输入长度 [0, 1024] |1.50 |22.50 |0.15 |2.25 |7.50 |0.017 |
"#;
        let r = parse_ark(ark);
        assert_eq!(r["ark/doubao-seed-2.2-turbo"], [3.0, 0.15, 15.0]);
        assert_eq!(r["ark/deepseek-v4.1-flash"], [2.0, 0.04, 8.0]);
    }

    #[test]
    fn test_xai_short_context_only() {
        let xai = r#"
### Text API Pricing
| Model | Context | Input / 1M tokens | Cached input / 1M tokens | Output / 1M tokens |
| --- | --- | --- | --- | --- |
| grok-4.7 (< 200k prompt tokens) | 500k | $2.00 | $0.50 | $6.00 |
| grok-4.7 (≥ 200k prompt tokens) | 500k | $4.00 | $1.00 | $12.00 |
### Image & Video Pricing
| grok-imagine-image | $0.02 / image |
"#;
        let r = parse_xai(xai);
        assert_eq!(r.len(), 1);
        assert_eq!(r["xai/grok-4.7"], [2.0, 0.5, 6.0]);
    }

    #[test]
    fn test_kimi_dynamic_columns_output_before_cache_hit() {
        // 真实 Mintlify DocTable SSR 片段（K3 + K2 两张表，含 _jsx + 反引号）
        let kimi_doctable = r#"
_jsx(DocTable,{columns:[{title:`模型`,width:`25%`},{title:`输入`,width:`13%`},{title:`输出`,width:`13%`},{title:_jsx(Tooltip,{tip:`提示`,children:`缓存命中`}),width:`14%`},{title:_jsx(Tooltip,{tip:`5m`,children:`缓存写入（5min）`}),width:`18%`},{title:_jsx(Tooltip,{tip:`1h`,children:`缓存写入（1h）`}),width:`17%`}],rows:[[_jsx(_components.a,{href:`/guide/kimi-k3-2-flash-quickstart`,children:`kimi-k3.2-flash`}),`¥2.00 / MTok`,`¥8.00 / MTok`,`¥0.04 / MTok`,`¥2.00 / MTok`,`¥4.00 / MTok`],[_jsx(_components.a,{href:`/guide/kimi-k3-1-pro-quickstart`,children:`kimi-k3.1-pro`}),`¥13.00 / MTok`,`¥68.00 / MTok`,`¥1.30 / MTok`,`¥13.00 / MTok`,`¥26.00 / MTok`],[_jsx(_components.a,{href:`/guide/kimi-k3-1-pro-quickstart`,children:`kimi-k3.1-pro-highspeed`}),`¥26.00 / MTok`,`¥136.00 / MTok`,`¥1.30 / MTok`,`¥26.00 / MTok`,`¥52.00 / MTok`],[_jsx(_components.a,{href:`/guide/kimi-k3-quickstart`,children:`kimi-k3`}),`¥20.00 / MTok`,`¥100.00 / MTok`,`¥2.00 / MTok`,`¥20.00 / MTok`,`¥40.00 / MTok`]]})
_jsx(DocTable,{columns:[{title:`模型`,width:`34%`},{title:`输入`,width:`22%`},{title:`输出`,width:`22%`},{title:_jsx(Tooltip,{tip:`提示`,children:`缓存命中`}),width:`22%`}],rows:[[`kimi-k2.7-code`,`¥6.50 / MTok`,`¥27.00 / MTok`,`¥1.30 / MTok`],[`kimi-k2.7-code-highspeed`,`¥13.00 / MTok`,`¥54.00 / MTok`,`¥2.60 / MTok`],[`kimi-k2.6`,`¥6.50 / MTok`,`¥27.00 / MTok`,`¥1.10 / MTok`]]})
"#;
        let r = parse_kimi(kimi_doctable);
        assert_eq!(r.len(), 7);
        assert_eq!(r["kimi/kimi-k3.2-flash"], [2.0, 0.04, 8.0]);
        assert_eq!(r["kimi/kimi-k3.1-pro"], [13.0, 1.3, 68.0]);
        assert_eq!(r["kimi/kimi-k3.1-pro-highspeed"], [26.0, 1.3, 136.0]);
        assert_eq!(r["kimi/kimi-k3"], [20.0, 2.0, 100.0]);
        assert_eq!(r["kimi/kimi-k2.7-code"], [6.5, 1.3, 27.0]);
        assert_eq!(r["kimi/kimi-k2.7-code-highspeed"], [13.0, 2.6, 54.0]);
        assert_eq!(r["kimi/kimi-k2.6"], [6.5, 1.1, 27.0]);

        // Accept 头协商规则
        assert!(accept_header_for_url("https://platform.kimi.com/docs/pricing/chat").starts_with("text/html"));
        assert!(accept_header_for_url("https://docs.z.ai/guides/overview/pricing.md").starts_with("text/markdown"));
        assert!(accept_header_for_url("https://api-docs.deepseek.com/sitemap.xml").starts_with("application/xml"));

        // 空 tbody 仍诚实返回空集
        let kimi_empty = "## 模型定价\n<table><thead><tr /></thead><tbody /></table>";
        assert!(parse_kimi(kimi_empty).is_empty());
    }

    #[test]
    fn test_qwen_multi_region_parser() {
        let qwen = r#"
## 文本生成-千问
### 千问Max
<Tabs>
  <Tab title="华北2（北京）">
    <table>
      <thead><tr><th><strong>模型 ID（Model ID）</strong></th><th><strong>模式</strong></th><th><strong>输入单价（每百万Token）</strong></th><th><strong>输出单价（每百万Token）</strong></th></tr></thead>
      <tbody>
        <tr><td>qwen4-max</td><td>非思考和思考模式</td><td>10元</td><td>30元</td></tr>
      </tbody>
    </table>
  </Tab>
  <Tab title="新加坡">
    <table>
      <thead><tr><th><strong>模型 ID（Model ID）</strong></th><th><strong>服务部署范围</strong></th><th><strong>输入单价（每百万Token）</strong></th><th><strong>输出单价（每百万Token）</strong></th></tr></thead>
      <tbody>
        <tr><td>qwen4-max</td><td>国际</td><td>10.938元</td><td>32.813元</td></tr>
      </tbody>
    </table>
  </Tab>
</Tabs>
"#;
        let regions = parse_qwen_regions(qwen);
        assert_eq!(regions["beijing"].rates["qwen/qwen4-max"], [10.0, 1.0, 30.0]);
        assert_eq!(
            regions["singapore"].rates["qwen/qwen4-max"],
            [10.938, 1.0938, 32.813]
        );
    }

    #[test]
    fn test_is_safe_same_host_https_boundaries() {
        let hosts = &["developers.openai.com", "platform.openai.com"];
        assert!(is_safe_same_host_https(
            "https://developers.openai.com/api/docs/pricing.md",
            hosts
        ));
        assert!(is_safe_same_host_https(
            "https://platform.openai.com:443/docs/pricing",
            hosts
        ));
        assert!(!is_safe_same_host_https(
            "http://developers.openai.com/pricing",
            hosts
        ));
        assert!(!is_safe_same_host_https(
            "https://evil.example.com/pricing",
            hosts
        ));
        assert!(!is_safe_same_host_https(
            "https://developers.openai.com@evil.example.com/pricing",
            hosts
        ));
        assert!(!is_safe_same_host_https("https://127.0.0.1/pricing", hosts));
        assert!(!is_safe_same_host_https("https://localhost/pricing", hosts));
        assert!(!is_safe_same_host_https("https://[::1]/pricing", hosts));
        assert!(!is_safe_same_host_https(
            "https://developers.openai.com/api/../secret",
            hosts
        ));
        assert!(!is_safe_same_host_https(
            "https://developers.openai.com:8443/pricing",
            hosts
        ));
    }

    #[test]
    fn test_discover_urls_from_llms_and_sitemap() {
        let hosts = &["docs.example.com"];
        let kws = &["pricing", "price"];
        let llms = r#"
- [Blog Pricing](https://docs.example.com/blog/pricing-update)
- [Price FAQ](https://docs.example.com/docs/price-faq)
- [API Pricing](https://docs.example.com/docs/pricing.md)
- [API Pricing Dup](https://docs.example.com/docs/pricing.md)
- [Evil](https://evil.com/pricing.md)
- [Extra1](https://docs.example.com/docs/a/pricing)
- [Extra2](https://docs.example.com/docs/b/pricing)
"#;
        let found = discover_pricing_urls_from_llms_txt(llms, hosts, kws);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0], "https://docs.example.com/docs/pricing.md");
        assert!(!found.iter().any(|u| u.contains("/blog/")));
        assert!(!found.iter().any(|u| u.contains("evil.com")));

        let sitemap = r#"
<urlset>
  <url><loc>https://docs.example.com/changelog/pricing</loc></url>
  <url><loc>https://docs.example.com/guide/pricing</loc></url>
  <url><loc>https://docs.example.com/guide/price-list</loc></url>
  <url><loc>http://docs.example.com/guide/pricing-http</loc></url>
</urlset>
"#;
        let sm_found = discover_pricing_urls_from_sitemap_xml(sitemap, hosts, kws);
        assert_eq!(sm_found.len(), 2);
        assert_eq!(sm_found[0], "https://docs.example.com/guide/pricing");
    }

    #[test]
    fn test_classify_fetch_failure_semantics() {
        assert_eq!(classify_fetch_failure(404, false), ("not_found", true));
        assert_eq!(classify_fetch_failure(410, false), ("not_found", true));
        assert_eq!(classify_fetch_failure(200, true), ("empty_parse", true));
        assert_eq!(classify_fetch_failure(503, false), ("network_error", false));
        assert_eq!(classify_fetch_failure(0, false), ("network_error", false));
    }

    #[test]
    #[ignore = "uses downloaded public price sheets"]
    fn check_downloaded_tables() {
        for i in 0..4 {
            let doc = std::fs::read_to_string(format!("target/official-check/{i}.md")).unwrap();
            let r = parse(i, &doc);
            println!("{}: {} entries", FEEDS[i].id, r.len());
            assert!(!r.is_empty());
        }
    }
}
