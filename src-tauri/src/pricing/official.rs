use super::*;
pub const FEEDS: [(&str, &str, &str); 4] = [
    (
        "openai",
        "OpenAI",
        "https://developers.openai.com/api/docs/pricing",
    ),
    (
        "anthropic",
        "Anthropic",
        "https://platform.claude.com/docs/en/about-claude/pricing",
    ),
    (
        "bigmodel",
        "智谱国内",
        "https://docs.bigmodel.cn/cn/guide/start/pricing",
    ),
    (
        "zai",
        "Z.AI 国际",
        "https://docs.z.ai/guides/overview/pricing",
    ),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Table {
    pub fetched: f64,
    pub rates: HashMap<String, [f64; 3]>,
}

pub async fn fetch(client: &Client, idx: usize) -> Option<String> {
    let resp = client
        .get(format!("{}.md", FEEDS[idx].2))
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    if resp.content_length().unwrap_or(0) > 2_000_000 {
        return None;
    }
    let s = resp.text().await.ok()?;
    (s.len() < 2_000_000).then_some(s)
}

fn money(s: &str, cny: bool) -> Option<f64> {
    let s = s.trim().trim_start_matches('\\');
    let value = if cny { s } else { s.strip_prefix('$')? };
    let amount = value.split(" / MTok").next()?.trim().parse::<f64>().ok()?;
    (amount.is_finite() && amount >= 0. && amount < 100000.).then_some(amount)
}

// Use only complete, explicitly identified text tables. Never substitute cache
// writes or storage prices for cache reads, nor a batch price for standard.
pub fn parse(idx: usize, text: &str) -> HashMap<String, [f64; 3]> {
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
            format = match idx {
                0 if !tier.is_empty()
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
                0 if !tier.is_empty() && cells[1..4] == ["Input", "Output", "Cached input"] => 2,
                1 if !anthropic_done
                    && cells.len() == 6
                    && cells[1] == "Base input tokens"
                    && cells[4].starts_with("Cache hits")
                    && cells[5] == "Output tokens" =>
                {
                    anthropic_done = true;
                    3
                }
                2 if cells.len() >= 6
                    && cells[2].starts_with("输入单价（元/百万")
                    && cells[3].starts_with("输出单价（元/百万")
                    && cells[5].starts_with("缓存命中（元/百万") =>
                {
                    4
                }
                3 if cells.len() >= 5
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
            let read = |i| money(*cells.get(i)?, idx == 2);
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
                    format!("{}/{raw}", FEEDS[idx].0),
                    if idx == 2 {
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
        let s="### Standard pricing data\n| Model | Input | Output | Cached input |\n| gpt-test | $1 | $4 | $0.1 |\n| gpt-bad | $2 | $4 | - |\n### Batch pricing data\n| Model | Input | Output | Cached input |\n| gpt-test | $0.5 | $2 | $0.05 |";
        let p = parse(0, s);
        assert_eq!(p.len(), 1);
        assert_eq!(p["gpt-test|standard|short"], [1., 0.1, 4.]);
        assert!(parse(1, s).is_empty());
        assert!(parse(2, "<html>invalid</html>").is_empty());
    }
    #[test]
    #[ignore = "uses downloaded public price sheets"]
    fn check_downloaded_tables() {
        for i in 0..4 {
            let doc = std::fs::read_to_string(format!("target/official-check/{i}.md")).unwrap();
            let r = parse(i, &doc);
            println!("{}: {} entries", FEEDS[i].0, r.len());
            assert!(!r.is_empty());
            if i == 0 {
                assert!(
                    r.contains_key("gpt-6.3-astra|standard|short")
                        && r.contains_key("gpt-6.2-sol|ultrafast|long")
                );
            }
            if i == 1 {
                assert!(r.contains_key("claude-opus-4-6"));
            }
        }
    }
}
