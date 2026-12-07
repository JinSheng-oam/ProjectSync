mod watcher;

use crate::{
    domain::{AppError, AppResult, SyncRootDto},
    filesystem::RuleEngine,
    storage::Database,
    sync_engine::SyncCoordinator,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};
use tauri::{AppHandle, Manager};
use tokio::{sync::{mpsc, Mutex as AsyncMutex}, task::JoinHandle, time::Instant};
use tracing_appender::non_blocking::WorkerGuard;
use watcher::{WatchedRoot, WatchFilter, WatchSignal};

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub sync: SyncCoordinator,
    pub data_dir: PathBuf,
    watchers: Arc<Mutex<HashMap<String, WatchedRoot>>>,
    pub(crate) watcher_config: Arc<AsyncMutex<()>>,
    watch_sender: mpsc::UnboundedSender<Arc<WatchSignal>>,
    watch_receiver: Arc<Mutex<Option<mpsc::UnboundedReceiver<Arc<WatchSignal>>>>>,
    _log_guard: Arc<Mutex<Option<WorkerGuard>>>,
}

impl AppState {
    pub async fn initialize(app: &AppHandle) -> AppResult<Self> {
        let data_dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or(
                app.path()
                    .app_local_data_dir()
                    .map_err(|e| AppError::new("APP_PATH_ERROR", e.to_string()))?,
            )
            .join("ProjectSync");
        let logs = data_dir.join("logs");
        let db_path = data_dir.join("data").join("projectsync.db");
        tokio::fs::create_dir_all(&logs).await?;
        prune_old_logs(&logs, 30).await;
        for directory in [
            data_dir.join("cache"),
            data_dir.join("staging"),
            data_dir.join("trash"),
        ] {
            tokio::fs::create_dir_all(directory).await?;
        }
        let appender = tracing_appender::rolling::daily(&logs, "app.log");
        let (writer, guard) = tracing_appender::non_blocking(appender);
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,projectsync=debug"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(writer)
            .try_init();
        let db = Database::open(&db_path).await?;
        db.recover_interrupted().await?;
        let sync = SyncCoordinator::new(db.clone(), data_dir.clone(), app.clone());
        let (watch_sender, watch_receiver) = mpsc::unbounded_channel();
        Ok(Self {
            db,
            sync,
            data_dir,
            watchers: Arc::new(Mutex::new(HashMap::new())),
            watcher_config: Arc::new(AsyncMutex::new(())),
            watch_sender,
            watch_receiver: Arc::new(Mutex::new(Some(watch_receiver))),
            _log_guard: Arc::new(Mutex::new(Some(guard))),
        })
    }

    pub async fn install_watcher(&self, root: &SyncRootDto) -> AppResult<()> {
        let _configuration = self.watcher_config.lock().await;
        if !root.enabled {
            self.remove_watcher(&root.id);
            return Ok(());
        }
        let current = self.db.root(&root.id).await?;
        if !current.enabled {
            self.remove_watcher(&root.id);
            return Ok(());
        }
        if self.watchers.lock().map_err(|_| AppError::new("WATCHER_ERROR", "本地文件监听状态不可用"))?.contains_key(&root.id) {
            return Ok(());
        }
        let rules = self.db.rules(&root.id).await?;
        let filter = Arc::new(RwLock::new(WatchFilter::new(
            current.local_path.clone(), RuleEngine::compile(&rules)?, current.exclude_git_tracked,
        )));
        let signal = Arc::new(WatchSignal::new(root.id.clone(), self.watch_sender.clone()));
        let callback_filter = filter.clone();
        let callback_signal = signal.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<notify::Event>| {
                let affects_sync = match result {
                    Ok(event) => callback_filter.read().map(|filter| filter.affects_sync(&event)).unwrap_or(true),
                    Err(_) => true,
                };
                if affects_sync { callback_signal.changed(); }
            },
            notify::Config::default(),
        )
        .map_err(|e| AppError::new("WATCHER_ERROR", format!("创建本地文件监听失败：{e}")))?;
        let mut watchers = self
            .watchers
            .lock()
            .map_err(|_| AppError::new("WATCHER_ERROR", "本地文件监听状态不可用"))?;
        if watchers.contains_key(&root.id) {
            return Ok(());
        }
        watcher
            .watch(&current.local_path, RecursiveMode::Recursive)
            .map_err(|e| AppError::new("WATCHER_ERROR", format!("监听本地同步目录失败：{e}")))?;
        watchers.insert(root.id.clone(), WatchedRoot { _watcher: watcher, filter, signal });
        Ok(())
    }

    pub fn update_watcher_rules(&self, root_id: &str, rules: &[crate::domain::SyncRuleDto]) {
        let Ok(engine) = RuleEngine::compile(rules) else { return; };
        if let Ok(watchers) = self.watchers.lock() {
            if let Some(watcher) = watchers.get(root_id) {
                if let Ok(mut filter) = watcher.filter.write() { filter.rules = engine; }
                watcher.signal.changed();
            }
        }
    }

    pub fn update_watcher_git_exclusion(&self, root_id: &str, enabled: bool) {
        if let Ok(watchers) = self.watchers.lock() {
            if let Some(watcher) = watchers.get(root_id) {
                if let Ok(mut filter) = watcher.filter.write() { filter.exclude_git_tracked = enabled; }
                watcher.signal.changed();
            }
        }
    }

    fn is_current_watcher(&self, signal: &Arc<WatchSignal>) -> bool {
        self.watchers.lock().ok().and_then(|watchers| watchers.get(&signal.root_id)
            .map(|watcher| Arc::ptr_eq(&watcher.signal, signal))).unwrap_or(false)
    }

    pub fn remove_watcher(&self, root_id: &str) {
        if let Ok(mut watchers) = self.watchers.lock() {
            watchers.remove(root_id);
        }
    }

    pub fn start_background(&self, app: AppHandle) {
        let receiver = self
            .watch_receiver
            .lock()
            .ok()
            .and_then(|mut slot| slot.take());
        let Some(mut receiver) = receiver else {
            return;
        };
        let state = self.clone();
        let pending_watch_syncs = Arc::new(Mutex::new(HashSet::<String>::new()));
        tauri::async_runtime::spawn(async move {
            let mut debounce: HashMap<String, JoinHandle<()>> = HashMap::new();
            let mut last_poll: HashMap<String, Instant> = HashMap::new();
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            loop {
                tokio::select! {
                    Some(signal)=receiver.recv()=>{
                        if !state.is_current_watcher(&signal) { continue; }
                        let root_id = signal.root_id.clone();
                        if let Some(previous)=debounce.remove(&root_id){previous.abort();}
                        let delayed=state.clone();let id=root_id.clone();
                        let pending_watch_syncs = pending_watch_syncs.clone();
                        let handle=tokio::spawn(async move {
                            let wait=delayed.db.root(&id).await.map(|r|r.debounce_ms).unwrap_or(1200);
                            let seen = loop {
                                let seen = signal.generation();
                                tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                                if signal.generation() == seen { break seen; }
                            };
                            signal.finish_debounce(seen);
                            if !delayed.is_current_watcher(&signal) { return; }
                            let pending = pending_watch_syncs.clone();
                            tokio::spawn(async move {
                                let inserted = pending
                                    .lock()
                                    .map(|mut roots| roots.insert(id.clone()))
                                    .unwrap_or(false);
                                if !inserted {
                                    return;
                                }
                                let seen = signal.generation();
                                loop {
                                    if !delayed.is_current_watcher(&signal) { break; }
                                    if let Some(wait) = delayed.sync.automatic_retry_delay(&id) {
                                        tokio::time::sleep(wait.min(Duration::from_secs(10))).await;
                                        continue;
                                    }
                                    match delayed.sync.sync_now_if_idle(&id).await {
                                        Ok(Some(_)) => break,
                                        Ok(None) => tokio::time::sleep(Duration::from_secs(1)).await,
                                        Err(error) => {
                                            tracing::debug!(root_id=%id,error=%error,"watcher sync pass did not complete");
                                            break;
                                        }
                                    }
                                }
                                if let Ok(mut roots) = pending.lock() {
                                    roots.remove(&id);
                                }
                                if delayed.is_current_watcher(&signal) {
                                    signal.requeue_if_changed(seen);
                                }
                            });
                        });
                        debounce.insert(root_id,handle);
                    }
                    _=interval.tick()=>{
                        let roots=match state.db.roots().await {Ok(roots)=>roots,Err(error)=>{tracing::error!(error=%error,"unable to list projects for scheduler");continue;}};
                        let active_ids = roots.iter().filter(|root| root.enabled).map(|root| root.id.clone()).collect::<HashSet<_>>();
                        prune_scheduler_maps(&mut debounce, &mut last_poll, &active_ids);
                        let now=Instant::now();
                        for root in roots.into_iter().filter(|root|root.enabled){
                            let retry_due=state.db.has_due_retry(&root.id).await.unwrap_or(false);
                            let due=retry_due||last_poll.get(&root.id).map(|last|now.duration_since(*last)>=Duration::from_secs(root.poll_interval_seconds.max(10) as u64)).unwrap_or(true);
                            if due && state.sync.automatic_retry_delay(&root.id).is_none() {last_poll.insert(root.id.clone(),now);let sync=state.sync.clone();let id=root.id.clone();tokio::spawn(async move{if let Err(error)=sync.sync_now_if_idle(&id).await{tracing::debug!(root_id=%id,error=%error,"scheduled sync pass did not complete");}});}
                            if let Err(error)=state.install_watcher(&root).await{tracing::warn!(root_id=%root.id,error=%error,"local watcher unavailable; periodic scans remain active");}
                        }
                    }
                    else=>break,
                }
            }
            let _ = app;
        });
    }

    pub async fn export_diagnostics(&self, destination: &std::path::Path) -> AppResult<()> {
        use std::{fs::File, io::Write};
        let history = self.db.history("", None, 100, 0, None, None, None).await?;
        let roots = self.db.roots().await?.into_iter().map(|root|serde_json::json!({
            "id":root.id,"remoteProjectId":root.remote_project_id,"accountId":root.account_id,
            "enabled":root.enabled,"status":root.status,"pollIntervalSeconds":root.poll_interval_seconds,
            "debounceMs":root.debounce_ms,"lastSyncAt":root.last_sync_at
        })).collect::<Vec<_>>();
        let accounts = self.db.accounts().await?.into_iter().map(|account|serde_json::json!({
            "id":account.id,"server":crate::webdav::redact_url(&account.url),"tlsVerify":account.tls_verify,
            "status":account.status,"capabilities":account.capabilities
        })).collect::<Vec<_>>();
        let history = history
            .into_iter()
            .map(|item| {
                serde_json::json!({
                    "id":item.id,"rootId":item.root_id,"action":item.action,"status":item.status,
                    "bytes":item.bytes,"timestamp":item.timestamp,"errorCode":item.error_code
                })
            })
            .collect::<Vec<_>>();
        let payload = serde_json::json!({"app":"ProjectSync","version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"roots":roots,"accounts":accounts,"history":history});
        if let Some(parent) = destination.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let path = destination.to_path_buf();
        tokio::task::spawn_blocking(move || -> AppResult<()> {
            let file = File::create(&path)
                .map_err(|e| AppError::new("DIAGNOSTICS_EXPORT_FAILED", e.to_string()))?;
            let mut archive = zip::ZipWriter::new(file);
            archive
                .start_file(
                    "diagnostics.json",
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .map_err(|e| AppError::new("DIAGNOSTICS_EXPORT_FAILED", e.to_string()))?;
            archive
                .write_all(
                    serde_json::to_string_pretty(&payload)
                        .map_err(|e| AppError::new("SERIALIZATION_ERROR", e.to_string()))?
                        .as_bytes(),
                )
                .map_err(|e| AppError::new("DIAGNOSTICS_EXPORT_FAILED", e.to_string()))?;
            archive
                .finish()
                .map_err(|e| AppError::new("DIAGNOSTICS_EXPORT_FAILED", e.to_string()))?;
            Ok(())
        })
        .await
        .map_err(|e| AppError::new("DIAGNOSTICS_EXPORT_FAILED", e.to_string()))??;
        Ok(())
    }
}

fn prune_scheduler_maps(
    debounce: &mut HashMap<String, JoinHandle<()>>,
    last_poll: &mut HashMap<String, Instant>,
    active_ids: &HashSet<String>,
) {
    debounce.retain(|id, handle| {
        if !active_ids.contains(id) {
            handle.abort();
            false
        } else {
            !handle.is_finished()
        }
    });
    last_poll.retain(|id, _| active_ids.contains(id));
}

#[cfg(test)]
mod scheduler_tests {
    use super::*;

    #[tokio::test]
    async fn scheduler_discards_removed_projects_and_finished_debounce_tasks() {
        let done = tokio::spawn(async {});
        while !done.is_finished() { tokio::task::yield_now().await; }
        let removed = tokio::spawn(std::future::pending::<()>());
        let live = tokio::spawn(std::future::pending::<()>());
        let mut debounce = HashMap::from([("finished".into(), done), ("removed".into(), removed), ("live".into(), live)]);
        let mut last_poll = HashMap::from([("removed".into(), Instant::now()), ("live".into(), Instant::now())]);
        let active = HashSet::from(["finished".into(), "live".into()]);
        prune_scheduler_maps(&mut debounce, &mut last_poll, &active);
        assert_eq!(debounce.keys().map(String::as_str).collect::<Vec<_>>(), vec!["live"]);
        assert_eq!(last_poll.keys().map(String::as_str).collect::<Vec<_>>(), vec!["live"]);
        debounce.remove("live").unwrap().abort();
    }
}

async fn prune_old_logs(directory: &std::path::Path, retention_days: u64) {
    let cutoff =
        std::time::SystemTime::now() - Duration::from_secs(retention_days.saturating_mul(86_400));
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(error=%error,"unable to inspect log retention directory");
            return;
        }
    };
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(error=%error,"unable to continue log retention scan");
                break;
            }
        };
        let metadata = match entry.metadata().await {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.is_file()
            && metadata
                .modified()
                .ok()
                .is_some_and(|modified| modified < cutoff)
        {
            if let Err(error) = tokio::fs::remove_file(entry.path()).await {
                tracing::warn!(error=%error,"unable to remove expired log file");
            }
        }
    }
}
