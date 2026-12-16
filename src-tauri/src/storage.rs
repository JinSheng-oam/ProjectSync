mod accounts;
mod roots;
mod baselines;
mod tasks;
mod history;
mod conflicts;
mod migrations;
mod maintenance;

use migrations::reconcile_migration_line_endings;

use crate::{domain::*, filesystem::is_generated_conflict_copy, security::{path_key, unix_ms}};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    Row, SqlitePool,
};
use std::{
    borrow::Cow,
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub struct Database {
    pub pool: SqlitePool,
    path: PathBuf,
}

impl Database {
    pub async fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        let migrator = sqlx::migrate!("./migrations");
        let has_migration_table: bool = sqlx::query_scalar::<_, i32>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
        )
        .fetch_one(&pool)
        .await
        .map(|count| count > 0)?;

        if has_migration_table {
            reconcile_migration_line_endings(&pool, &migrator).await?;
        }

        // SQLite only changes foreign_keys outside a transaction. Migration 5
        // rebuilds the parent table while retaining every dependent row.
        let mut migration_conn = pool.acquire().await?;
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *migration_conn)
            .await?;
        let migration_result = migrator.run(&mut *migration_conn).await;
        let restore_result = sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *migration_conn)
            .await;
        restore_result?;
        migration_result
            .map_err(|e| AppError::new("DATABASE_MIGRATION_FAILED", e.to_string()))?;
        drop(migration_conn);
        let db = Self {
            pool,
            path: path.to_path_buf(),
        };
        db.reconcile_file_path_keys().await?;
        db.reconcile_conflict_path_keys().await?;
        db.ensure_identity().await?;
        Ok(db)
    }

    pub async fn backup_to(&self, destination: &Path) -> AppResult<u64> {
        let parent = destination
            .parent()
            .ok_or_else(|| AppError::new("BACKUP_PATH_INVALID", "数据库备份路径无效"))?;
        tokio::fs::create_dir_all(parent).await?;
        let parent = tokio::fs::canonicalize(parent).await?;
        let filename = destination
            .file_name()
            .ok_or_else(|| AppError::new("BACKUP_PATH_INVALID", "数据库备份文件名无效"))?;
        let destination = parent.join(filename);
        let active = tokio::fs::canonicalize(&self.path).await?;
        if destination == active {
            return Err(AppError::new(
                "BACKUP_PATH_INVALID",
                "不能将数据库备份覆盖当前运行数据库",
            ));
        }
        if tokio::fs::try_exists(&destination).await? {
            return Err(AppError::new(
                "BACKUP_TARGET_EXISTS",
                "备份目标已存在；请选择新文件名",
            ));
        }
        let target = destination.to_string_lossy().into_owned();
        if let Err(error) = sqlx::query("VACUUM INTO ?")
            .bind(&target)
            .execute(&self.pool)
            .await
        {
            let _ = tokio::fs::remove_file(&destination).await;
            return Err(AppError::new("DATABASE_BACKUP_FAILED", error.to_string()));
        }
        let file = tokio::fs::OpenOptions::new()
            .read(true)
            .open(&destination)
            .await?;
        file.sync_all().await?;
        Ok(file.metadata().await?.len())
    }

    async fn ensure_identity(&self) -> AppResult<()> {
        if self.setting("device_id").await?.is_none() {
            self.set_setting("device_id", &uuid::Uuid::new_v4().to_string())
                .await?;
        }
        let device_name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "ProjectSync Device".to_owned());
        if self.setting("device_name").await?.is_none() {
            self.set_setting("device_name", &device_name).await?;
        }
        Ok(())
    }

    pub async fn setting(&self, key: &str) -> AppResult<Option<String>> {
        Ok(sqlx::query("SELECT value FROM app_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| r.get("value")))
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> AppResult<()> {
        sqlx::query("INSERT INTO app_settings(key,value,updated_at) VALUES(?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at")
            .bind(key).bind(value).bind(unix_ms()).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn device_id(&self) -> AppResult<String> {
        Ok(self
            .setting("device_id")
            .await?
            .unwrap_or_else(|| "unknown-device".to_owned()))
    }
    pub async fn device_name(&self) -> AppResult<String> {
        Ok(self
            .setting("device_name")
            .await?
            .unwrap_or_else(|| "ProjectSync Device".to_owned()))
    }

    pub async fn status(&self, root_id: &str) -> AppResult<SyncStatusDto> {
        let root = self.root(root_id).await?;
        let pending:i64=sqlx::query("SELECT COUNT(*) AS n FROM sync_tasks WHERE root_id=? AND status IN ('PENDING','RUNNING','RETRY_WAIT')").bind(root_id).fetch_one(&self.pool).await?.get("n");
        let conflicts: i64 = sqlx::query(
            "SELECT COUNT(*) AS n FROM sync_conflicts WHERE root_id=? AND status='UNRESOLVED'",
        )
        .bind(root_id)
        .fetch_one(&self.pool)
        .await?
        .get("n");
        Ok(SyncStatusDto {
            root_id: root_id.to_owned(),
            status: root.status,
            pending_tasks: pending.max(0) as u64,
            unresolved_conflicts: conflicts.max(0) as u64,
            last_sync_at: root.last_sync_at,
        })
    }

    /// 记录本次同步的结果；status 不是 ERROR 时清空上一次失败原因。
    pub async fn finish_sync(
        &self,
        root_id: &str,
        status: &str,
        error: Option<(&str, &str)>,
    ) -> AppResult<()> {
        let now = unix_ms();
        let (code, message) = match error {
            Some((code, message)) => (Some(code), Some(message)),
            None => (None, None),
        };
        sqlx::query("UPDATE sync_roots SET sync_status=?,last_sync_at=?,updated_at=?,last_error_code=?,last_error_message=?,last_error_at=? WHERE id=?")
            .bind(status)
            .bind(now)
            .bind(now)
            .bind(code)
            .bind(message)
            .bind(code.map(|_| now))
            .bind(root_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 取该项目最近一条仍未解决的失败/阻止任务的错误，用于说明同步异常的原因。
    pub async fn root_failure_reason(&self, root_id: &str) -> AppResult<Option<(String, String)>> {
        let row = sqlx::query(
            "SELECT last_error_code,last_error_message FROM sync_tasks WHERE root_id=? AND status IN ('FAILED','BLOCKED','RETRY_WAIT') AND last_error_code IS NOT 'REMOTE_TRASH_ACKNOWLEDGED' AND (last_error_code IS NOT NULL OR last_error_message IS NOT NULL) ORDER BY updated_at DESC LIMIT 1",
        )
        .bind(root_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| {
            (
                row.get::<Option<String>, _>("last_error_code")
                    .unwrap_or_else(|| "SYNC_FAILED".to_owned()),
                row.get::<Option<String>, _>("last_error_message")
                    .unwrap_or_else(|| "同步未能完成，请在同步历史中查看详情".to_owned()),
            )
        }))
    }

    pub async fn recover_interrupted(&self) -> AppResult<()> {
        let now = unix_ms();
        sqlx::query("UPDATE sync_tasks SET status='RETRY_WAIT',next_retry_at=?,last_error_code='PROCESS_RESTARTED',last_error_message='任务将在重新扫描并核对两端状态后恢复',updated_at=? WHERE status='RUNNING'")
            .bind(now).bind(now).execute(&self.pool).await?;
        sqlx::query("UPDATE sync_roots SET sync_status=CASE WHEN enabled=0 THEN 'DISABLED' WHEN sync_status='PAUSED' THEN 'PAUSED' ELSE 'IDLE' END,updated_at=? WHERE deleted_at IS NULL")
            .bind(now).execute(&self.pool).await?;
        Ok(())
    }


}

#[cfg(test)]
mod root_error_tests {
    use super::*;

    async fn memory_db() -> Database {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().in_memory(true).foreign_keys(false))
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        Database { pool, path: PathBuf::new() }
    }

    #[tokio::test]
    async fn failed_sync_reason_is_saved_and_cleared_after_recovery() {
        let db = memory_db().await;
        sqlx::query("INSERT INTO sync_roots(id,remote_project_id,account_id,name,local_path,remote_path,created_at,updated_at) VALUES ('root','p','a','n','C:/p','/p',1,1)")
            .execute(&db.pool)
            .await
            .unwrap();
        db.finish_sync("root", "ERROR", Some(("DAV_CONNECTION_FAILED", "无法连接 WebDAV 服务")))
            .await
            .unwrap();
        let root = db.roots().await.unwrap().remove(0);
        assert_eq!(root.status, "ERROR");
        assert_eq!(root.last_error_code.as_deref(), Some("DAV_CONNECTION_FAILED"));
        assert_eq!(root.last_error_message.as_deref(), Some("无法连接 WebDAV 服务"));
        assert!(root.last_error_at.is_some());

        db.finish_sync("root", "IDLE", None).await.unwrap();
        let root = db.roots().await.unwrap().remove(0);
        assert_eq!(root.status, "IDLE");
        assert!(root.last_error_code.is_none());
        assert!(root.last_error_message.is_none());
        assert!(root.last_error_at.is_none());
    }

    #[tokio::test]
    async fn root_failure_reason_uses_latest_unresolved_task_error() {
        let db = memory_db().await;
        let action = SyncAction::UploadNew;
        let (id, _) = db.prepare_task("root", "notes.md", &action, 4, Some("hash"), None, None).await.unwrap();
        db.set_task(&id, TaskStatus::Failed, 0, Some(("DAV_AUTH_FAILED", "WebDAV 登录失败")))
            .await
            .unwrap();
        assert_eq!(
            db.root_failure_reason("root").await.unwrap(),
            Some(("DAV_AUTH_FAILED".to_owned(), "WebDAV 登录失败".to_owned()))
        );
        db.set_task(&id, TaskStatus::Pending, 0, None).await.unwrap();
        assert_eq!(db.root_failure_reason("root").await.unwrap(), None);
    }
}
