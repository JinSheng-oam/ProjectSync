use super::*;
use crate::filesystem::{is_reparse_point, open_for_recycle, remove_recycled_source};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

const PAGE_SIZE: usize = 200;
const MAX_SELECTION: usize = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalBackupRoot {
    id: String,
    name: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalBackupSelection {
    path: String,
    size: u64,
    modified_ns: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalBackupItem {
    #[serde(flatten)]
    selection: LocalBackupSelection,
    display_path: String,
    created_at: i64,
    protected: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalBackupInventory {
    files: Vec<LocalBackupItem>,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalBackupResult {
    removed: Vec<String>,
    failures: Vec<(String, String)>,
}

impl SyncCoordinator {
    pub(crate) async fn list_local_backup_roots(&self) -> AppResult<Vec<LocalBackupRoot>> {
        let names = self.db.backup_root_names().await?;
        let data_dir = self.data_dir.clone();
        let ids = tokio::task::spawn_blocking(move || backup_root_ids(&data_dir))
            .await
            .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))??;
        Ok(ids
            .into_iter()
            .map(|id| {
                let name = match names.get(&id) {
                    Some((name, true)) => format!("{name}（已移除）"),
                    Some((name, false)) => name.clone(),
                    None => format!("未绑定项目（{id}）"),
                };
                LocalBackupRoot { id, name }
            })
            .collect())
    }

    pub(crate) async fn list_local_backups(
        &self,
        root_id: &str,
        offset: usize,
    ) -> AppResult<LocalBackupInventory> {
        validate_root_id(root_id)?;
        let lock = self.lock_for(root_id)?;
        let _guard = lock.lock().await;
        let references = self.db.backup_references().await?;
        let data_dir = self.data_dir.clone();
        let root_id = root_id.to_owned();
        tokio::task::spawn_blocking(move || list_backups(&data_dir, &root_id, &references, offset))
            .await
            .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?
    }

    pub(crate) async fn clean_local_backups(
        &self,
        root_id: &str,
        items: Vec<LocalBackupSelection>,
    ) -> AppResult<LocalBackupResult> {
        validate_root_id(root_id)?;
        if items.is_empty() || items.len() > MAX_SELECTION {
            return Err(AppError::new(
                "CLEANUP_SELECTION_INVALID",
                "请选择 1 到 200 个备份文件",
            ));
        }
        let lock = self.lock_for(root_id)?;
        let _guard = lock.lock().await;
        let references = self.db.backup_references().await?;
        let data_dir = self.data_dir.clone();
        let root_id = root_id.to_owned();
        tokio::task::spawn_blocking(move || clean_backups(&data_dir, &root_id, &references, items))
            .await
            .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?
    }
}

fn validate_root_id(id: &str) -> AppResult<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(AppError::new(
            "CLEANUP_SELECTION_INVALID",
            "备份项目标识无效",
        ));
    }
    Ok(())
}

fn safe_trash_root(data_dir: &Path) -> AppResult<Option<PathBuf>> {
    let data = fs::canonicalize(data_dir)
        .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?;
    let trash = data.join("trash");
    let metadata = match fs::symlink_metadata(&trash) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(AppError::new(
            "LOCAL_PATH_INVALID",
            "本地备份目录不是普通目录",
        ));
    }
    Ok(Some(trash))
}

fn safe_backup_root(data_dir: &Path, root_id: &str) -> AppResult<Option<PathBuf>> {
    validate_root_id(root_id)?;
    let Some(trash) = safe_trash_root(data_dir)? else {
        return Ok(None);
    };
    let root = trash.join(root_id);
    let metadata = match fs::symlink_metadata(&root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(AppError::new(
            "LOCAL_PATH_INVALID",
            "项目备份目录不是普通目录",
        ));
    }
    Ok(Some(root))
}

fn backup_root_ids(data_dir: &Path) -> AppResult<Vec<String>> {
    let Some(trash) = safe_trash_root(data_dir)? else {
        return Ok(Vec::new());
    };
    let mut ids = Vec::new();
    for entry in fs::read_dir(trash)? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        let metadata = fs::symlink_metadata(entry.path())?;
        if validate_root_id(&id).is_ok() && metadata.is_dir() && !is_reparse_point(&metadata) {
            ids.push(id);
        }
    }
    ids.sort();
    Ok(ids)
}

fn generation_timestamp(value: &str) -> Option<i64> {
    let (time, token) = value.split_once('-')?;
    if time.is_empty()
        || time.len() > 16
        || !time.bytes().all(|c| c.is_ascii_digit())
        || token.len() != 32
        || !token.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    time.parse().ok()
}

fn path_identity(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let text = canonical.to_string_lossy().replace('\\', "/");
    let text = if let Some(rest) = text.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        text.strip_prefix("//?/").unwrap_or(&text).to_owned()
    };
    path_key(&text)
}

fn modified_ns(metadata: &Metadata) -> AppResult<String> {
    Ok(metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AppError::new("LOCAL_CLEANUP_FAILED", "备份文件时间无效"))?
        .as_nanos()
        .to_string())
}

fn list_backups(
    data_dir: &Path,
    root_id: &str,
    references: &[String],
    offset: usize,
) -> AppResult<LocalBackupInventory> {
    let Some(root) = safe_backup_root(data_dir, root_id)? else {
        return Ok(LocalBackupInventory {
            files: Vec::new(),
            truncated: false,
        });
    };
    let protected = references
        .iter()
        .map(|path| path_identity(Path::new(path)))
        .collect::<HashSet<_>>();
    let mut files = Vec::new();
    let mut truncated = false;
    let mut skipped = 0;
    let mut walker = WalkDir::new(&root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(entry) = walker.next() {
        let entry =
            entry.map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?;
        if entry.depth() == 0 {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .map_err(|_| AppError::new("LOCAL_PATH_INVALID", "备份路径越界"))?;
        let parts = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>();
        let Some(created_at) = parts.first().and_then(|part| generation_timestamp(part)) else {
            if metadata.is_dir() {
                walker.skip_current_dir();
            }
            continue;
        };
        if !metadata.is_file() || parts.len() < 2 {
            continue;
        }
        let path = parts.join("/");
        if validate_relative_path(&path).is_err() {
            continue;
        }
        if skipped < offset {
            skipped += 1;
            continue;
        }
        if files.len() == PAGE_SIZE {
            truncated = true;
            break;
        }
        files.push(LocalBackupItem {
            selection: LocalBackupSelection {
                path,
                size: metadata.len(),
                modified_ns: modified_ns(&metadata)?,
            },
            display_path: parts[1..].join("/"),
            created_at,
            protected: protected.contains(&path_identity(entry.path())),
        });
    }
    Ok(LocalBackupInventory { files, truncated })
}

fn open_directory_for_cleanup(path: &Path) -> AppResult<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options
        .open(path)
        .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || is_reparse_point(&metadata) {
        return Err(AppError::new(
            "LOCAL_PATH_INVALID",
            "备份路径包含重解析点或非目录",
        ));
    }
    Ok(file)
}

fn clean_one(
    root: &Path,
    item: &LocalBackupSelection,
    protected: &HashSet<String>,
) -> AppResult<()> {
    let relative = validate_relative_path(&item.path)?;
    let parts = relative.split('/').collect::<Vec<_>>();
    if parts.len() < 2 || generation_timestamp(parts[0]).is_none() {
        return Err(AppError::new(
            "CLEANUP_SELECTION_INVALID",
            "只能清理 ProjectSync 生成的备份",
        ));
    }
    // Holding each directory without FILE_SHARE_DELETE prevents a path swap on Windows.
    let trash = root
        .parent()
        .ok_or_else(|| AppError::new("LOCAL_PATH_INVALID", "备份路径无效"))?;
    let mut guards = vec![
        open_directory_for_cleanup(trash)?,
        open_directory_for_cleanup(root)?,
    ];
    let mut target = root.to_owned();
    for part in &parts[..parts.len() - 1] {
        target.push(part);
        guards.push(open_directory_for_cleanup(&target)?);
    }
    target.push(parts[parts.len() - 1]);
    if protected.contains(&path_identity(&target)) {
        return Err(AppError::new(
            "BACKUP_IN_USE",
            "该备份仍被恢复记录引用，已保留",
        ));
    }
    let file = open_for_recycle(&target)?;
    let metadata = file.metadata()?;
    if metadata.len() != item.size || modified_ns(&metadata)? != item.modified_ns {
        return Err(AppError::retryable(
            "LOCAL_FILE_CHANGED",
            "备份已变化，请重新扫描",
        ));
    }
    remove_recycled_source(&file, &target)
        .map_err(|error| AppError::new("LOCAL_CLEANUP_FAILED", error.to_string()))?;
    drop(file);
    drop(guards);
    Ok(())
}

fn clean_backups(
    data_dir: &Path,
    root_id: &str,
    references: &[String],
    items: Vec<LocalBackupSelection>,
) -> AppResult<LocalBackupResult> {
    let root = safe_backup_root(data_dir, root_id)?
        .ok_or_else(|| AppError::new("LOCAL_NOT_FOUND", "项目备份目录不存在"))?;
    let protected = references
        .iter()
        .map(|path| path_identity(Path::new(path)))
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    let mut result = LocalBackupResult {
        removed: Vec::new(),
        failures: Vec::new(),
    };
    for item in items {
        let outcome = if seen.insert(path_key(&item.path)) {
            clean_one(&root, &item, &protected)
        } else {
            Err(AppError::new(
                "CLEANUP_SELECTION_INVALID",
                "重复选择了同一备份",
            ))
        };
        match outcome {
            Ok(()) => result.removed.push(item.path),
            Err(error) => result.failures.push((item.path, error.message)),
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("projectsync-cleanup-test-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn backup(&self, name: &str, contents: &[u8]) -> PathBuf {
            let mut path = self
                .0
                .join("trash")
                .join("root")
                .join("1700000000000-0123456789abcdef0123456789abcdef");
            for part in name.split('/') {
                path.push(part);
            }
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn selective_cleanup_protects_references_and_rechecks_modified_files() {
        let fixture = Fixture::new();
        let remove = fixture.backup("folder/remove.txt", b"remove");
        let keep = fixture.backup("folder/keep.txt", b"keep");
        let changed = fixture.backup("folder/changed.txt", b"before");
        let references = vec![keep.to_string_lossy().into_owned()];
        let inventory = list_backups(&fixture.0, "root", &references, 0).unwrap();
        assert_eq!(inventory.files.len(), 3);
        let protected = inventory
            .files
            .iter()
            .find(|item| item.display_path.ends_with("keep.txt"))
            .unwrap();
        assert!(protected.protected);
        fs::write(&changed, b"a different version").unwrap();
        let items = inventory
            .files
            .into_iter()
            .map(|item| item.selection)
            .collect();
        let result = clean_backups(&fixture.0, "root", &references, items).unwrap();
        assert_eq!(result.removed.len(), 1);
        assert_eq!(result.failures.len(), 2);
        assert!(!remove.exists());
        assert_eq!(fs::read(keep).unwrap(), b"keep");
        assert_eq!(fs::read(changed).unwrap(), b"a different version");
    }

    #[test]
    fn cleanup_rejects_traversal_and_non_generated_paths() {
        let fixture = Fixture::new();
        let keep = fixture.backup("keep.txt", b"keep");
        let root = safe_backup_root(&fixture.0, "root").unwrap().unwrap();
        let item = |path: &str| LocalBackupSelection {
            path: path.into(),
            size: 4,
            modified_ns: "0".into(),
        };
        for path in [
            "../keep.txt",
            "/absolute",
            "not-generated/keep.txt",
            "1700000000000-0123456789abcdef0123456789abcdef/../../keep.txt",
        ] {
            assert!(
                clean_one(&root, &item(path), &HashSet::new()).is_err(),
                "{path}"
            );
        }
        assert!(validate_root_id("../root").is_err());
        assert!(keep.exists());
    }

    #[cfg(windows)]
    #[test]
    fn directory_handle_prevents_rename_and_junctions_are_not_followed() {
        use std::os::windows::process::CommandExt;
        let fixture = Fixture::new();
        let backup = fixture.backup("folder/keep.txt", b"keep");
        let folder = backup.parent().unwrap();
        let guard = open_directory_for_cleanup(folder).unwrap();
        assert!(fs::rename(folder, folder.with_file_name("moved")).is_err());
        drop(guard);

        let outside = fixture.0.join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("outside.txt"), b"outside").unwrap();
        let junction = folder.with_file_name("junction");
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "{}",
            String::from_utf8_lossy(&status.stderr)
        );
        let inventory = list_backups(&fixture.0, "root", &[], 0).unwrap();
        assert_eq!(inventory.files.len(), 1);
        let root = safe_backup_root(&fixture.0, "root").unwrap().unwrap();
        let item = LocalBackupSelection {
            path: "1700000000000-0123456789abcdef0123456789abcdef/junction/outside.txt".into(),
            size: 7,
            modified_ns: "0".into(),
        };
        assert!(clean_one(&root, &item, &HashSet::new()).is_err());
        assert_eq!(fs::read(outside.join("outside.txt")).unwrap(), b"outside");
        fs::remove_dir(junction).unwrap();
    }

    #[test]
    fn inventory_can_reach_later_pages_even_when_first_page_is_protected() {
        let fixture = Fixture::new();
        let mut references = Vec::new();
        for index in 0..=PAGE_SIZE {
            let path = fixture.backup(&format!("{index:04}.txt"), b"x");
            if index < PAGE_SIZE {
                references.push(path.to_string_lossy().into_owned());
            }
        }
        let first = list_backups(&fixture.0, "root", &references, 0).unwrap();
        assert_eq!(first.files.len(), PAGE_SIZE);
        assert!(first.truncated && first.files.iter().all(|item| item.protected));
        let second = list_backups(&fixture.0, "root", &references, PAGE_SIZE).unwrap();
        assert_eq!(second.files.len(), 1);
        assert!(!second.truncated && !second.files[0].protected);
    }
}
