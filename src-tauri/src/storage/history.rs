use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn history_filters_before_paging_and_uses_a_stable_cursor() {
        let pool = SqlitePoolOptions::new().max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let db = Database { pool, path: PathBuf::new() };
        let plan = sqlx::query("EXPLAIN QUERY PLAN SELECT h.id FROM sync_history h JOIN sync_roots r ON r.id=h.root_id ORDER BY h.created_at DESC,h.id DESC LIMIT 100")
            .fetch_all(&db.pool).await.unwrap();
        assert!(plan.iter().any(|row| row.get::<String, _>("detail").contains("idx_sync_history_time")));
        for id in ["r1", "r2"] {
            sqlx::query("INSERT INTO sync_roots(id,remote_project_id,account_id,name,local_path,remote_path,created_at,updated_at) VALUES (?,'remote','account',?,'C:/tmp',?,1,1)")
                .bind(id).bind(id).bind(format!("/{id}")).execute(&db.pool).await.unwrap();
        }
        for index in 0..7 {
            sqlx::query("INSERT INTO sync_history(root_id,relative_path,operation,result,created_at) VALUES ('r1',?,'DOWNLOAD_NEW','FAILED',100)")
                .bind(format!("文档-{index}.md")).execute(&db.pool).await.unwrap();
        }
        sqlx::query("INSERT INTO sync_history(root_id,relative_path,operation,result,created_at) VALUES ('r2','文档-other.md','DOWNLOAD_NEW','FAILED',100)")
            .execute(&db.pool).await.unwrap();
        let first = db.history("文档", Some("r1"), 3, 0, Some("DOWNLOAD_NEW"), Some("FAILED"), None).await.unwrap();
        assert_eq!(first.len(), 3);
        let cursor = first.last().unwrap();
        let before = Some((cursor.timestamp, cursor.id.parse().unwrap()));
        sqlx::query("INSERT INTO sync_history(root_id,relative_path,operation,result,created_at) VALUES ('r1','new.md','DOWNLOAD_NEW','FAILED',200)")
            .execute(&db.pool).await.unwrap();
        let second = db.history("文档", Some("r1"), 3, 0, Some("DOWNLOAD_NEW"), Some("FAILED"), before).await.unwrap();
        assert_eq!(second.len(), 3);
        assert!(second.iter().all(|entry| !first.iter().any(|old| old.id == entry.id)));
        assert!(db.history("文档", Some("r1"), 20, 0, Some("UPLOAD_NEW"), None, None).await.unwrap().is_empty());
        assert!(db.history("文档", Some("r1"), 20, 0, None, Some("SUCCESS"), None).await.unwrap().is_empty());
        db.add_tombstone("r1", "文档.md", "LOCAL", Some("hash"), None, Some("LOCAL_TRASHED"), Some("C:/trash/文档.md")).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT trash_path FROM sync_tombstones WHERE root_id='r1'").fetch_one(&db.pool).await.unwrap(), "C:/trash/文档.md");
    }
}

impl Database {
    pub async fn add_history(&self, entry: HistoryEntry<'_>) -> AppResult<i64> {
        let (code, message) = entry
            .error
            .map(|(c, m)| (Some(c), Some(m)))
            .unwrap_or((None, None));
        let result=sqlx::query("INSERT INTO sync_history(root_id,task_id,relative_path,operation,direction,result,file_size,duration_ms,error_code,error_message,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
            .bind(entry.root_id).bind(entry.task_id).bind(entry.path).bind(entry.action.as_db()).bind(match entry.action { SyncAction::UploadNew|SyncAction::UploadUpdate => "UPLOAD", SyncAction::DownloadNew|SyncAction::DownloadUpdate => "DOWNLOAD", _ => "LOCAL" }).bind(entry.status).bind(entry.bytes as i64).bind(entry.duration_ms as i64).bind(code).bind(message).bind(unix_ms()).execute(&self.pool).await?;
        Ok(result.last_insert_rowid())
    }

    pub async fn add_tombstone(
        &self,
        root_id: &str,
        path: &str,
        side: &str,
        previous_hash: Option<&str>,
        counterpart_hash: Option<&str>,
        status: Option<&str>,
        trash_path: Option<&str>,
    ) -> AppResult<()> {
        sqlx::query("INSERT INTO sync_tombstones(root_id,relative_path,side,previous_hash,observed_counterpart_hash,device_id,trash_path,status,created_at,completed_at) VALUES(?,?,?,?,?,?,?,?,?,?)")
            .bind(root_id).bind(path).bind(side).bind(previous_hash).bind(counterpart_hash).bind(self.device_id().await?).bind(trash_path).bind(status.unwrap_or("COMPLETED")).bind(unix_ms()).bind(unix_ms()).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn history(
        &self,
        keyword: &str,
        root_id: Option<&str>,
        limit: u32,
        offset: u32,
        action: Option<&str>,
        status: Option<&str>,
        before: Option<(i64, i64)>,
    ) -> AppResult<Vec<HistoryItemDto>> {
        let like = format!("%{}%", keyword.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
        let (before_time, before_id) = before.map(|(time, id)| (Some(time), Some(id))).unwrap_or((None, None));
        let rows = sqlx::query("SELECT h.*,r.name AS project_name FROM sync_history h JOIN sync_roots r ON r.id=h.root_id WHERE (?='' OR h.relative_path LIKE ? ESCAPE '\\' OR r.name LIKE ? ESCAPE '\\') AND (? IS NULL OR h.root_id=?) AND (? IS NULL OR h.operation=?) AND (? IS NULL OR h.result=?) AND (? IS NULL OR h.created_at < ? OR (h.created_at = ? AND h.id < ?)) ORDER BY h.created_at DESC,h.id DESC LIMIT ? OFFSET ?")
            .bind(keyword).bind(&like).bind(&like).bind(root_id).bind(root_id)
            .bind(action).bind(action).bind(status).bind(status)
            .bind(before_time).bind(before_time).bind(before_time).bind(before_id)
            .bind(limit.clamp(1,500) as i64).bind(offset as i64).fetch_all(&self.pool).await?;
        Ok(rows
            .iter()
            .map(|r| HistoryItemDto {
                id: r.get::<i64, _>("id").to_string(),
                root_id: r.get("root_id"),
                project_name: r.get("project_name"),
                relative_path: r
                    .get::<Option<String>, _>("relative_path")
                    .unwrap_or_default(),
                action: SyncAction::from_db(&r.get::<String, _>("operation")),
                status: r.get("result"),
                bytes: r.get::<i64, _>("file_size").max(0) as u64,
                timestamp: r.get("created_at"),
                error_code: r.get("error_code"),
                error_message: r.get("error_message"),
            })
            .collect())
    }
}
