use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_pages_are_sorted_and_count_only_visible_entries() {
        let pool = SqlitePoolOptions::new().max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        for (root, path, exists, state) in [
            ("r", "c.md", 1, "UNKNOWN"), ("r", "a.md", 1, "UNKNOWN"),
            ("r", "b.md", 0, "IGNORED"), ("r", "gone.md", 0, "UNKNOWN"),
            ("other", "x.md", 1, "UNKNOWN"),
        ] {
            sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,local_exists,sync_state,created_at,updated_at) VALUES(?,?,?,?,?,1,1)")
                .bind(root).bind(path).bind(path).bind(exists).bind(state).execute(&db.pool).await.unwrap();
        }
        let first = db.files("r", 2, 0).await.unwrap();
        assert_eq!(first.total, 3);
        assert_eq!(first.items.iter().map(|item| item.relative_path.as_str()).collect::<Vec<_>>(), ["a.md", "b.md"]);
        assert_eq!(first.items[1].status, "IGNORED");
        let next = db.files("r", 2, 2).await.unwrap();
        assert_eq!(next.total, 3);
        assert_eq!(next.items[0].relative_path, "c.md");
        assert!(db.files("r", 2, 4).await.unwrap().items.is_empty());
    }

    #[tokio::test]
    async fn identical_scans_do_not_rewrite_files_and_partial_scans_keep_unseen_entries() {
        let pool = SqlitePoolOptions::new().max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        let local = LocalEntry {
            relative_path: "notes.md".into(), path_key: "notes.md".into(),
            absolute_path: "notes.md".into(), hash: "local".into(), size: 3, mtime_ns: 5,
        };
        let mut remote = RemoteEntry {
            relative_path: "notes.md".into(), path_key: "notes.md".into(),
            hash: "remote".into(), size: 4, modified_at: 6, etag: Some(r#""v1""#.into()),
            is_collection: false,
        };
        let changes = || async {
            sqlx::query_scalar::<_, i64>("SELECT total_changes()")
                .fetch_one(&db.pool).await.unwrap()
        };
        db.update_scan("root", &[local.clone()], &[remote.clone()], &[], true, true).await.unwrap();
        db.update_base("root", "notes.md", Some("local"), Some(&local), Some(&remote)).await.unwrap();
        db.mark_line_endings_equivalent("root", "notes.md").await.unwrap();
        let previous = db.baselines("root").await.unwrap();
        let before = changes().await;
        db.update_scan("root", &[local.clone()], &[remote.clone()], &previous, true, true).await.unwrap();
        assert_eq!(changes().await, before);
        db.update_scan("root", &[], &[], &previous, false, false).await.unwrap();
        assert_eq!(changes().await, before);

        remote.hash = "changed".into();
        remote.etag = Some(r#""v2""#.into());
        db.update_scan("root", &[], &[remote], &previous, true, true).await.unwrap();
        assert_eq!(changes().await - before, 2);
        let files = db.baselines("root").await.unwrap();
        let file = &files[0];
        assert!(!file.local_exists);
        assert!(file.local_hash.is_none());
        assert!(file.remote_exists);
        assert_eq!(file.remote_hash.as_deref(), Some("changed"));
        assert_eq!(file.base_remote_hash.as_deref(), Some("remote"));
        assert_eq!(file.sync_state, "UNKNOWN");
    }

    #[tokio::test]
    async fn ambiguous_legacy_path_keys_stop_sync_without_losing_records() {
        let pool = SqlitePoolOptions::new().max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        for (path, key) in [("ΟΣ.md", "ος.md"), ("οσ.md", "οσ.md")] {
            sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,created_at,updated_at) VALUES ('root',?,?,1,1)")
                .bind(path).bind(key).execute(&db.pool).await.unwrap();
        }
        db.reconcile_file_path_keys().await.unwrap();
        assert_eq!(db.baselines("root").await.unwrap_err().code, "CASE_COLLISION");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_files").fetch_one(&db.pool).await.unwrap(), 2);
    }
}

impl Database {
    // Older releases used String::to_lowercase in some writes, which differs
    // from path_key's per-character folding for e.g. Greek final sigma.
    pub(super) async fn reconcile_file_path_keys(&self) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        let rows = sqlx::query("SELECT id,root_id,relative_path,path_key FROM sync_files")
            .fetch_all(&mut *tx).await?;
        let mut seen = HashSet::new();
        let mut collisions = HashSet::new();
        let mut changes = Vec::new();
        for row in rows {
            let root: String = row.get("root_id");
            let path: String = row.get("relative_path");
            let old: String = row.get("path_key");
            let key = path_key(&path);
            if !seen.insert((root.clone(), key.clone())) {
                collisions.insert(root.clone());
            }
            if key != old {
                changes.push((row.get::<i64, _>("id"), root, key));
            }
        }
        let changes = changes.into_iter().filter(|(_, root, _)| !collisions.contains(root)).collect::<Vec<_>>();
        for (id, _, _) in &changes {
            let temporary = format!(".projectsync-rekey-{}", uuid::Uuid::new_v4());
            sqlx::query("UPDATE sync_files SET path_key=? WHERE id=?")
                .bind(temporary).bind(id).execute(&mut *tx).await?;
        }
        for (id, _, key) in &changes {
            sqlx::query("UPDATE sync_files SET path_key=? WHERE id=?")
                .bind(key).bind(id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn baselines(&self, root_id: &str) -> AppResult<Vec<BaselineEntry>> {
        let rows = sqlx::query("SELECT relative_path,path_key,baseline_state,sync_state,base_hash,base_remote_hash,base_size,base_mtime_ms,local_exists,local_hash,remote_exists,remote_hash,remote_etag,local_size,remote_size,local_mtime_ns,remote_mtime_ms FROM sync_files WHERE root_id=?").bind(root_id).fetch_all(&self.pool).await?;
        let mut seen = HashSet::new();
        for row in &rows {
            let path: &str = row.get("relative_path");
            let stored_key: &str = row.get("path_key");
            let key = path_key(path);
            if key != stored_key || !seen.insert(key) {
                return Err(AppError::new("CASE_COLLISION", format!("本地同步记录包含大小写冲突的路径：{path}；为保护数据，本轮同步已停止")));
            }
        }
        Ok(rows
            .iter()
            .map(|r| BaselineEntry {
                relative_path: r.get("relative_path"),
                path_key: r.get("path_key"),
                baseline_state: r.get("baseline_state"),
                sync_state: r.get("sync_state"),
                base_hash: r.get("base_hash"),
                base_remote_hash: r.get("base_remote_hash"),
                base_size: r
                    .get::<Option<i64>, _>("base_size")
                    .unwrap_or_default()
                    .max(0) as u64,
                base_mtime_ms: r.get::<Option<i64>, _>("base_mtime_ms").unwrap_or_default(),
                local_exists: r.get::<i64, _>("local_exists") != 0,
                local_hash: r.get("local_hash"),
                remote_exists: r.get::<i64, _>("remote_exists") != 0,
                remote_hash: r.get("remote_hash"),
                remote_etag: r.get("remote_etag"),
                local_size: r
                    .get::<Option<i64>, _>("local_size")
                    .unwrap_or_default()
                    .max(0) as u64,
                remote_size: r
                    .get::<Option<i64>, _>("remote_size")
                    .unwrap_or_default()
                    .max(0) as u64,
                local_mtime_ns: r
                    .get::<Option<i64>, _>("local_mtime_ns")
                    .unwrap_or_default(),
                remote_mtime_ms: r
                    .get::<Option<i64>, _>("remote_mtime_ms")
                    .unwrap_or_default(),
            })
            .collect())
    }

    pub async fn apply_rule_state(
        &self,
        root_id: &str,
        ignored: &[String],
        reenabled: &[String],
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;
        for path in ignored {
            sqlx::query("UPDATE sync_files SET sync_state='IGNORED',updated_at=? WHERE root_id=? AND path_key=? AND sync_state!='IGNORED'")
                .bind(unix_ms())
                .bind(root_id)
                .bind(path_key(path))
                .execute(&mut *tx)
                .await?;
        }
        for path in reenabled {
            sqlx::query("UPDATE sync_files SET baseline_state='UNKNOWN',base_hash=NULL,base_remote_hash=NULL,base_size=NULL,base_mtime_ms=NULL,sync_state='UNKNOWN',updated_at=? WHERE root_id=? AND path_key=? AND sync_state='IGNORED'")
                .bind(unix_ms())
                .bind(root_id)
                .bind(path_key(path))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_scan(
        &self,
        root_id: &str,
        local: &[LocalEntry],
        remote: &[RemoteEntry],
        previous: &[BaselineEntry],
        local_complete: bool,
        remote_complete: bool,
    ) -> AppResult<()> {
        let before = previous.iter().map(|entry| (entry.path_key.as_str(), entry))
            .collect::<std::collections::HashMap<_, _>>();
        let local_keys = local.iter().map(|entry| entry.path_key.as_str()).collect::<HashSet<_>>();
        let remote_paths = remote.iter().map(|entry| (entry.path_key.as_str(), entry.relative_path.as_str()))
            .collect::<std::collections::HashMap<_, _>>();
        let mut tx = self.pool.begin().await?;
        let now = unix_ms();
        for file in local {
            let path = remote_paths.get(file.path_key.as_str()).copied().unwrap_or(&file.relative_path);
            if before.get(file.path_key.as_str()).is_some_and(|old| {
                old.local_exists && old.local_hash.as_deref() == Some(file.hash.as_str())
                    && old.local_size == file.size && old.local_mtime_ns == file.mtime_ns
                    && old.relative_path == path
            }) {
                continue;
            }
            sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,local_exists,local_hash,local_size,local_mtime_ns,last_observed_at,created_at,updated_at) VALUES(?,?,?,1,?,?,?,?,?,?) ON CONFLICT(root_id,path_key) DO UPDATE SET sync_state=CASE WHEN sync_state='LINE_ENDINGS_EQUIVALENT' AND local_hash IS NOT excluded.local_hash THEN 'UNKNOWN' ELSE sync_state END,relative_path=excluded.relative_path,local_exists=1,local_hash=excluded.local_hash,local_size=excluded.local_size,local_mtime_ns=excluded.local_mtime_ns,last_observed_at=excluded.last_observed_at,updated_at=excluded.updated_at")
                .bind(root_id).bind(path).bind(&file.path_key).bind(&file.hash).bind(file.size as i64).bind(file.mtime_ns).bind(now).bind(now).bind(now).execute(&mut *tx).await?;
        }
        for file in remote {
            if before.get(file.path_key.as_str()).is_some_and(|old| {
                old.remote_exists && old.remote_hash.as_deref() == Some(file.hash.as_str())
                    && old.remote_size == file.size && old.remote_mtime_ms == file.modified_at
                    && old.remote_etag == file.etag && old.relative_path == file.relative_path
            }) {
                continue;
            }
            sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,remote_exists,remote_hash,remote_etag,remote_size,remote_mtime_ms,last_observed_at,created_at,updated_at) VALUES(?,?,?,1,?,?,?,?,?,?,?) ON CONFLICT(root_id,path_key) DO UPDATE SET sync_state=CASE WHEN sync_state='LINE_ENDINGS_EQUIVALENT' AND remote_hash IS NOT excluded.remote_hash THEN 'UNKNOWN' ELSE sync_state END,relative_path=excluded.relative_path,remote_exists=1,remote_hash=excluded.remote_hash,remote_etag=excluded.remote_etag,remote_size=excluded.remote_size,remote_mtime_ms=excluded.remote_mtime_ms,last_observed_at=excluded.last_observed_at,updated_at=excluded.updated_at")
                .bind(root_id).bind(&file.relative_path).bind(&file.path_key).bind(&file.hash).bind(&file.etag).bind(file.size as i64).bind(file.modified_at).bind(now).bind(now).bind(now).execute(&mut *tx).await?;
        }
        for old in previous {
            if local_complete && (old.local_exists || old.local_hash.is_some())
                && !local_keys.contains(old.path_key.as_str())
            {
                sqlx::query("UPDATE sync_files SET local_exists=0,local_hash=NULL,local_size=NULL,local_mtime_ns=NULL,updated_at=? WHERE root_id=? AND path_key=?")
                    .bind(now).bind(root_id).bind(&old.path_key).execute(&mut *tx).await?;
            }
            if remote_complete && (old.remote_exists || old.remote_hash.is_some())
                && !remote_paths.contains_key(old.path_key.as_str())
            {
                sqlx::query("UPDATE sync_files SET remote_exists=0,remote_hash=NULL,remote_etag=NULL,remote_size=NULL,remote_mtime_ms=NULL,updated_at=? WHERE root_id=? AND path_key=?")
                    .bind(now).bind(root_id).bind(&old.path_key).execute(&mut *tx).await?;
            }
        }
        if local_complete && remote_complete {
            sqlx::query("UPDATE sync_roots SET last_full_scan_at=?,updated_at=? WHERE id=?")
                .bind(now)
                .bind(now)
                .bind(root_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn update_base(
        &self,
        root_id: &str,
        path: &str,
        hash: Option<&str>,
        local: Option<&LocalEntry>,
        remote: Option<&RemoteEntry>,
    ) -> AppResult<()> {
        let key = path_key(path);
        let now = unix_ms();
        let base_size = hash.map(|_| {
            local
                .map(|v| v.size)
                .or_else(|| remote.map(|v| v.size))
                .unwrap_or_default() as i64
        });
        let base_mtime_ms = hash.map(|_| {
            local
                .map(|v| v.mtime_ns / 1_000_000)
                .or_else(|| remote.map(|v| v.modified_at))
                .unwrap_or(now)
        });
        sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,baseline_state,base_hash,base_remote_hash,base_size,base_mtime_ms,local_exists,local_hash,local_size,local_mtime_ns,remote_exists,remote_hash,remote_etag,remote_size,remote_mtime_ms,last_synced_at,last_observed_at,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(root_id,path_key) DO UPDATE SET relative_path=excluded.relative_path,baseline_state=excluded.baseline_state,base_hash=excluded.base_hash,base_remote_hash=excluded.base_remote_hash,base_size=excluded.base_size,base_mtime_ms=excluded.base_mtime_ms,local_exists=excluded.local_exists,local_hash=excluded.local_hash,local_size=excluded.local_size,local_mtime_ns=excluded.local_mtime_ns,remote_exists=excluded.remote_exists,remote_hash=excluded.remote_hash,remote_etag=excluded.remote_etag,remote_size=excluded.remote_size,remote_mtime_ms=excluded.remote_mtime_ms,last_synced_at=excluded.last_synced_at,last_observed_at=excluded.last_observed_at,updated_at=excluded.updated_at")
            .bind(root_id).bind(path).bind(key).bind(if hash.is_some(){"PRESENT"}else{"DELETED"}).bind(hash).bind(hash.and(remote.map(|v| v.hash.as_str()))).bind(base_size).bind(base_mtime_ms)
            .bind(local.is_some() as i64).bind(local.map(|v|v.hash.as_str())).bind(local.map(|v|v.size as i64)).bind(local.map(|v|v.mtime_ns))
            .bind(remote.is_some() as i64).bind(remote.map(|v|v.hash.as_str())).bind(remote.and_then(|v|v.etag.as_deref())).bind(remote.map(|v|v.size as i64)).bind(remote.map(|v|v.modified_at))
            .bind(now).bind(now).bind(now).bind(now).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn files(&self, root_id: &str, limit: u32, offset: u32) -> AppResult<SyncFilePageDto> {
        let mut tx = self.pool.begin().await?;
        let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_files WHERE root_id=? AND (local_exists=1 OR remote_exists=1 OR sync_state='IGNORED')")
            .bind(root_id).fetch_one(&mut *tx).await?;
        let rows = sqlx::query("SELECT relative_path,local_exists,remote_exists,local_hash,remote_hash,sync_state,local_size,remote_size,local_mtime_ns,remote_mtime_ms FROM sync_files WHERE root_id=? AND (local_exists=1 OR remote_exists=1 OR sync_state='IGNORED') ORDER BY relative_path LIMIT ? OFFSET ?")
            .bind(root_id).bind(limit.clamp(1, 500) as i64).bind(offset as i64).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let items = rows
            .iter()
            .map(|r| {
                let local_exists = r.get::<i64, _>("local_exists") != 0;
                let remote_exists = r.get::<i64, _>("remote_exists") != 0;
                let local_hash: Option<String> = r.get("local_hash");
                let remote_hash: Option<String> = r.get("remote_hash");
                let sync_state = r.get::<String, _>("sync_state");
                let state = if sync_state == "IGNORED" {
                    "IGNORED"
                } else if local_exists
                    && remote_exists
                    && (local_hash == remote_hash || sync_state == "LINE_ENDINGS_EQUIVALENT")
                {
                    "IN_SYNC"
                } else if local_exists
                    && remote_exists
                    && local_hash.is_some()
                    && remote_hash.is_some()
                {
                    "CONFLICT"
                } else if local_exists {
                    "MODIFIED_LOCAL"
                } else {
                    "MODIFIED_REMOTE"
                };
                SyncFileItemDto {
                    relative_path: r.get("relative_path"),
                    status: state.to_owned(),
                    size_bytes: r
                        .get::<Option<i64>, _>("local_size")
                        .or_else(|| r.get("remote_size"))
                        .unwrap_or_default()
                        .max(0) as u64,
                    local_modified_at: r
                        .get::<Option<i64>, _>("local_mtime_ns")
                        .unwrap_or_default()
                        / 1_000_000,
                    remote_modified_at: r.get("remote_mtime_ms"),
                    blake3_hash: local_hash.or(remote_hash).unwrap_or_default(),
                }
            })
            .collect();
        Ok(SyncFilePageDto { items, total: total.max(0) as u64 })
    }

    pub async fn mark_line_endings_equivalent(&self, root_id: &str, path: &str) -> AppResult<()> {
        sqlx::query("UPDATE sync_files SET sync_state='LINE_ENDINGS_EQUIVALENT',updated_at=? WHERE root_id=? AND path_key=?")
            .bind(unix_ms()).bind(root_id).bind(path_key(path)).execute(&self.pool).await?;
        Ok(())
    }
}
