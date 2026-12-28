//! 轻量文件系统事件唤醒器（保守版）：回调内零 I/O、零锁，仅置位原子脏标记并唤醒 Notify。
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Notify;

pub struct FsWakeWatcher {
    watcher: Option<RecommendedWatcher>,
    dirty: Arc<AtomicBool>,
    notify: Arc<Notify>,
    watched: HashSet<PathBuf>,
}

impl FsWakeWatcher {
    pub fn new() -> Self {
        let dirty = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let dirty_cb = Arc::clone(&dirty);
        let notify_cb = Arc::clone(&notify);
        let watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if res.is_ok() {
                dirty_cb.store(true, Ordering::Release);
                notify_cb.notify_one();
            }
        })
        .ok();
        Self {
            watcher,
            dirty,
            notify,
            watched: HashSet::new(),
        }
    }

    /// 安全挂载监听路径：目录不存在、已监听或底层 watcher 不可用时静默跳过，绝不 panic。
    pub fn watch_path(&mut self, path: &Path, recursive: bool) {
        if !path.is_dir() || self.watched.contains(path) {
            return;
        }
        let Some(ref mut watcher) = self.watcher else {
            return;
        };
        let mode = if recursive {
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        if watcher.watch(path, mode).is_ok() {
            self.watched.insert(path.to_path_buf());
        }
    }

    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub async fn notified(&self) {
        self.notify.notified().await;
    }

    #[cfg(test)]
    fn signal_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
        self.notify.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_high_frequency_events() {
        let watcher = FsWakeWatcher::new();
        assert!(!watcher.take_dirty());
        for _ in 0..100 {
            watcher.signal_dirty();
        }
        assert!(watcher.take_dirty());
        assert!(!watcher.take_dirty());
    }
}
