use super::*;

const DAY_MS: i64 = 86_400_000;

fn validate_cutoff(before: i64) -> AppResult<()> {
    if before < 0 || before > unix_ms().saturating_sub(30 * DAY_MS) {
        return Err(AppError::new("CLEANUP_RANGE_INVALID", "只能清理至少 30 天前的已完成记录"));
    }
    Ok(())
}

impl Database {
    pub async fn backup_references(&self) -> AppResult<Vec<String>> {
        Ok(sqlx::query_scalar("SELECT trash_path FROM sync_tombstones WHERE trash_path IS NOT NULL")
            .fetch_all(&self.pool).await?)
    }

    pub async fn backup_root_names(&self) -> AppResult<std::collections::HashMap<String, (String, bool)>> {
        let rows = sqlx::query("SELECT id,name,deleted_at FROM sync_roots").fetch_all(&self.pool).await?;
        Ok(rows.into_iter().map(|row| (
            row.get("id"), (row.get("name"), row.get::<Option<i64>, _>("deleted_at").is_some())
        )).collect())
    }

    pub async fn preview_history_cleanup(&self, days: u32) -> AppResult<HistoryCleanupDto> {
        if !(30..=3650).contains(&days) {
            return Err(AppError::new("CLEANUP_RANGE_INVALID", "请选择 30 天到 10 年的保留时间"));
        }
        let before = unix_ms().saturating_sub(i64::from(days) * DAY_MS);
        let mut tx = self.pool.begin().await?;
        let history: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_history WHERE result='SUCCESS' AND created_at<=?")
            .bind(before).fetch_one(&mut *tx).await?;
        let tasks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_tasks WHERE status IN ('SUCCEEDED','CANCELLED') AND completed_at IS NOT NULL AND completed_at<=? AND last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED'")
            .bind(before).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(HistoryCleanupDto { before, history: history.max(0) as u64, tasks: tasks.max(0) as u64 })
    }

    pub async fn clean_history_records(&self, before: i64, history: bool, tasks: bool) -> AppResult<HistoryCleanupDto> {
        validate_cutoff(before)?;
        if !history && !tasks {
            return Err(AppError::new("CLEANUP_SELECTION_INVALID", "请选择要清理的记录"));
        }
        let mut tx = self.pool.begin().await?;
        let history = if history {
            sqlx::query("DELETE FROM sync_history WHERE result='SUCCESS' AND created_at<=?")
                .bind(before).execute(&mut *tx).await?.rows_affected()
        } else { 0 };
        let tasks = if tasks {
            sqlx::query("DELETE FROM sync_tasks WHERE status IN ('SUCCEEDED','CANCELLED') AND completed_at IS NOT NULL AND completed_at<=? AND last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED'")
                .bind(before).execute(&mut *tx).await?.rows_affected()
        } else { 0 };
        tx.commit().await?;
        Ok(HistoryCleanupDto { before, history, tasks })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cleanup_keeps_active_failures_acknowledgements_and_recovery_metadata() {
        let pool = SqlitePoolOptions::new().max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        for (id, status, code) in [
            ("success", "SUCCEEDED", None), ("cancelled", "CANCELLED", None),
            ("ack", "CANCELLED", Some("REMOTE_TRASH_ACKNOWLEDGED")),
            ("pending", "PENDING", None), ("running", "RUNNING", None),
            ("retry", "RETRY_WAIT", None), ("failed", "FAILED", None), ("blocked", "BLOCKED", None),
        ] {
            sqlx::query("INSERT INTO sync_tasks(id,root_id,relative_path,operation,status,idempotency_key,last_error_code,created_at,updated_at,completed_at) VALUES(?,'r',?,'DOWNLOAD_NEW',?,?,?,1,1,1)")
                .bind(id).bind(id).bind(status).bind(id).bind(code).execute(&db.pool).await.unwrap();
        }
        for status in ["SUCCESS", "FAILED", "BLOCKED"] {
            sqlx::query("INSERT INTO sync_history(root_id,operation,result,created_at) VALUES('r','DOWNLOAD_NEW',?,1)")
                .bind(status).execute(&db.pool).await.unwrap();
        }
        sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,created_at,updated_at) VALUES('r','a','a',1,1)")
            .execute(&db.pool).await.unwrap();
        sqlx::query("INSERT INTO sync_tombstones(root_id,relative_path,side,device_id,trash_path,created_at) VALUES('r','a','LOCAL','device','backup',1)")
            .execute(&db.pool).await.unwrap();
        let preview = db.preview_history_cleanup(30).await.unwrap();
        assert_eq!((preview.history, preview.tasks), (1, 2));
        let removed = db.clean_history_records(preview.before, true, true).await.unwrap();
        assert_eq!((removed.history, removed.tasks), (1, 2));
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_tasks").fetch_one(&db.pool).await.unwrap(), 6);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_history").fetch_one(&db.pool).await.unwrap(), 2);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_files").fetch_one(&db.pool).await.unwrap(), 1);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_tombstones").fetch_one(&db.pool).await.unwrap(), 1);
        assert_eq!(db.clean_history_records(unix_ms(), true, false).await.unwrap_err().code, "CLEANUP_RANGE_INVALID");
    }
}
