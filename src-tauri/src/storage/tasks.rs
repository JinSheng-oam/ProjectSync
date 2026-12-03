use super::*;

// Match both planning-time and execution-time rows, including older clients' messages.
const REMOTE_TRASH_BLOCK: &str = "status IN ('BLOCKED','FAILED')
    AND last_error_code='BLOCKED_SERVER_CAPABILITY'
    AND (operation='MOVE_REMOTE_TO_TRASH' OR (operation='BLOCKED' AND (
        instr(last_error_message,'受保护的 MOVE') > 0 OR
        instr(last_error_message,'保护的远端 MOVE') > 0 OR
        instr(last_error_message,'远端文件没有可用的强 ETag') > 0
    )))";

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn failed_download_only_suppresses_the_same_remote_content() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        let action = SyncAction::DownloadUpdate;
        let (id, ready) = db.prepare_task("r", "notes.md", &action, 4, Some("local"), None, Some("old")).await.unwrap();
        assert!(ready);
        db.set_task(&id, TaskStatus::Failed, 0, None).await.unwrap();
        let (deferred, ready) = db.prepare_task("r", "notes.md", &action, 4, Some("local"), None, Some("old")).await.unwrap();
        assert!(!ready);
        assert_eq!(db.deferred_task_status(&deferred).await.unwrap(), Some(TaskStatus::Failed));
        assert!(db.prepare_task("r", "notes.md", &action, 4, Some("local"), None, Some("new")).await.unwrap().1);
    }

    #[tokio::test]
    async fn acknowledgement_hides_only_remote_trash_and_survives_replanning() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        let root = "root";
        let path = "notes.md";
        let etag = Some("\"v1\"");
        let (trash, _) = db.prepare_task(root, path, &SyncAction::MoveRemoteToTrash, 1, None, etag, None).await.unwrap();
        db.set_task(&trash, TaskStatus::Blocked, 0, Some(("BLOCKED_SERVER_CAPABILITY", "旧版本的远端移动阻止记录"))).await.unwrap();
        let (upload, _) = db.prepare_task(root, path, &SyncAction::UploadNew, 1, Some("hash"), None, None).await.unwrap();
        db.set_task(&upload, TaskStatus::Blocked, 0, Some(("BLOCKED_SERVER_CAPABILITY", "安全新建未验证"))).await.unwrap();

        db.set_setting("ignoreRemoteDeleteWarnings", "true").await.unwrap();
        assert_eq!(db.tasks(20).await.unwrap().into_iter().map(|task| task.id).collect::<Vec<_>>(), vec![upload.clone()]);
        db.set_setting("ignoreRemoteDeleteWarnings", "false").await.unwrap();
        assert_eq!(db.tasks(20).await.unwrap().len(), 2);
        assert!(db.remote_trash_task(&upload).await.is_err());
        let (root, path) = db.remote_trash_task(&trash).await.unwrap();
        db.acknowledge_remote_trash(&root, &path).await.unwrap();
        assert_eq!(db.deferred_task_status(&trash).await.unwrap(), None);
        assert_eq!(db.tasks(20).await.unwrap().into_iter().map(|task| task.id).collect::<Vec<_>>(), vec![upload]);
        assert!(!db.prepare_task(&root, &path, &SyncAction::Blocked, 1, None, None, None).await.unwrap().1);
        assert!(db.prepare_task(&root, &path, &SyncAction::MoveRemoteToTrash, 1, None, etag, None).await.unwrap().1);
    }
}

impl Database {
    pub async fn remote_trash_task(&self, id: &str) -> AppResult<(String, String)> {
        let sql = format!("SELECT root_id,relative_path FROM sync_tasks WHERE id=? AND {REMOTE_TRASH_BLOCK}");
        sqlx::query_as(&sql)
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::new("TASK_NOT_FOUND", "远端保留记录已处理或已发生变化"))
    }

    pub async fn acknowledge_remote_trash(&self, root_id: &str, path: &str) -> AppResult<()> {
        let sql = format!("UPDATE sync_tasks SET last_error_code='REMOTE_TRASH_ACKNOWLEDGED',updated_at=?
            WHERE root_id=? AND relative_path=? AND {REMOTE_TRASH_BLOCK}");
        sqlx::query(&sql).bind(unix_ms()).bind(root_id).bind(path).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn prepare_task(
        &self,
        root_id: &str,
        path: &str,
        action: &SyncAction,
        total: u64,
        expected_hash: Option<&str>,
        etag: Option<&str>,
        remote_hash: Option<&str>,
    ) -> AppResult<(String, bool)> {
        // A historical execution-time block can become a planning-time block.
        // A blocked plan with no local hash is the remote-only deletion case.
        if *action == SyncAction::Blocked && expected_hash.is_none() {
            let acknowledged = sqlx::query_scalar::<_, String>(
                "SELECT id FROM sync_tasks WHERE root_id=? AND relative_path=?
                 AND last_error_code='REMOTE_TRASH_ACKNOWLEDGED' LIMIT 1",
            )
            .bind(root_id).bind(path).fetch_optional(&self.pool).await?;
            if let Some(id) = acknowledged {
                return Ok((id, false));
            }
        }
        let pending=sqlx::query("SELECT id,status,next_retry_at FROM sync_tasks WHERE root_id=? AND relative_path=? AND status IN ('PENDING','RETRY_WAIT') ORDER BY created_at DESC LIMIT 1")
            .bind(root_id).bind(path).fetch_optional(&self.pool).await?;
        if let Some(row) = pending {
            let id: String = row.get("id");
            let status: String = row.get("status");
            let next_retry: Option<i64> = row.get("next_retry_at");
            if status == "RETRY_WAIT" && next_retry.is_some_and(|value| value > unix_ms()) {
                return Ok((id, false));
            }
            sqlx::query("UPDATE sync_tasks SET operation=?,status='PENDING',expected_local_hash=?,expected_remote_etag=?,expected_remote_hash=?,bytes_total=?,last_error_code=NULL,last_error_message=NULL,next_retry_at=NULL,updated_at=? WHERE id=?")
                .bind(action.as_db()).bind(expected_hash).bind(etag).bind(remote_hash).bind(total as i64).bind(unix_ms()).bind(&id).execute(&self.pool).await?;
            return Ok((id, true));
        }
        let terminal=sqlx::query("SELECT id FROM sync_tasks WHERE root_id=? AND relative_path=? AND operation=? AND expected_local_hash IS ? AND expected_remote_etag IS ? AND expected_remote_hash IS ? AND status IN ('FAILED','BLOCKED') AND (operation='BLOCKED' OR last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED') ORDER BY created_at DESC LIMIT 1")
            .bind(root_id).bind(path).bind(action.as_db()).bind(expected_hash).bind(etag).bind(remote_hash).fetch_optional(&self.pool).await?;
        if let Some(row) = terminal {
            return Ok((row.get("id"), false));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = unix_ms();
        sqlx::query("INSERT INTO sync_tasks(id,root_id,relative_path,operation,status,priority,expected_local_hash,expected_remote_etag,expected_remote_hash,idempotency_key,bytes_total,created_at,updated_at) VALUES(?,?,?,?,'PENDING',100,?,?,?,?,?,?,?)")
            .bind(&id).bind(root_id).bind(path).bind(action.as_db()).bind(expected_hash).bind(etag).bind(remote_hash).bind(uuid::Uuid::new_v4().to_string()).bind(total as i64).bind(now).bind(now).execute(&self.pool).await?;
        Ok((id, true))
    }

    pub async fn set_task(
        &self,
        id: &str,
        status: TaskStatus,
        transferred: u64,
        error: Option<(&str, &str)>,
    ) -> AppResult<()> {
        let now = unix_ms();
        let (code, message) = error
            .map(|(c, m)| (Some(c), Some(m)))
            .unwrap_or((None, None));
        sqlx::query("UPDATE sync_tasks SET status=?,bytes_transferred=?,attempts=attempts+CASE WHEN ?='RUNNING' THEN 1 ELSE 0 END,last_error_code=?,last_error_message=?,next_retry_at=CASE WHEN ?='RETRY_WAIT' THEN ?+MIN(300000,2000*(1 << MIN(MAX(attempts-1,0),8))) ELSE NULL END,updated_at=?,completed_at=CASE WHEN ? IN ('SUCCEEDED','FAILED','BLOCKED','CANCELLED') THEN ? ELSE NULL END WHERE id=?")
            .bind(status.as_db()).bind(transferred as i64).bind(status.as_db()).bind(code).bind(message).bind(status.as_db()).bind(now).bind(now).bind(status.as_db()).bind(now).bind(id).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn tasks(&self, limit: u32) -> AppResult<Vec<TaskDto>> {
        let hide_remote_trash = self.setting("ignoreRemoteDeleteWarnings").await?.as_deref() == Some("true");
        let sql = format!("SELECT * FROM sync_tasks WHERE status NOT IN ('SUCCEEDED','CANCELLED')
            AND last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED'
            AND (? = 0 OR NOT COALESCE(({REMOTE_TRASH_BLOCK}), 0))
            ORDER BY CASE status WHEN 'RUNNING' THEN 0 WHEN 'PENDING' THEN 1 WHEN 'RETRY_WAIT' THEN 2 ELSE 3 END,created_at DESC LIMIT ?");
        let rows = sqlx::query(&sql).bind(hide_remote_trash).bind(limit.clamp(1,500) as i64).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| TaskDto {
                id: r.get("id"),
                root_id: r.get("root_id"),
                path: r.get("relative_path"),
                action: SyncAction::from_db(&r.get::<String, _>("operation")),
                status: TaskStatus::from_db(&r.get::<String, _>("status")),
                bytes_transferred: r.get::<i64, _>("bytes_transferred").max(0) as u64,
                total_bytes: r.get::<i64, _>("bytes_total").max(0) as u64,
                error: r.get("last_error_message"),
                error_code: r.get("last_error_code"),
                retries: r.get::<i64, _>("attempts").max(0) as u32,
                created_at: r.get("created_at"),
                updated_at: r.get("updated_at"),
            })
            .collect())
    }

    pub async fn cancel_generated_conflict_copy_tasks(&self, root_id: &str) -> AppResult<u64> {
        let rows = sqlx::query(
            "SELECT id,relative_path FROM sync_tasks WHERE root_id=? AND status IN ('PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED')",
        )
        .bind(root_id)
        .fetch_all(&self.pool)
        .await?;
        let now = unix_ms();
        let mut cancelled = 0;
        for row in rows {
            let relative_path: String = row.get("relative_path");
            if !is_generated_conflict_copy(&relative_path) {
                continue;
            }
            let id: String = row.get("id");
            let result = sqlx::query(
                "UPDATE sync_tasks SET status='CANCELLED',last_error_code='CONFLICT_COPY_IGNORED',last_error_message='自动生成的冲突副本已排除本地同步；远端副本保留。',next_retry_at=NULL,updated_at=?,completed_at=? WHERE id=? AND root_id=? AND status IN ('PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED')",
            )
            .bind(now)
            .bind(now)
            .bind(id)
            .bind(root_id)
            .execute(&self.pool)
            .await?;
            cancelled += result.rows_affected();
        }
        Ok(cancelled)
    }

    pub async fn cancel_tasks_for_paths(
        &self,
        root_id: &str,
        paths: &HashSet<String>,
        error_code: &str,
        error_message: &str,
    ) -> AppResult<u64> {
        if paths.is_empty() {
            return Ok(0);
        }
        let rows = sqlx::query(
            "SELECT id,relative_path FROM sync_tasks WHERE root_id=? AND status IN ('PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED')",
        )
        .bind(root_id)
        .fetch_all(&self.pool)
        .await?;
        let now = unix_ms();
        let mut cancelled = 0;
        for row in rows {
            let relative_path: String = row.get("relative_path");
            if !paths.contains(&crate::security::path_key(&relative_path)) {
                continue;
            }
            let id: String = row.get("id");
            let result = sqlx::query(
                "UPDATE sync_tasks SET status='CANCELLED',last_error_code=?,last_error_message=?,next_retry_at=NULL,updated_at=?,completed_at=? WHERE id=? AND root_id=? AND status IN ('PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED')",
            )
            .bind(error_code)
            .bind(error_message)
            .bind(now)
            .bind(now)
            .bind(id)
            .bind(root_id)
            .execute(&self.pool)
            .await?;
            cancelled += result.rows_affected();
        }
        Ok(cancelled)
    }

    pub async fn retry_task(&self, task_id: &str) -> AppResult<String> {
        let row = sqlx::query("SELECT root_id,status FROM sync_tasks WHERE id=?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::new("TASK_NOT_FOUND", "同步任务不存在"))?;
        let status: String = row.get("status");
        if !matches!(status.as_str(), "FAILED" | "BLOCKED" | "RETRY_WAIT") {
            return Err(AppError::new("TASK_NOT_RETRYABLE", "此任务当前不能重试"));
        }
        sqlx::query("UPDATE sync_tasks SET status='PENDING',next_retry_at=NULL,last_error_code=NULL,last_error_message=NULL,updated_at=? WHERE id=?").bind(unix_ms()).bind(task_id).execute(&self.pool).await?;
        Ok(row.get("root_id"))
    }

    pub async fn has_due_retry(&self, root_id: &str) -> AppResult<bool> {
        let now = unix_ms();
        let count:i64=sqlx::query("SELECT COUNT(*) AS n FROM sync_tasks WHERE root_id=? AND status='RETRY_WAIT' AND COALESCE(next_retry_at,0)<=?")
            .bind(root_id).bind(now).fetch_one(&self.pool).await?.get("n");
        Ok(count > 0)
    }

    pub async fn task_attempts(&self, task_id: &str) -> AppResult<u32> {
        let row = sqlx::query("SELECT attempts FROM sync_tasks WHERE id=?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::new("TASK_NOT_FOUND", "同步任务不存在"))?;
        Ok(row.get::<i64, _>("attempts").max(0) as u32)
    }

    pub async fn deferred_task_status(&self, task_id: &str) -> AppResult<Option<TaskStatus>> {
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM sync_tasks WHERE id=? AND last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED'",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(status.as_deref().map(TaskStatus::from_db))
    }

    pub async fn task_status(&self, task_id: &str) -> AppResult<TaskStatus> {
        let status: String = sqlx::query_scalar("SELECT status FROM sync_tasks WHERE id=?")
            .bind(task_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::new("TASK_NOT_FOUND", "同步任务不存在"))?;
        Ok(TaskStatus::from_db(&status))
    }

    pub async fn paths_needing_reconciliation(&self, root_id: &str) -> AppResult<HashSet<String>> {
        let paths: Vec<String> = sqlx::query_scalar(
            "SELECT relative_path FROM sync_tasks WHERE root_id=? AND status IN ('PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED')
             UNION SELECT relative_path FROM sync_conflicts WHERE root_id=? AND status='UNRESOLVED'",
        )
        .bind(root_id)
        .bind(root_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(paths.iter().map(|path| path_key(path)).collect())
    }

    pub async fn reconcile_tasks_for_path(
        &self,
        root_id: &str,
        path: &str,
        succeeded: bool,
    ) -> AppResult<()> {
        let status = if succeeded { "SUCCEEDED" } else { "CANCELLED" };
        let eligible = if succeeded {
            "'PENDING','RETRY_WAIT','RUNNING','FAILED','BLOCKED'"
        } else {
            "'PENDING','RETRY_WAIT'"
        };
        let query=format!("UPDATE sync_tasks SET status=?,last_error_code=CASE WHEN ?='CANCELLED' THEN 'PLAN_SUPERSEDED' ELSE NULL END,last_error_message=CASE WHEN ?='CANCELLED' THEN '两端状态已变化；任务经重新规划后不再执行' ELSE NULL END,next_retry_at=NULL,updated_at=?,completed_at=? WHERE root_id=? AND relative_path=? AND status IN ({eligible})");
        sqlx::query(&query)
            .bind(status)
            .bind(status)
            .bind(status)
            .bind(unix_ms())
            .bind(unix_ms())
            .bind(root_id)
            .bind(path)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}
