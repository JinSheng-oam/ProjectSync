use super::*;

pub(super) async fn reconcile_migration_line_endings(
    pool: &SqlitePool,
    migrator: &sqlx::migrate::Migrator,
) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    for migration in migrator.iter() {
        let Some(row) = sqlx::query(
            "SELECT checksum FROM _sqlx_migrations WHERE version = ? AND success = 1",
        )
        .bind(migration.version)
        .fetch_optional(&mut *tx)
        .await?
        else {
            continue;
        };
        let applied_checksum: Vec<u8> = row.try_get("checksum")?;
        if applied_checksum.as_slice() == migration.checksum.as_ref() {
            continue;
        }

        let normalized_sql = migration.sql.replace("\r\n", "\n");
        if !matches_line_ending_variant(migration, &normalized_sql, &applied_checksum) {
            return Err(AppError::new(
                "DATABASE_MIGRATION_FAILED",
                format!(
                    "迁移 {} 的校验和与当前内容不一致，且无法解释为换行符差异；为保护数据库，已停止启动。",
                    migration.version
                ),
            ));
        }

        let updated = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND success = 1 AND checksum = ?",
        )
        .bind(&migration.checksum[..])
        .bind(migration.version)
        .bind(&applied_checksum)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(AppError::retryable(
                "DATABASE_MIGRATION_FAILED",
                format!("迁移 {} 的校验和记录发生并发变化，请重启后重试。", migration.version),
            ));
        }
    }
    tx.commit().await?;
    Ok(())
}

fn matches_line_ending_variant(
    migration: &sqlx::migrate::Migration,
    normalized_sql: &str,
    applied_checksum: &[u8],
) -> bool {
    let lf_checksum = checksum_for_migration_sql(migration, normalized_sql.to_string());
    if applied_checksum == lf_checksum.as_slice() {
        return true;
    }
    let crlf_checksum = checksum_for_migration_sql(migration, normalized_sql.replace('\n', "\r\n"));
    if applied_checksum == crlf_checksum.as_slice() {
        return true;
    }

    // Earlier Windows checkouts could embed mixed LF/CRLF in small migration files.
    let newline_count = normalized_sql.bytes().filter(|&b| b == b'\n').count();
    if newline_count == 0 || newline_count > 8 {
        return false;
    }

    let segments: Vec<&str> = normalized_sql.split('\n').collect();
    let total_variants = 1usize << newline_count;
    for mask in 1..total_variants - 1 {
        let mut candidate = String::with_capacity(normalized_sql.len() + newline_count);
        for (idx, segment) in segments.iter().enumerate() {
            candidate.push_str(segment);
            if idx < newline_count {
                if (mask & (1 << idx)) != 0 {
                    candidate.push_str("\r\n");
                } else {
                    candidate.push('\n');
                }
            }
        }
        if checksum_for_migration_sql(migration, candidate).as_slice() == applied_checksum {
            return true;
        }
    }
    false
}

fn checksum_for_migration_sql(migration: &sqlx::migrate::Migration, sql: String) -> Vec<u8> {
    sqlx::migrate::Migration::new(
        migration.version,
        migration.description.clone(),
        migration.migration_type.clone(),
        Cow::Owned(sql),
        migration.no_tx,
    )
    .checksum
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn upgrade_preserves_project_history_and_allows_rebinding_and_account_deletion() {
        let dir = std::env::temp_dir().join(format!("projectsync-migration-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let path = dir.join("data.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&path).create_if_missing(true).foreign_keys(true))
            .await.unwrap();
        let all = sqlx::migrate!("./migrations");
        let old = sqlx::migrate::Migrator {
            migrations: Cow::Owned(all.iter().filter(|m| m.version <= 4).cloned().collect()),
            ..sqlx::migrate::Migrator::DEFAULT
        };
        old.run(&pool).await.unwrap();
        sqlx::query("INSERT INTO webdav_accounts(id,name,base_url,username,credential_ref,created_at,updated_at) VALUES ('a','node','https://example.test','u','secret-ref',1,1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sync_roots(id,remote_project_id,account_id,name,local_path,remote_path,created_at,updated_at) VALUES ('old','shared','a','project','C:/project','/projects/project',1,1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sync_rules(root_id,rule_type,pattern,created_at) VALUES ('old','INCLUDE','*.md',1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sync_history(root_id,operation,result,created_at) VALUES ('old','UPLOAD_NEW','SUCCESS',1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sync_files(root_id,relative_path,path_key,local_size,remote_size,created_at,updated_at) VALUES ('old','ΟΣ.md','ος.md',19,23,1,1)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO sync_conflicts(id,root_id,relative_path,conflict_type,local_hash,remote_hash,status,created_at,updated_at) VALUES ('conflict','old','ΟΣ.md','CONCURRENT_MODIFICATION','l','r','UNRESOLVED',1,1)")
            .execute(&pool).await.unwrap();
        pool.close().await;

        let db = Database::open(&path).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_rules WHERE root_id='old'").fetch_one(&db.pool).await.unwrap(), 1);
        assert_eq!(db.baselines("old").await.unwrap()[0].path_key, "οσ.md");
        let conflict = db.conflicts(Some("conflict"), Some("old")).await.unwrap();
        assert_eq!(conflict[0].local_version.size_bytes, 19);
        assert_eq!(conflict[0].remote_version.size_bytes, 23);
        db.resolve_conflicts_for_path("old", "οσ.MD").await.unwrap();
        assert!(db.conflicts(Some("conflict"), Some("old")).await.unwrap().is_empty());
        assert_eq!(db.delete_account("a").await.unwrap_err().code, "ACCOUNT_IN_USE");
        db.delete_root("old").await.unwrap();
        let insert = "INSERT INTO sync_roots(id,remote_project_id,account_id,name,local_path,remote_path,created_at,updated_at) VALUES (?,'shared','a','project','C:/project','/projects/project',2,2)";
        sqlx::query(insert).bind("new").execute(&db.pool).await.unwrap();
        assert!(sqlx::query(insert).bind("duplicate").execute(&db.pool).await.is_err());
        db.delete_root("new").await.unwrap();
        assert_eq!(db.delete_account("a").await.unwrap(), "secret-ref");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_roots WHERE account_id IS NULL AND deleted_at IS NOT NULL").fetch_one(&db.pool).await.unwrap(), 2);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_history WHERE root_id='old'").fetch_one(&db.pool).await.unwrap(), 1);
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pragma_foreign_key_check").fetch_one(&db.pool).await.unwrap(), 0);
        db.pool.close().await;
        drop(db);
        remove_test_dir(&dir).await;
    }

    #[tokio::test]
    async fn reconciles_mixed_line_ending_checksum_and_rejects_tampered_checksum() {
        let dir = std::env::temp_dir().join(format!("projectsync-migration-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&dir).await.unwrap();
        let path = dir.join("data.db");

        let db = Database::open(&path).await.unwrap();
        let migrator = sqlx::migrate!("./migrations");
        let migration_2 = migrator.iter().find(|m| m.version == 2).unwrap();
        let mixed_sql = migration_2
            .sql
            .replace("\r\n", "\n")
            .replacen('\n', "\n", 1);
        let mut mixed_lines = mixed_sql.split('\n');
        let first = mixed_lines.next().unwrap();
        let second = mixed_lines.next().unwrap();
        let mixed_eol_sql = format!("{first}\n{second}\r\n");
        let mixed_checksum = checksum_for_migration_sql(migration_2, mixed_eol_sql);

        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = 2")
            .bind(&mixed_checksum)
            .execute(&db.pool)
            .await
            .unwrap();
        db.pool.close().await;
        drop(db);

        let reopened = Database::open(&path).await.unwrap();
        let stored_checksum: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = 2")
                .fetch_one(&reopened.pool)
                .await
                .unwrap();
        assert_eq!(stored_checksum.as_slice(), migration_2.checksum.as_ref());

        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = 2")
            .bind(b"tampered-checksum".as_slice())
            .execute(&reopened.pool)
            .await
            .unwrap();
        reopened.pool.close().await;
        drop(reopened);

        let Err(err) = Database::open(&path).await else {
            panic!("expected DATABASE_MIGRATION_FAILED for tampered checksum");
        };
        assert_eq!(err.code, "DATABASE_MIGRATION_FAILED");

        remove_test_dir(&dir).await;
    }

    async fn remove_test_dir(dir: &std::path::Path) {
        // SQLite's Windows worker can release its file handles just after close.
        for attempt in 0..20 {
            match tokio::fs::remove_dir_all(dir).await {
                Ok(()) => break,
                Err(error)
                    if (attempt < 19 && error.kind() == std::io::ErrorKind::PermissionDenied)
                        || (attempt < 19 && error.raw_os_error() == Some(32)) =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("cannot remove migration test directory: {error}"),
            }
        }
    }
}
