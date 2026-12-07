use super::*;
use sha2::{Digest, Sha256};

pub(super) async fn ensure_remote_parent(client: &WebDavClient, path: &str) -> AppResult<()> {
    let parent = path
        .rsplit_once('/')
        .map(|(p, _)| if p.is_empty() { "/" } else { p })
        .unwrap_or("/");
    client.ensure_collection(parent).await
}

/// Directory checks are shared only within one sync pass. A conflict response
/// invalidates the cache so a removed or replaced directory is rechecked.
#[derive(Default)]
pub(super) struct ParentDirectoryCache {
    verified: AsyncMutex<HashSet<String>>,
    write_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
}

impl ParentDirectoryCache {
    pub(super) async fn ensure(&self, client: &WebDavClient, path: &str, cancellation: Option<&CancellationToken>) -> AppResult<()> {
        let parent = normalize_remote_path(&remote_parent_path(path))?;
        let mut verified = if let Some(cancellation) = cancellation {
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(AppError::new("TASK_CANCELLED", "用户已取消当前文件传输")),
                guard = self.verified.lock() => guard,
            }
        } else {
            self.verified.lock().await
        };
        let mut current = String::new();
        for segment in parent.split('/').filter(|segment| !segment.is_empty()) {
            if cancellation.is_some_and(CancellationToken::is_cancelled) {
                return Err(AppError::new("TASK_CANCELLED", "用户已取消当前文件传输"));
            }
            current.push('/');
            current.push_str(segment);
            if !verified.contains(&current) {
                client.mkcol(&current).await?;
                verified.insert(current.clone());
            }
        }
        Ok(())
    }

    pub(super) async fn invalidate(&self) {
        self.verified.lock().await.clear();
    }

    pub(super) async fn lock_parent(
        &self, path: &str, cancellation: Option<&CancellationToken>,
    ) -> AppResult<tokio::sync::OwnedMutexGuard<()>> {
        let parent = normalize_remote_path(&remote_parent_path(path))?;
        let lock = {
            let mut locks = self.write_locks.lock()
                .map_err(|_| AppError::new("ENGINE_LOCK_FAILED", "远端目录写入队列不可用"))?;
            locks.entry(parent).or_insert_with(|| Arc::new(AsyncMutex::new(()))).clone()
        };
        if let Some(cancellation) = cancellation {
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => Err(AppError::new("TASK_CANCELLED", "用户已取消当前文件传输")),
                guard = lock.lock_owned() => Ok(guard),
            }
        } else {
            Ok(lock.lock_owned().await)
        }
    }
}

#[tokio::test]
async fn parent_write_queue_is_scoped_and_can_be_cancelled() {
    let cache = ParentDirectoryCache::default();
    let held = cache.lock_parent("/a/first", None).await.unwrap();
    let cancellation = CancellationToken::new();
    let waiting = cache.lock_parent("/a/second", Some(&cancellation));
    tokio::pin!(waiting);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting).await.is_err());
    let other = tokio::time::timeout(std::time::Duration::from_secs(1), cache.lock_parent("/b/file", None)).await.unwrap().unwrap();
    cancellation.cancel();
    assert_eq!(waiting.await.unwrap_err().code, "TASK_CANCELLED");
    drop(other);
    drop(held);
    assert!(cache.lock_parent("/a/third", None).await.is_ok());
}

pub(super) async fn put_remote_create_only(
    client: &WebDavClient,
    source: &Path,
    destination: &str,
    capabilities: &WebDavCapabilities,
    progress: Option<TransferProgress>,
) -> AppResult<()> {
    if !capabilities.safe_create_only {
        return Err(AppError::new(
            "BLOCKED_SERVER_CAPABILITY",
            "服务端没有经过验证的安全新建能力",
        ));
    }
    if capabilities.supports_if_none_match {
        if let Some(progress) = progress.clone() {
            return client
                .put_file_with_progress(source, destination, PutCondition::CreateOnly, progress)
                .await;
        }
        return client
            .put_file(source, destination, PutCondition::CreateOnly)
            .await;
    }
    if capabilities.supports_lock {
        let parent = remote_parent_path(destination);
        return put_remote_with_lock(
            client,
            source,
            destination,
            &parent,
            PutCondition::CreateOnly,
            None,
            None,
            false,
            progress,
        )
        .await;
    }
    Err(AppError::new(
        "BLOCKED_SERVER_CAPABILITY",
        "服务端没有可用于安全新建的 If-None-Match 或 WebDAV 独占锁",
    ))
}

pub(super) async fn put_remote_update(
    client: &WebDavClient,
    source: &Path,
    destination: &str,
    expected_etag: Option<&str>,
    expected_hash: &str,
    capabilities: &WebDavCapabilities,
    progress: Option<TransferProgress>,
) -> AppResult<()> {
    if !capabilities.safe_update_existing {
        return Err(AppError::new(
            "BLOCKED_SERVER_CAPABILITY",
            "服务端没有经过验证的安全更新能力",
        ));
    }
    if capabilities.supports_if_match {
        let etag = expected_etag.ok_or_else(|| {
            AppError::new(
                "BLOCKED_SERVER_CAPABILITY",
                "远端文件缺少可用于条件更新的 ETag",
            )
        })?;
        if let Some(progress) = progress.clone() {
            return client
                .put_file_with_progress(
                    source,
                    destination,
                    PutCondition::IfMatch(etag.to_owned()),
                    progress,
                )
                .await;
        }
        return client
            .put_file(source, destination, PutCondition::IfMatch(etag.to_owned()))
            .await;
    }
    if capabilities.supports_lock {
        let parent = remote_parent_path(destination);
        return put_remote_with_lock(
            client,
            source,
            destination,
            &parent,
            PutCondition::Unconditional,
            Some(expected_hash),
            expected_etag,
            capabilities.strong_etag_verified,
            progress,
        )
        .await;
    }
    Err(AppError::new(
        "BLOCKED_SERVER_CAPABILITY",
        "服务端没有可用于安全更新的 If-Match 或 WebDAV 独占锁",
    ))
}

pub(super) async fn rollback_remote_merge(
    client: &WebDavClient,
    original: &Path,
    destination: &str,
    merged_etag: Option<&str>,
    merged_hash: &str,
    original_hash: &str,
    capabilities: &WebDavCapabilities,
) -> AppResult<()> {
    put_remote_update(client, original, destination, merged_etag, merged_hash, capabilities, None).await?;
    verify_remote_hash(client, destination, original_hash, original, capabilities).await?;
    Ok(())
}

async fn put_remote_with_lock(
    client: &WebDavClient,
    source: &Path,
    destination: &str,
    lock_parent: &str,
    condition: PutCondition,
    expected_hash: Option<&str>,
    expected_etag: Option<&str>,
    strong_etag_verified: bool,
    progress: Option<TransferProgress>,
) -> AppResult<()> {
    let token = client.lock_exclusive(lock_parent, "infinity").await?;
    let result = async {
        let current_hash = remote_file_hash(client, destination, expected_hash, expected_etag, strong_etag_verified).await?;
        match (expected_hash, current_hash.as_deref()) {
            (None, None) => {}
            (Some(expected), Some(current)) if expected == current => {}
            (None, Some(_)) => {
                return Err(AppError::retryable(
                    "DAV_PRECONDITION_FAILED",
                    "取得远端写锁后发现目标文件已存在，未覆盖远端内容",
                ));
            }
            (Some(_), None) => {
                return Err(AppError::retryable(
                    "DAV_PRECONDITION_FAILED",
                    "取得远端写锁后发现目标文件已删除，未写入远端",
                ));
            }
            (Some(_), Some(_)) => {
                return Err(AppError::retryable(
                    "DAV_PRECONDITION_FAILED",
                    "取得远端写锁后发现文件内容已变化，未覆盖远端内容",
                ));
            }
        }
        if let Some(progress) = progress {
            client
                .put_file_with_lock_token_and_progress(
                    source,
                    destination,
                    condition,
                    &token,
                    progress,
                )
                .await
        } else {
            client
                .put_file_with_lock_token(source, destination, condition, &token)
                .await
        }
    }
    .await;
    let unlock_result = client.unlock(lock_parent, &token).await;
    result?;
    unlock_result
}

fn remote_parent_path(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
        .unwrap_or("/")
        .to_owned()
}

async fn remote_file_hash(
    client: &WebDavClient,
    path: &str,
    expected_hash: Option<&str>,
    expected_etag: Option<&str>,
    strong_etag_verified: bool,
) -> AppResult<Option<String>> {
    let entries = match client.propfind(path, 0).await {
        Ok(entries) => entries,
        Err(error) if error.code == "DAV_NOT_FOUND" => return Ok(None),
        Err(error) => return Err(error),
    };
    let normalized = normalize_remote_path(path)?;
    let entry = entries.into_iter().find(|entry|
        href_to_dav_path(client, &entry.path, path).ok().as_deref() == Some(normalized.as_str()))
        .ok_or_else(|| AppError::new("DAV_INVALID_RESPONSE", "无法确认远端目标路径状态"))?;
    if entry.is_collection {
        return Err(AppError::new("DAV_CONFLICT", "远端目标路径已被目录占用"));
    }
    let Some(expected_hash) = expected_hash else {
        // Create-only needs existence, not the contents of an occupied file.
        return Ok(Some(String::new()));
    };
    if can_reuse_locked_hash(strong_etag_verified, expected_etag, entry.etag.as_deref()) {
        return Ok(Some(expected_hash.to_owned()));
    }
    let (size, hash, received_etag) = client.hash_resource(path).await?;
    if size != entry.size || entry.etag.as_deref().zip(received_etag.as_deref()).is_some_and(|(listed, received)| listed != received) {
        return Err(AppError::retryable("DAV_PRECONDITION_FAILED", "读取远端文件期间版本发生变化，请重新同步"));
    }
    Ok(Some(hash))
}

fn can_reuse_locked_hash(verified: bool, expected: Option<&str>, actual: Option<&str>) -> bool {
    verified && expected == actual && expected.is_some_and(crate::webdav::is_strong_etag)
}

pub(super) fn verify_snapshot_etag(listed: Option<&str>, received: Option<&str>) -> AppResult<()> {
    if listed.is_some_and(|tag| Some(tag) != received) {
        return Err(AppError::retryable(
            "DAV_PRECONDITION_FAILED",
            "读取内容时 WebDAV 文件版本与属性不一致，请重新扫描。",
        ));
    }
    Ok(())
}

#[test]
fn snapshot_rejects_content_from_a_different_version() {
    assert!(verify_snapshot_etag(Some("\"v1\""), Some("\"v2\"")).is_err());
    assert!(verify_snapshot_etag(Some("\"v1\""), None).is_err());
    assert!(verify_snapshot_etag(Some("\"v1\""), Some("\"v1\"")).is_ok());
    assert!(verify_snapshot_etag(None, None).is_ok());
    assert!(can_reuse_locked_hash(true, Some("\"v1\""), Some("\"v1\"")));
    assert!(!can_reuse_locked_hash(false, Some("\"v1\""), Some("\"v1\"")));
    assert!(!can_reuse_locked_hash(true, Some("W/\"v1\""), Some("W/\"v1\"")));
    assert!(!can_reuse_locked_hash(true, Some("\"v1\""), Some("\"v2\"")));
    assert!(!can_reuse_locked_hash(true, None, None));
    assert!(!can_reuse_locked_hash(true, Some("unquoted"), Some("unquoted")));
    assert!(!can_reuse_locked_hash(true, Some("\"bad tag\""), Some("\"bad tag\"")));
}

pub(super) async fn verify_remote_hash(
    client: &WebDavClient,
    path: &str,
    expected: &str,
    source: &Path,
    capabilities: &WebDavCapabilities,
) -> AppResult<RemoteEntry> {
    const DIGEST_FAST_PATH_MIN_BYTES: u64 = 1024 * 1024;
    if capabilities.strong_etag_verified && capabilities.repr_digest_sha256_verified
        && tokio::fs::metadata(source).await.is_ok_and(|metadata| metadata.len() >= DIGEST_FAST_PATH_MIN_BYTES)
    {
        if let Some(entry) = verify_remote_digest(client, path, expected, source).await? {
            return Ok(entry);
        }
    }
    let observed = read_remote_entry(client, path).await?;
    if observed.hash != expected {
        return Err(AppError::retryable(
            "HASH_MISMATCH",
            "WebDAV 写入后的读取校验不一致",
        ));
    }
    Ok(observed)
}

async fn verify_remote_digest(
    client: &WebDavClient,
    path: &str,
    expected: &str,
    source: &Path,
) -> AppResult<Option<RemoteEntry>> {
    let Some(head) = client.head_repr_digest(path).await.ok().flatten() else { return Ok(None); };
    let normalized = normalize_remote_path(path)?;
    let property = match client.propfind(path, 0).await {
        Ok(entries) => entries.into_iter().find(|entry| !entry.is_collection
            && href_to_dav_path(client, &entry.path, path).ok().as_deref() == Some(normalized.as_str())),
        Err(_) => None,
    };
    let Some(property) = property else { return Ok(None); };
    if !digest_matches_properties(&head, &property) {
        return Ok(None);
    }
    let source = source.to_owned();
    let (size, blake, sha) = tokio::task::spawn_blocking(move || -> AppResult<(u64, String, [u8; 32])> {
        let mut file = fs::File::open(source)?;
        let mut buffer = [0u8; 128 * 1024];
        let mut size = 0u64;
        let mut blake = blake3::Hasher::new();
        let mut sha = Sha256::new();
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 { break; }
            size = size.saturating_add(count as u64);
            blake.update(&buffer[..count]);
            sha.update(&buffer[..count]);
        }
        Ok((size, blake.finalize().to_hex().to_string(), sha.finalize().into()))
    }).await.map_err(|error| AppError::new("LOCAL_FILE_READ", format!("计算文件摘要失败：{error}")))??;
    if blake != expected {
        return Err(AppError::retryable("LOCAL_FILE_CHANGED", "上传校验期间本地文件发生变化"));
    }
    if !digest_matches_local(&head, property.size, size, &sha) {
        return Ok(None);
    }
    let confirmed = client.head_repr_digest(path).await.ok().flatten();
    if !confirmed.is_some_and(|value| value.etag == head.etag
        && digest_matches_local(&value, property.size, size, &sha))
    {
        return Ok(None);
    }
    Ok(Some(RemoteEntry {
        relative_path: String::new(), path_key: String::new(), hash: blake, size,
        modified_at: property.modified_at, etag: property.etag, is_collection: false,
    }))
}

fn digest_matches_properties(head: &crate::webdav::ReprDigest, property: &crate::webdav::DavEntry) -> bool {
    property.etag.as_deref() == Some(head.etag.as_str())
        && head.size.is_none_or(|size| size == property.size)
}

fn digest_matches_local(head: &crate::webdav::ReprDigest, remote_size: u64, local_size: u64, sha: &[u8; 32]) -> bool {
    remote_size == local_size && head.sha256 == *sha
        && head.size.is_none_or(|size| size == local_size)
}

#[test]
fn digest_fast_path_requires_matching_versions_sizes_and_content() {
    use crate::webdav::{DavEntry, ReprDigest};
    let head = ReprDigest { etag: "\"v1\"".into(), sha256: [1; 32], size: Some(10) };
    let mut property = DavEntry { path: String::new(), size: 10, modified_at: 0,
        etag: Some("\"v1\"".into()), is_collection: false };
    assert!(digest_matches_properties(&head, &property));
    assert!(digest_matches_local(&head, property.size, 10, &[1; 32]));
    assert!(!digest_matches_local(&head, property.size, 10, &[2; 32]));
    assert!(!digest_matches_local(&head, property.size, 11, &[1; 32]));
    property.etag = Some("\"v2\"".into());
    assert!(!digest_matches_properties(&head, &property));
    property.etag = Some("\"v1\"".into());
    property.size = 11;
    assert!(!digest_matches_properties(&head, &property));
}

#[cfg(test)]
#[tokio::test]
#[ignore = "uses a local Node.js WebDAV fixture"]
async fn digest_verification_avoids_get_only_for_a_matching_server_digest() {
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};

    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct TempFile(PathBuf);
    impl Drop for TempFile {
        fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
    }

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/digest-dav.cjs");
    let mut command = Command::new("node");
    command.arg(fixture).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut server = Server(command.spawn().expect("start local WebDAV fixture"));
    let stdout = server.0.stdout.take().unwrap();
    let port = tokio::time::timeout(std::time::Duration::from_secs(10), tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        line.trim().parse::<u16>().unwrap()
    })).await.unwrap().unwrap();
    let mut client = WebDavClient::new(&format!("http://127.0.0.1:{port}/"), "test", String::new(), true).unwrap();
    client.disable_proxy_for_test();
    let before = client.traffic_snapshot();
    let response = client.clone().get_bytes("/_counts").await.unwrap();
    let after = client.traffic_snapshot();
    assert_eq!(after.requests, before.requests + 1);
    assert_eq!(after.received_body_bytes, before.received_body_bytes + response.len() as u64);
    let include = SyncRuleDto {
        id: None, rule_type: crate::domain::RuleType::Include, pattern: "*.md".into(),
        priority: 0, enabled: true,
    };
    assert!(scan_remote(&client, "/", &[include], &[], &HashSet::new(), false, None).await.is_ok());
    assert_eq!(scan_remote(&client, "/", &[], &[], &HashSet::new(), false, None).await.unwrap_err().code,
        "DAV_PERMISSION_DENIED");
    let source = TempFile(std::env::temp_dir().join(format!("projectsync-digest-test-{}", uuid::Uuid::new_v4())));
    let contents = vec![b'a'; 1024 * 1024 + 7];
    tokio::fs::write(&source.0, &contents).await.unwrap();
    let expected = blake3::hash(&contents).to_hex().to_string();
    let mut capabilities = unsafe_capabilities();
    capabilities.strong_etag_verified = true;
    capabilities.repr_digest_sha256_verified = true;
    assert_eq!(verify_remote_hash(&client, "/good", &expected, &source.0, &capabilities).await.unwrap().hash, expected);
    assert_eq!(verify_remote_hash(&client, "/bad", &expected, &source.0, &capabilities).await.unwrap().hash, expected);
    assert_eq!(verify_remote_hash(&client, "/corrupt", &expected, &source.0, &capabilities).await.unwrap_err().code, "HASH_MISMATCH");
    assert_eq!(verify_remote_hash(&client, "/mismatch", &expected, &source.0, &capabilities).await.unwrap_err().code, "DAV_PRECONDITION_FAILED");
    let counts: serde_json::Value = serde_json::from_slice(&client.get_bytes("/_counts").await.unwrap()).unwrap();
    assert_eq!(counts["good"], 0);
    assert_eq!(counts["bad"], 1);
    assert_eq!(counts["corrupt"], 1);
    assert_eq!(counts["mismatch"], 1);
    assert_eq!(verify_remote_hash(&client, "/good", "different", &source.0, &capabilities).await.unwrap_err().code, "LOCAL_FILE_CHANGED");
    assert_eq!(client.get_bytes_limited("/good", 1024).await.unwrap_err().code, "DAV_FILE_TOO_LARGE");
    assert_eq!(client.get_bytes_limited("/chunked", 1024).await.unwrap_err().code, "DAV_FILE_TOO_LARGE");
    let staging = TempFile(std::env::temp_dir().join(format!("projectsync-cancel-test-{}", uuid::Uuid::new_v4())));
    let cancellation = CancellationToken::new();
    let progress_cancellation = cancellation.clone();
    let progress: TransferProgress = Arc::new(move |_| progress_cancellation.cancel());
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(1),
        client.get_to_file_cancellable("/slow", &staging.0, Some(progress), Some(&cancellation)))
        .await.expect("staged download should stop promptly").unwrap_err();
    assert_eq!(cancelled.code, "TASK_CANCELLED");
    let staged = tokio::fs::read(&staging.0).await.unwrap();
    assert!(!staged.is_empty() && staged.len() < contents.len());
    tokio::fs::remove_file(&staging.0).await.expect("cancelled download closes its staging file");
    capabilities.repr_digest_sha256_verified = false;
    assert_eq!(verify_remote_hash(&client, "/good", &expected, &source.0, &capabilities).await.unwrap().hash, expected);
    let counts: serde_json::Value = serde_json::from_slice(&client.get_bytes("/_counts").await.unwrap()).unwrap();
    // One attempted limited GET and one fallback full GET; the fast path above used none.
    assert_eq!(counts["good"], 2);
    let probed = client.test_connection().await.unwrap();
    assert!(probed.strong_etag_verified);
    assert!(probed.repr_digest_sha256_verified);
    assert!(probed.supports_if_match);
    assert!(probed.supports_if_none_match);
    assert!(!probed.supports_lock);
    assert!(probed.probe_cleanup_warning.is_none());

    // A merge which loses a race with a local edit must restore only the exact
    // remote version it just wrote; another device's newer write must survive.
    let original = TempFile(std::env::temp_dir().join(format!("projectsync-original-{}", uuid::Uuid::new_v4())));
    let merged = TempFile(std::env::temp_dir().join(format!("projectsync-merged-{}", uuid::Uuid::new_v4())));
    let edited = TempFile(std::env::temp_dir().join(format!("projectsync-edited-{}", uuid::Uuid::new_v4())));
    tokio::fs::write(&original.0, b"original remote").await.unwrap();
    tokio::fs::write(&merged.0, b"merged result").await.unwrap();
    tokio::fs::write(&edited.0, b"another device").await.unwrap();
    let original_hash = blake3::hash(b"original remote").to_hex().to_string();
    let merged_hash = blake3::hash(b"merged result").to_hex().to_string();

    client.put_file(&original.0, "/cached.txt", PutCondition::CreateOnly).await.unwrap();
    let original_properties = client.propfind("/cached.txt", 0).await.unwrap();
    let original_etag = original_properties[0].etag.as_deref();
    let source = super::ai_merge::read_ai_remote_source(&client, "/cached.txt", original_etag, &original_hash).await.unwrap();
    assert_eq!(source, b"original remote");
    assert_eq!(super::ai_merge::read_ai_remote_source(&client, "/cached.txt", Some("\"other-version\""), &original_hash).await.unwrap_err().code, "DAV_PRECONDITION_FAILED");
    assert_eq!(super::ai_merge::read_ai_remote_source(&client, "/cached.txt", original_etag, "wrong-hash").await.unwrap_err().code, "HASH_MISMATCH");
    assert_eq!(super::ai_merge::read_ai_remote_source(&client, "/good", None, &expected).await.unwrap_err().code, "AI_MERGE_TOO_LARGE");
    assert_eq!(super::ai_merge::read_ai_remote_source(&client, "/chunked", None, &expected).await.unwrap_err().code, "AI_MERGE_TOO_LARGE");
    let cache = ScanContentCache::default();
    let include_cached = SyncRuleDto {
        id: None, rule_type: crate::domain::RuleType::Include, pattern: "cached.txt".into(),
        priority: 0, enabled: true,
    };
    let scanned = scan_remote(&client, "/", &[include_cached], &[], &HashSet::new(), true, Some(&cache)).await.unwrap();
    assert_eq!(scanned.len(), 1);
    let cached = cache.take(&scanned[0]).expect("verified snapshot was cached");
    let stage = TempFile(std::env::temp_dir().join(format!("projectsync-cached-stage-{}", uuid::Uuid::new_v4())));
    let before = client.traffic_snapshot();
    let progress: TransferProgress = Arc::new(|_| {});
    let size = super::transfer::stage_download(&client, "/cached.txt", &stage.0, Some(cached), progress, None).await.unwrap();
    assert_eq!(size, b"original remote".len() as u64);
    assert_eq!(client.traffic_snapshot().requests, before.requests);
    assert_eq!(tokio::fs::read(&stage.0).await.unwrap(), b"original remote");
    client.put_file(&edited.0, "/cached.txt", PutCondition::IfMatch(scanned[0].etag.clone().unwrap())).await.unwrap();
    let changed = client.propfind("/cached.txt", 0).await.unwrap();
    assert_eq!(super::transfer::confirm_download_version(&scanned[0], &changed[0]).unwrap_err().code, "DAV_PRECONDITION_FAILED");

    for path in ["/parallel-a", "/parallel-b", "/parallel-c", "/parallel-d", "/parallel-e"] {
        client.ensure_collection(path).await.unwrap();
    }
    let include_parallel = SyncRuleDto {
        id: None, rule_type: crate::domain::RuleType::Include, pattern: "parallel-*/**".into(),
        priority: 0, enabled: true,
    };
    assert!(scan_remote(&client, "/", &[include_parallel], &[], &HashSet::new(), true, None).await.unwrap().is_empty());
    let concurrency: serde_json::Value = serde_json::from_slice(&client.get_bytes("/_parallel_counts").await.unwrap()).unwrap();
    assert!((2..=4).contains(&concurrency["maximum"].as_u64().unwrap()));

    let parents = ParentDirectoryCache::default();
    let item = PlannedAction {
        path: "fresh/a.txt".into(), action: SyncAction::UploadNew, conflict: None,
        local: Some(LocalEntry {
            relative_path: "fresh/a.txt".into(), path_key: "fresh/a.txt".into(),
            absolute_path: original.0.clone(), hash: original_hash.clone(), size: b"original remote".len() as u64,
            mtime_ns: 0,
        }),
        remote: None, expected_remote_etag: None, reason: String::new(),
    };
    let progress: TransferProgress = Arc::new(|_| {});
    super::transfer::upload_with_parent_retry(&client, Some(&parents), "/fresh/a.txt", &item, &probed, progress.clone(), None).await.unwrap();
    let before = client.traffic_snapshot();
    super::transfer::upload_with_parent_retry(&client, Some(&parents), "/fresh/b.txt", &item, &probed, progress.clone(), None).await.unwrap();
    assert_eq!(client.traffic_snapshot().requests, before.requests + 1);
    assert_eq!(super::transfer::upload_with_parent_retry(&client, Some(&parents), "/fresh/a.txt", &item, &probed, progress.clone(), None).await.unwrap_err().code, "DAV_PRECONDITION_FAILED");
    client.delete("/fresh", None).await.unwrap();
    super::transfer::upload_with_parent_retry(&client, Some(&parents), "/fresh/c.txt", &item, &probed, progress, None).await.unwrap();
    assert_eq!(client.get_bytes("/fresh/c.txt").await.unwrap(), b"original remote");

    for path in ["/rollback", "/rollback-race"] {
        let before = client.traffic_snapshot();
        client.put_file(&original.0, path, PutCondition::CreateOnly).await.unwrap();
        let after = client.traffic_snapshot();
        assert_eq!(after.requests, before.requests + 1);
        assert_eq!(after.sent_file_bytes, before.sent_file_bytes + b"original remote".len() as u64);
        let before = read_remote_entry(&client, path).await.unwrap();
        put_remote_update(&client, &merged.0, path, before.etag.as_deref(), &original_hash, &probed, None).await.unwrap();
        let written = verify_remote_hash(&client, path, &merged_hash, &merged.0, &probed).await.unwrap();
        if path == "/rollback-race" {
            client.put_file(&edited.0, path, PutCondition::IfMatch(written.etag.clone().unwrap())).await.unwrap();
            assert_eq!(rollback_remote_merge(&client, &original.0, path, written.etag.as_deref(), &merged_hash, &original_hash, &probed).await.unwrap_err().code, "DAV_PRECONDITION_FAILED");
            assert_eq!(client.get_bytes(path).await.unwrap(), b"another device");
        } else {
            rollback_remote_merge(&client, &original.0, path, written.etag.as_deref(), &merged_hash, &original_hash, &probed).await.unwrap();
            assert_eq!(client.get_bytes(path).await.unwrap(), b"original remote");
        }
    }
}

pub(super) async fn read_remote_snapshot(
    client: &WebDavClient,
    root_path: &str,
    relative: &str,
) -> AppResult<RemoteEntry> {
    let remote_path = remote_file_path(root_path, relative)?;
    let mut entry = read_remote_entry(client, &remote_path).await?;
    entry.relative_path = relative.to_owned();
    entry.path_key = path_key(relative);
    Ok(entry)
}

async fn read_remote_entry(client: &WebDavClient, path: &str) -> AppResult<RemoteEntry> {
    let (size, hash, etag) = client.hash_resource(path).await?;
    let property = client.propfind(path, 0).await?.into_iter()
        .find(|entry| !entry.is_collection)
        .ok_or_else(|| AppError::retryable("DAV_NOT_FOUND", "无法读取远端文件属性"))?;
    verify_snapshot_etag(property.etag.as_deref(), etag.as_deref())?;
    Ok(RemoteEntry {
        relative_path: String::new(),
        path_key: String::new(),
        hash,
        size,
        modified_at: property.modified_at,
        etag: property.etag,
        is_collection: false,
    })
}
