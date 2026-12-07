use crate::filesystem::RuleEngine;
use notify::{Event, EventKind, RecommendedWatcher};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock, atomic::{AtomicBool, AtomicU64, Ordering}},
};
use tokio::sync::mpsc;

pub(super) struct WatchedRoot {
    pub _watcher: RecommendedWatcher,
    pub filter: Arc<RwLock<WatchFilter>>,
    pub signal: Arc<WatchSignal>,
}

pub(super) struct WatchFilter {
    root: PathBuf,
    pub rules: RuleEngine,
    pub exclude_git_tracked: bool,
}

impl WatchFilter {
    pub fn new(root: PathBuf, rules: RuleEngine, exclude_git_tracked: bool) -> Self {
        Self { root, rules, exclude_git_tracked }
    }

    pub fn affects_sync(&self, event: &Event) -> bool {
        if event.need_rescan() || event.paths.is_empty()
            || matches!(event.kind, EventKind::Any | EventKind::Other)
        {
            return true;
        }
        if matches!(event.kind, EventKind::Access(_)) {
            return false;
        }
        event.paths.iter().any(|path| self.path_affects_sync(path))
    }

    fn path_affects_sync(&self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(&self.root) else { return true; };
        if relative.as_os_str().is_empty() { return true; }
        let relative = relative.components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>().join("/");
        // Git's index can change which files are excluded, even when .git is
        // outside the normal synchronization rules.
        if self.exclude_git_tracked && relative.split('/').any(|part| part.eq_ignore_ascii_case(".git")) {
            return true;
        }
        self.rules.may_affect_event(&relative)
    }
}

/// At most one undebounced notification per root is present in the channel.
pub(super) struct WatchSignal {
    pub root_id: String,
    sender: mpsc::UnboundedSender<Arc<WatchSignal>>,
    queued: AtomicBool,
    generation: AtomicU64,
}

impl WatchSignal {
    pub fn new(root_id: String, sender: mpsc::UnboundedSender<Arc<Self>>) -> Self {
        Self { root_id, sender, queued: AtomicBool::new(false), generation: AtomicU64::new(0) }
    }

    pub fn changed(self: &Arc<Self>) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.enqueue();
    }

    pub fn generation(&self) -> u64 { self.generation.load(Ordering::SeqCst) }

    pub fn enqueue(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::SeqCst) && self.sender.send(self.clone()).is_err() {
            self.queued.store(false, Ordering::SeqCst);
        }
    }

    pub fn finish_debounce(self: &Arc<Self>, seen: u64) {
        self.queued.store(false, Ordering::SeqCst);
        // An event can arrive between checking the generation and clearing the
        // flag. Requeue it; the atomic flag prevents a duplicate notification.
        if self.generation() != seen { self.enqueue(); }
    }

    pub fn requeue_if_changed(self: &Arc<Self>, seen: u64) {
        if self.generation() != seen { self.enqueue(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{RuleType, SyncRuleDto};
    use notify::event::{ModifyKind, RenameMode};

    fn rule(kind: RuleType, pattern: &str) -> SyncRuleDto {
        SyncRuleDto { id: None, rule_type: kind, pattern: pattern.into(), priority: 0, enabled: true }
    }

    #[test]
    fn filters_only_certainly_unrelated_paths_and_keeps_git_and_renames() {
        let root = PathBuf::from("C:/watch-root");
        let filter = WatchFilter::new(root.clone(), RuleEngine::compile(&[
            rule(RuleType::Include, "docs/**"),
            rule(RuleType::Exclude, "**/node_modules/**"),
        ]).unwrap(), true);
        let change = |path: &str| Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join(path));
        assert!(filter.affects_sync(&change("docs/readme.md")));
        assert!(!filter.affects_sync(&change("other/readme.md")));
        assert!(!filter.affects_sync(&change("docs/node_modules/pkg/a.js")));
        assert!(filter.affects_sync(&change(".git/index")));
        assert!(filter.affects_sync(&Event::new(EventKind::Any)));
        assert!(filter.affects_sync(&change("docs")));
        assert!(filter.affects_sync(&Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(root.join("other/readme.md")).add_path(root.join("docs/readme.md"))));
        assert!(filter.affects_sync(&Event::new(EventKind::Modify(ModifyKind::Any))
            .add_path(PathBuf::from("C:/elsewhere/file"))));
    }

    #[test]
    fn coalesces_events_and_requeues_a_change_during_debounce() {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let signal = Arc::new(WatchSignal::new("root".into(), sender));
        for _ in 0..10_000 { signal.changed(); }
        assert!(receiver.try_recv().is_ok());
        assert!(receiver.try_recv().is_err());
        let seen = signal.generation();
        signal.changed();
        signal.finish_debounce(seen);
        assert!(receiver.try_recv().is_ok());
        assert!(receiver.try_recv().is_err());

        // A notification can finish debouncing while an earlier scan is busy.
        // The earlier scan must schedule one more pass when it finishes.
        signal.finish_debounce(signal.generation());
        let scan_generation = signal.generation();
        signal.changed();
        assert!(receiver.try_recv().is_ok());
        signal.finish_debounce(signal.generation());
        signal.requeue_if_changed(scan_generation);
        assert!(receiver.try_recv().is_ok());
        assert!(receiver.try_recv().is_err());
    }
}
