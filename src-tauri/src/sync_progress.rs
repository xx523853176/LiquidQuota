//! Short, in-memory progress history for settings. Only application-defined
//! stage labels are allowed here, never request payloads or account identifiers.
use crate::config::QuotaSnapshot;
use crate::scheduler::{TARGET_AGY, TARGET_CODEX, TARGET_GEM, TARGET_STUDIO};
use crate::AppState;
use serde::Serialize;
use std::{collections::{HashMap, VecDeque}, sync::Arc};
use tauri::{AppHandle, Emitter, Manager};

pub(crate) type Reporter = Arc<dyn Fn(&'static str, &str) + Send + Sync>;

#[derive(Clone, Serialize)]
struct Entry {
    ts: f64,
    source: &'static str,
    stage: String,
}

#[derive(Default, Clone, Serialize)]
pub(crate) struct Progress {
    revision: u64,
    active: HashMap<&'static str, String>,
    events: VecDeque<Entry>,
}

impl Progress {
    fn record(&mut self, source: &'static str, stage: &str, finished: bool) {
        if finished {
            self.active.remove(source);
        } else {
            self.active.insert(source, stage.into());
        }
        self.revision += 1;
        self.events.push_front(Entry {
            ts: crate::api_client::now_unix_secs(),
            source,
            stage: stage.into(),
        });
        self.events.truncate(48);
    }
}

fn publish(app: &AppHandle, source: &'static str, stage: &str, finished: bool) {
    let Some(state) = app.try_state::<Arc<AppState>>() else { return };
    let snapshot = {
        let Ok(mut log) = state.sync_progress.lock() else { return };
        log.record(source, stage, finished);
        log.clone()
    };
    let _ = app.emit_to("settings", "sync-progress", snapshot);
}

pub(crate) fn reporter(app: &AppHandle) -> Reporter {
    let app = app.clone();
    Arc::new(move |source, stage| publish(&app, source, stage, false))
}

pub(crate) fn finish(app: &AppHandle, source: &'static str, stage: &str) {
    publish(app, source, stage, true);
}

pub(crate) fn finish_quota(app: &AppHandle, targets: u8, snap: &QuotaSnapshot) {
    let ch = &snap.channels;
    for (mask, id, status, err) in [
        (TARGET_GEM, "gem", &ch.gemini, &ch.gemini_err),
        (TARGET_AGY, "agy", &ch.agy, &ch.agy_err),
        (TARGET_STUDIO, "studio", &ch.studio, &ch.studio_err),
        (TARGET_CODEX, "codex", &ch.codex, &ch.codex_err),
    ] {
        if targets & mask == 0 { continue; }
        let label = match status.as_str() {
            "已直连" => "额度已更新",
            "需登录" => "需登录",
            "API Key" => "API Key 无订阅额度",
            "未安装 CLI" => "未安装 CLI",
            _ if err.contains("429") => "请求受限",
            _ if !err.is_empty() => "查询失败",
            _ => "未更新",
        };
        finish(app, id, label);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaved_stages_are_independent_and_bounded() {
        let mut progress = Progress::default();
        progress.record("gem", "读取额度", false);
        progress.record("agy", "查询 CLI", false);
        progress.record("agy", "网页回退", false);
        progress.record("gem", "额度已更新", true);
        assert!(!progress.active.contains_key("gem"));
        assert_eq!(progress.active["agy"], "网页回退");
        for _ in 0..55 { progress.record("gem_sync", "读取会话", false); }
        assert_eq!(progress.events.len(), 48);
        assert_eq!(progress.active["agy"], "网页回退");
        assert_eq!(progress.revision, 59);
    }
}
