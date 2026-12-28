use super::{builtin_fallback_pricing, PricingCache};
use crate::config::atomic_write_json;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PricingCacheSig {
    cache_meta: Option<(u64, SystemTime)>,
    history: Vec<(String, u64, SystemTime)>,
}

#[derive(Debug, Clone)]
struct CachedPricing {
    sig: PricingCacheSig,
    pricing: PricingCache,
}

#[derive(Debug, Default)]
struct PricingCacheSlot {
    gen: u64,
    cached: Option<CachedPricing>,
}

static PRICING_MEM_CACHE: OnceLock<Mutex<HashMap<PathBuf, PricingCacheSlot>>> = OnceLock::new();

fn pricing_cache_key(data_dir: &Path) -> PathBuf {
    fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf())
}

fn read_file_meta(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), meta.modified().ok()?))
}

fn compute_pricing_sig(data_dir: &Path) -> PricingCacheSig {
    let cache_meta = read_file_meta(&data_dir.join("pricing_cache.json"));
    let mut history = Vec::new();
    if let Ok(entries) = fs::read_dir(data_dir.join("price_history")) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("json") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Some((len, modified)) = read_file_meta(&path) {
                history.push((name.to_string(), len, modified));
            }
        }
    }
    history.sort_by(|a, b| a.0.cmp(&b.0));
    PricingCacheSig {
        cache_meta,
        history,
    }
}

pub(super) fn invalidate_pricing_cache(data_dir: &Path) {
    let key = pricing_cache_key(data_dir);
    let cache = PRICING_MEM_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    let slot = map.entry(key).or_default();
    slot.gen = slot.gen.wrapping_add(1);
    slot.cached = None;
}

fn load_pricing_uncached(data_dir: &Path) -> PricingCache {
    let path = data_dir.join("pricing_cache.json");
    let Ok(text) = fs::read_to_string(&path) else {
        return builtin_fallback_pricing();
    };
    let mut parsed =
        serde_json::from_str::<PricingCache>(&text).unwrap_or_else(|_| builtin_fallback_pricing());
    if parsed.is_fallback || parsed.prices.is_empty() {
        builtin_fallback_pricing()
    } else {
        // 自动升级旧缓存里过低的 helium 估算价（0.30 -> 1.50 / 0.075 / 7.50）
        for p in &mut parsed.prices {
            let kl = p.model_key.to_ascii_lowercase();
            if (kl == "gemini-helium" || kl == "gemini-4-helium") && p.input_per_m < 0.5 {
                p.input_per_m = 1.50;
                p.cache_read_per_m = 0.075;
                p.output_per_m = 7.50;
            }
        }
        if let Ok(entries) = fs::read_dir(data_dir.join("price_history")) {
            for file in entries.flatten() {
                let path = file.path();
                let Some(ms) = path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .and_then(|s| s.parse::<u64>().ok())
                else {
                    continue;
                };
                let time = ms as f64 / 1000.;
                if time > parsed.updated_at + 0.001 {
                    continue;
                }
                if let Some(old) = fs::read(&path)
                    .ok()
                    .and_then(|v| serde_json::from_slice::<PricingCache>(&v).ok())
                {
                    parsed.snapshots.push((time, std::sync::Arc::new(old)));
                }
            }
            parsed.snapshots.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        parsed.ensure_fx_and_packs();
        parsed
    }
}

pub fn load_pricing(data_dir: &Path) -> PricingCache {
    let key = pricing_cache_key(data_dir);
    let cache = PRICING_MEM_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let gen_before = {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).map_or(0, |s| s.gen)
    };
    let sig = compute_pricing_sig(data_dir);
    {
        let map = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = map.get(&key) {
            if let Some(ref entry) = slot.cached {
                if entry.sig == sig {
                    return entry.pricing.clone();
                }
            }
        }
    }
    let loaded = load_pricing_uncached(data_dir);
    {
        let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
        let slot = map.entry(key).or_default();
        if slot.gen == gen_before {
            slot.cached = Some(CachedPricing {
                sig,
                pricing: loaded.clone(),
            });
        }
    }
    loaded
}

pub fn save_pricing(data_dir: &Path, pricing: &PricingCache) {
    for (ts, prev) in &pricing.snapshots {
        let dir = data_dir.join("price_history");
        let path = dir.join(format!("{:.0}.json", ts * 1000.));
        if !path.exists()
            && (fs::create_dir_all(&dir).is_err()
                || atomic_write_json(&path, prev.as_ref()).is_err())
        {
            eprintln!("无法保存旧费率，保留上一版缓存");
            return;
        }
    }
    let _ = atomic_write_json(&data_dir.join("pricing_cache.json"), pricing);
    invalidate_pricing_cache(data_dir);
}
