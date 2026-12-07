use crate::{
    domain::{AppError, AppResult, LocalEntry, SyncRuleDto},
    security::{path_key, resolve_local_path, validate_relative_path},
};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};
use walkdir::WalkDir;

pub struct RuleEngine {
    includes: GlobSet,
    excludes: GlobSet,
    include_parents: Option<GlobSet>,
}

fn compile_sync_glob(pattern: &str) -> AppResult<globset::Glob> {
    GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(true)
        .case_insensitive(true)
        .build()
        .map_err(|e| AppError::new("RULE_INVALID", format!("Glob 规则无效：{e}")))
}

impl RuleEngine {
    pub fn compile(rules: &[SyncRuleDto]) -> AppResult<Self> {
        let mut include_builder = GlobSetBuilder::new();
        let mut exclude_builder = GlobSetBuilder::new();
        let mut parent_builder = GlobSetBuilder::new();
        let mut can_prune = true;
        for rule in rules.iter().filter(|r| r.enabled) {
            let pattern = rule.pattern.trim();
            if pattern.is_empty() {
                return Err(AppError::new("RULE_INVALID", "同步规则不能为空"));
            }
            let glob = compile_sync_glob(pattern)?;
            match rule.rule_type {
                crate::domain::RuleType::Include => {
                    include_builder.add(glob);
                    // For simple component globs, every possible parent is a slash
                    // prefix. Keep scanning when advanced syntax makes that uncertain.
                    let fixed_depth = pattern.strip_suffix("/**").unwrap_or(pattern);
                    if fixed_depth.contains("**")
                        || fixed_depth.contains(['[', ']', '{', '}', '\\'])
                    {
                        can_prune = false;
                    } else {
                        for (index, _) in pattern.match_indices('/').filter(|(index, _)| *index > 0) {
                            parent_builder.add(compile_sync_glob(&pattern[..index])?);
                        }
                    }
                }
                crate::domain::RuleType::Exclude => {
                    exclude_builder.add(glob);
                }
            }
        }
        let includes = include_builder
            .build()
            .map_err(|e| AppError::new("RULE_INVALID", e.to_string()))?;
        let include_parents = if can_prune && !includes.is_empty() {
            Some(
                parent_builder
                    .build()
                    .map_err(|e| AppError::new("RULE_INVALID", e.to_string()))?,
            )
        } else {
            None
        };
        Ok(Self {
            includes,
            excludes: exclude_builder
                .build()
                .map_err(|e| AppError::new("RULE_INVALID", e.to_string()))?,
            include_parents,
        })
    }

    pub fn includes(&self, path: &str) -> bool {
        !self.is_excluded(path, false)
            && !path
                .match_indices('/')
                .any(|(index, _)| self.is_excluded(&path[..index], true))
            && (self.includes.is_empty() || self.includes.is_match(path))
    }

    pub(crate) fn may_include_at_or_below(&self, path: &str) -> bool {
        self.include_parents
            .as_ref()
            .is_none_or(|parents| self.includes.is_match(path) || parents.is_match(path))
    }

    /// Watcher events may represent directories or deleted paths. Only discard
    /// a path if neither it nor anything under it can be synchronized.
    pub(crate) fn may_affect_event(&self, path: &str) -> bool {
        !self.is_excluded(path, false)
            && !path.match_indices('/')
                .any(|(index, _)| self.is_excluded(&path[..index], true))
            && (self.includes(path) || self.may_include_at_or_below(path))
    }

    pub(crate) fn is_excluded(&self, path: &str, is_directory: bool) -> bool {
        if is_transfer_staging_file(path) || path
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(".projectsync"))
        {
            return true;
        }
        let path = path.trim_matches('/');
        self.excludes.is_match(path)
            || (is_directory && self.excludes.is_match(&format!("{path}/")))
    }
}

#[cfg(all(test, windows))]
pub fn scan_local(root: &Path, rules: &[SyncRuleDto]) -> AppResult<Vec<LocalEntry>> {
    scan_local_cached(root, rules, &[])
}

pub async fn scan_local_async(root: &Path, rules: &[SyncRuleDto]) -> AppResult<Vec<LocalEntry>> {
    scan_local_cached_excluding_async(root, rules, &[], &HashSet::new()).await
}

pub async fn scan_local_cached_excluding_async(
    root: &Path,
    rules: &[SyncRuleDto],
    cache: &[crate::domain::BaselineEntry],
    excluded_paths: &HashSet<String>,
) -> AppResult<Vec<LocalEntry>> {
    let root = root.to_owned();
    let rules = rules.to_vec();
    let cache = cache.to_vec();
    let excluded_paths = excluded_paths.clone();
    tokio::task::spawn_blocking(move || scan_local_cached_excluding(&root, &rules, &cache, &excluded_paths))
        .await
        .map_err(|error| AppError::new("LOCAL_SCAN_FAILED", format!("本地扫描任务失败：{error}")))?
}

#[cfg(all(test, windows))]
pub fn scan_local_cached(
    root: &Path,
    rules: &[SyncRuleDto],
    cache: &[crate::domain::BaselineEntry],
) -> AppResult<Vec<LocalEntry>> {
    scan_local_cached_excluding(root, rules, cache, &HashSet::new())
}

pub fn scan_local_cached_excluding(
    root: &Path,
    rules: &[SyncRuleDto],
    cache: &[crate::domain::BaselineEntry],
    excluded_paths: &HashSet<String>,
) -> AppResult<Vec<LocalEntry>> {
    let rule_engine = RuleEngine::compile(rules)?;
    let cache = cache
        .iter()
        .filter_map(|entry| {
            entry
                .local_hash
                .as_deref()
                .map(|hash| (entry.path_key.as_str(), (entry, hash)))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let mut entries = Vec::new();
    walk_local_files(root, &[&rule_engine], excluded_paths, |relative, key, absolute, meta| {
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or_default();
        let hash = match cache.get(key.as_str()) {
            Some((old, hash)) if old.local_size == meta.len() && old.local_mtime_ns == modified => {
                (*hash).to_owned()
            }
            _ => hash_file(absolute)?,
        };
        entries.push(LocalEntry {
            relative_path: relative,
            path_key: key,
            absolute_path: absolute.to_path_buf(),
            hash,
            size: meta.len(),
            mtime_ns: modified,
        });
        Ok(())
    })?;
    Ok(entries)
}

pub async fn preview_local_rule_impact(
    root: PathBuf,
    old_rules: Vec<SyncRuleDto>,
    new_rules: Vec<SyncRuleDto>,
    excluded_paths: HashSet<String>,
) -> AppResult<crate::domain::RuleImpactDto> {
    tokio::task::spawn_blocking(move || {
        let old = RuleEngine::compile(&old_rules)?;
        let new = RuleEngine::compile(&new_rules)?;
        let mut impact = crate::domain::RuleImpactDto {
            newly_included: Vec::new(),
            newly_excluded: Vec::new(),
            unchanged: 0,
        };
        walk_local_files(&root, &[&old, &new], &excluded_paths, |path, _, _, _| {
            match (old.includes(&path), new.includes(&path)) {
                (false, true) => impact.newly_included.push(path),
                (true, false) => impact.newly_excluded.push(path),
                (true, true) => impact.unchanged += 1,
                (false, false) => {}
            }
            Ok(())
        })?;
        impact.newly_included.sort();
        impact.newly_excluded.sort();
        Ok(impact)
    })
    .await
    .map_err(|error| AppError::new("LOCAL_SCAN_FAILED", format!("规则预览扫描失败：{error}")))?
}

#[tokio::test]
async fn rule_impact_counts_added_removed_and_unchanged_paths() {
    use crate::domain::RuleType::Include;
    let root = std::env::temp_dir().join(format!("projectsync-rule-impact-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&root).await.unwrap();
    for file in ["old.txt", "new.md", "shared.md", "tracked.md"] {
        tokio::fs::write(root.join(file), "contents").await.unwrap();
    }
    let rule = |pattern: &str| SyncRuleDto {
        id: None, rule_type: Include, pattern: pattern.into(), priority: 0, enabled: true,
    };
    let impact = preview_local_rule_impact(
        root.clone(),
        vec![rule("old.txt"), rule("shared.md")],
        vec![rule("*.md")],
        HashSet::from([path_key("tracked.md")]),
    ).await.unwrap();
    assert_eq!(impact.newly_included, ["new.md"]);
    assert_eq!(impact.newly_excluded, ["old.txt"]);
    assert_eq!(impact.unchanged, 1);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

fn walk_local_files(
    root: &Path,
    engines: &[&RuleEngine],
    excluded_paths: &HashSet<String>,
    mut visit: impl FnMut(String, String, &Path, fs::Metadata) -> AppResult<()>,
) -> AppResult<()> {
    let root = fs::canonicalize(root)
        .map_err(|e| AppError::new("LOCAL_ROOT_INVALID", format!("无法访问本地同步目录：{e}")))?;
    if !root.is_dir() {
        return Err(AppError::new("LOCAL_ROOT_INVALID", "本地同步路径不是目录"));
    }
    let mut case_names = std::collections::HashMap::<String, String>::new();
    let mut walker = WalkDir::new(&root)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    while let Some(walk) = walker.next() {
        let item = walk.map_err(|error| {
            let location = error
                .path()
                .and_then(|path| path.strip_prefix(&root).ok())
                .filter(|path| !path.as_os_str().is_empty())
                .map(|path| relative_scan_path(path))
                .unwrap_or_else(|| "项目根目录".into());
            let reason = error
                .io_error()
                .map_or_else(|| error.to_string(), ToString::to_string);
            incomplete_local_scan(&location, &reason)
        })?;
        if item.depth() == 0 {
            continue;
        }
        let relative = relative_scan_path(
            item.path()
                .strip_prefix(&root)
                .map_err(|_| incomplete_local_scan("项目根目录", "扫描结果越过了根目录"))?,
        );
        let file_type = item.file_type();
        if !engines.iter().any(|engine| {
            !engine.is_excluded(&relative, file_type.is_dir() || file_type.is_symlink())
                && engine.may_include_at_or_below(&relative)
        })
            || excluded_paths.contains(&path_key(&relative))
            || (file_type.is_file() && is_generated_conflict_copy(&relative))
        {
            if file_type.is_dir() && !file_type.is_symlink() {
                walker.skip_current_dir();
            }
            continue;
        }
        let meta = fs::symlink_metadata(item.path()).map_err(|error| {
            incomplete_local_scan(&relative, &format!("无法读取文件属性：{error}"))
        })?;
        if meta.file_type().is_symlink() || is_reparse_point(&meta) {
            return Err(incomplete_local_scan(
                &relative,
                "检测到符号链接或重解析点。若无需同步此路径，请将它加入排除规则",
            ));
        }
        if !meta.is_file() {
            continue;
        }
        let relative = validate_relative_path(&relative)?;
        if !engines.iter().any(|engine| engine.includes(&relative)) {
            continue;
        }
        let key = path_key(&relative);
        if let Some(existing) = case_names.insert(key.clone(), relative.clone()) {
            return Err(AppError::new(
                "CASE_COLLISION",
                format!("本地文件名不区分大小写时发生冲突：{existing} / {relative}"),
            ));
        }
        visit(relative, key, item.path(), meta)?;
    }
    Ok(())
}

fn relative_scan_path(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn incomplete_local_scan(path: &str, reason: &str) -> AppError {
    AppError::new(
        "SCAN_INCOMPLETE",
        format!("本地扫描在「{path}」停止：{reason}。为避免误判删除，本轮同步已停止。"),
    )
}

#[cfg(all(test, windows))]
#[test]
fn local_scan_only_blocks_junctions_that_can_affect_sync() {
    let root = std::env::temp_dir().join(format!("projectsync-junction-{}", uuid::Uuid::new_v4()));
    let parent = root.join("tools");
    let junction = parent.join("sdk");
    let target = root.join("target");
    fs::create_dir_all(&parent).unwrap();
    fs::create_dir(&target).unwrap();
    let created = std::process::Command::new("pwsh")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "New-Item -ItemType Junction -Path $env:PSYNC_TEST_LINK -Target $env:PSYNC_TEST_TARGET -ErrorAction Stop | Out-Null",
        ])
        .env("PSYNC_TEST_LINK", &junction)
        .env("PSYNC_TEST_TARGET", &target)
        .output()
        .unwrap();
    assert!(created.status.success(), "{}", String::from_utf8_lossy(&created.stderr));
    let document = root.join("README.md");
    fs::write(&document, b"content").unwrap();
    let docs_dir = root.join("docs");
    let nested_doc = docs_dir.join("guide.md");
    fs::create_dir(&docs_dir).unwrap();
    fs::write(&nested_doc, b"guide").unwrap();
    let blocked = scan_local(&root, &[]).err();
    let include = |pattern: &str| SyncRuleDto {
        id: None,
        rule_type: crate::domain::RuleType::Include,
        pattern: pattern.into(),
        priority: 100,
        enabled: true,
    };
    let docs_only = scan_local(&root, &[include("docs/**"), include("*.md")]);
    let nested = scan_local(&root, &[include("tools/*/README.md")]).err();
    let recursive = scan_local(&root, &[include("**/*.md")]).err();
    let alternate = scan_local(&root, &[include("{docs,tools}/**")]).err();
    let unblocked = scan_local(
        &root,
        &[SyncRuleDto {
            id: None,
            rule_type: crate::domain::RuleType::Exclude,
            pattern: "tools/sdk".into(),
            priority: 100,
            enabled: true,
        }],
    );
    fs::remove_dir(junction).unwrap();
    fs::remove_dir(parent).unwrap();
    fs::remove_dir(target).unwrap();
    fs::remove_file(document).unwrap();
    fs::remove_file(nested_doc).unwrap();
    fs::remove_dir(docs_dir).unwrap();
    fs::remove_dir(root).unwrap();
    let blocked = blocked.expect("an unexcluded junction must block sync");
    assert_eq!(blocked.code, "SCAN_INCOMPLETE");
    assert!(blocked.message.contains("tools/sdk"));
    for result in [nested, recursive, alternate] {
        assert_eq!(result.unwrap().code, "SCAN_INCOMPLETE");
    }
    let docs = docs_only.unwrap();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0].relative_path, "README.md");
    assert_eq!(docs[1].relative_path, "docs/guide.md");
    let files = unblocked.unwrap();
    assert_eq!(files.len(), 2);
}

fn is_transfer_staging_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let Some(id) = name.strip_prefix(".projectsync-").and_then(|name| name.strip_suffix(".stage")) else {
        return false;
    };
    let id = ["ai-merge-", "resolve-", "keepboth-"].iter()
        .find_map(|prefix| id.strip_prefix(*prefix)).unwrap_or(id);
    id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
}

#[test]
fn transfer_staging_files_are_excluded_even_without_user_rules() {
    let engine = RuleEngine::compile(&[]).unwrap();
    assert!(!engine.includes("docs/.projectsync-72b6d85f-becf-475e-8952-233292209046.stage"));
    assert!(!engine.includes(".projectsync-ai-merge-72b6d85f-becf-475e-8952-233292209046.stage"));
    assert!(engine.includes(".projectsync-notes.stage"));
}

pub fn is_generated_conflict_copy(relative_path: &str) -> bool {
    let candidate = Path::new(relative_path);
    let Some(candidate_stem) = candidate.file_stem().and_then(|value| value.to_str()) else {
        return false;
    };
    let Some((source_stem, suffix)) = candidate_stem.rsplit_once(".conflict-") else {
        return false;
    };
    if source_stem.is_empty() {
        return false;
    }

    let parts = suffix.split('-').collect::<Vec<_>>();
    if parts.len() < 3 {
        return false;
    }
    let device = parts[..parts.len() - 2].join("-");
    let timestamp = parts[parts.len() - 2].as_bytes();
    let token = parts[parts.len() - 1];
    !device.is_empty()
        && device.len() <= 24
        && device
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || value == '-' || value == '_')
        && timestamp.len() == 16
        && timestamp[8] == b'T'
        && timestamp[15] == b'Z'
        && timestamp
            .iter()
            .enumerate()
            .all(|(index, value)| index == 8 || index == 15 || value.is_ascii_digit())
        && matches!(token.len(), 6 | 32)
        && token.chars().all(|value| value.is_ascii_hexdigit())
}

fn move_generated_conflict_copies_to_trash(
    root: &Path,
    data_dir: &Path,
    root_id: &str,
    rules: &[SyncRuleDto],
    excluded_paths: &HashSet<String>,
) -> AppResult<usize> {
    let root = fs::canonicalize(root).map_err(|error| {
        AppError::new(
            "LOCAL_ROOT_INVALID",
            format!("无法访问本地同步目录：{error}"),
        )
    })?;
    let engine = RuleEngine::compile(rules)?;
    let mut moved = 0;
    let mut walker = WalkDir::new(&root).follow_links(false).into_iter();
    while let Some(walk) = walker.next() {
        let entry = walk.map_err(|error| {
            AppError::new(
                "SCAN_INCOMPLETE",
                format!("清理冲突副本时扫描目录失败：{error}"),
            )
        })?;
        if entry.depth() == 0 {
            continue;
        }
        let relative = relative_scan_path(entry.path().strip_prefix(&root).map_err(|_| {
            AppError::new("LOCAL_PATH_INVALID", "冲突副本路径越过同步根目录")
        })?);
        let kind = entry.file_type();
        if kind.is_dir() {
            if engine.is_excluded(&relative, true)
                || !engine.may_include_at_or_below(&relative)
                || is_reparse_point(&fs::symlink_metadata(entry.path())?)
            {
                walker.skip_current_dir();
            }
            continue;
        }
        if !kind.is_file()
            || !is_generated_conflict_copy(&relative)
            || !engine.includes(&relative)
            || excluded_paths.contains(&path_key(&relative))
        {
            continue;
        }
        let target = ensure_safe_parent(&root, &relative)?;
        move_to_trash(data_dir, root_id, &relative, &target)?;
        moved += 1;
    }
    Ok(moved)
}

pub async fn move_generated_conflict_copies_to_trash_async(
    root: &Path,
    data_dir: &Path,
    root_id: &str,
    rules: &[SyncRuleDto],
    excluded_paths: &HashSet<String>,
) -> AppResult<usize> {
    let rules = rules.to_vec();
    let excluded_paths = excluded_paths.clone();
    let root = root.to_owned();
    let data_dir = data_dir.to_owned();
    let root_id = root_id.to_owned();
    tokio::task::spawn_blocking(move || move_generated_conflict_copies_to_trash(&root, &data_dir, &root_id, &rules, &excluded_paths))
        .await
        .map_err(|error| AppError::new("LOCAL_TRASH_FAILED", format!("历史冲突副本整理失败：{error}")))?
}

#[test]
fn conflict_copy_cleanup_respects_project_scope() {
    let base = std::env::temp_dir().join(format!("projectsync-cleanup-{}", uuid::Uuid::new_v4()));
    let root = base.join("project");
    let file = "notes.conflict-device-20261105T162413Z-94db68.md";
    let kept = [format!("tmp/{file}"), format!("docs/excluded/{file}"), format!("docs/tracked/{file}")];
    let cleaned = format!("docs/{file}");
    for path in kept.iter().chain(std::iter::once(&cleaned)) {
        let target = root.join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, "contents").unwrap();
    }
    let rule = |rule_type, pattern: &str| SyncRuleDto {
        id: None, rule_type, pattern: pattern.into(), priority: 0, enabled: true,
    };
    use crate::domain::RuleType::{Exclude, Include};
    let rules = [rule(Include, "docs/**"), rule(Exclude, "docs/excluded/**")];
    let excluded = HashSet::from([path_key(&kept[2])]);
    assert_eq!(move_generated_conflict_copies_to_trash(&root, &base, "r", &rules, &excluded).unwrap(), 1);
    assert!(!root.join(cleaned).exists());
    assert!(kept.iter().all(|path| root.join(path).exists()));
    fs::remove_dir_all(base).unwrap();
}

pub fn hash_file(path: &Path) -> AppResult<String> {
    let mut file = File::open(path)
        .map_err(|e| AppError::new("LOCAL_FILE_READ", format!("无法读取文件：{e}")))?;
    hash_reader(&mut file)
}

pub async fn hash_file_async(path: &Path) -> AppResult<String> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || hash_file(&path))
        .await
        .map_err(|error| AppError::new("LOCAL_FILE_READ", format!("计算文件摘要失败：{error}")))?
}

fn hash_reader(reader: &mut impl Read) -> AppResult<String> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0_u8; 128 * 1024];
    loop {
        let read = reader
            .read(&mut buf)
            .map_err(|e| AppError::new("LOCAL_FILE_READ", format!("计算文件摘要失败：{e}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

pub fn ensure_safe_parent(root: &Path, relative_path: &str) -> AppResult<PathBuf> {
    let root =
        fs::canonicalize(root).map_err(|e| AppError::new("LOCAL_ROOT_INVALID", e.to_string()))?;
    let target = resolve_local_path(&root, relative_path)?;
    let parent = target
        .parent()
        .ok_or_else(|| AppError::new("LOCAL_PATH_INVALID", "目标路径没有父目录"))?;
    let parent_rel = parent
        .strip_prefix(&root)
        .map_err(|_| AppError::new("LOCAL_PATH_INVALID", "目标父目录越过同步根目录"))?;
    let mut current = root.clone();
    for component in parent_rel.components() {
        let part = component.as_os_str();
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() || is_reparse_point(&meta) => {
                return Err(AppError::new(
                    "LOCAL_PATH_INVALID",
                    "同步目标路径中包含符号链接",
                ))
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(AppError::new(
                    "LOCAL_PATH_INVALID",
                    "同步目标父路径不是目录",
                ))
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(error) => return Err(AppError::new("LOCAL_PERMISSION_DENIED", error.to_string())),
        }
    }
    Ok(target)
}

pub async fn ensure_safe_parent_async(root: &Path, relative_path: &str) -> AppResult<PathBuf> {
    let root = root.to_owned();
    let relative_path = relative_path.to_owned();
    tokio::task::spawn_blocking(move || ensure_safe_parent(&root, &relative_path))
        .await
        .map_err(|error| AppError::new("LOCAL_PATH_INVALID", format!("准备本地目录失败：{error}")))?
}

pub fn atomic_replace(staging: &Path, target: &Path) -> AppResult<()> {
    atomic_commit(staging, target, true)
}

pub fn atomic_install_new(staging: &Path, target: &Path) -> AppResult<()> {
    atomic_commit(staging, target, false)
}

pub async fn atomic_install_new_async(staging: &Path, target: &Path) -> AppResult<()> {
    let staging = staging.to_owned();
    let target = target.to_owned();
    tokio::task::spawn_blocking(move || atomic_install_new(&staging, &target))
        .await
        .map_err(|error| AppError::new("LOCAL_REPLACE_FAILED", format!("提交本地文件失败：{error}")))?
}

pub async fn atomic_replace_if_unchanged_async(
    staging: &Path,
    target: &Path,
    expected_hash: &str,
) -> AppResult<()> {
    let staging = staging.to_owned();
    let target = target.to_owned();
    let expected_hash = expected_hash.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
        let mut original = options.open(&target).map_err(|error| {
            AppError::retryable("LOCAL_FILE_CHANGED", format!("无法确认本地原文件的当前状态：{error}"))
        })?;
        if hash_reader(&mut original)? != expected_hash {
            return Err(AppError::retryable("LOCAL_FILE_CHANGED", "本地文件在写入前发生变化；未覆盖"));
        }
        // Windows MoveFileExW cannot replace a target while this read handle
        // denies write sharing. Close it immediately before the rename; doing
        // both in one blocking job avoids an async scheduling gap.
        drop(original);
        atomic_replace(&staging, &target)
    }).await.map_err(|error| AppError::new("LOCAL_REPLACE_FAILED", format!("提交本地文件失败：{error}")))?
}

#[cfg(test)]
#[tokio::test]
async fn checked_replace_preserves_an_edited_original() {
    let dir = std::env::temp_dir().join(format!("projectsync-replace-test-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir(&dir).await.unwrap();
    let target = dir.join("notes.md");
    let stage = dir.join("stage");
    tokio::fs::write(&target, b"edited locally").await.unwrap();
    tokio::fs::write(&stage, b"remote version").await.unwrap();
    let expected = blake3::hash(b"earlier local version").to_hex().to_string();
    assert_eq!(atomic_replace_if_unchanged_async(&stage, &target, &expected).await.unwrap_err().code, "LOCAL_FILE_CHANGED");
    assert_eq!(tokio::fs::read(&target).await.unwrap(), b"edited locally");
    assert_eq!(tokio::fs::read(&stage).await.unwrap(), b"remote version");
    let current = blake3::hash(b"edited locally").to_hex().to_string();
    atomic_replace_if_unchanged_async(&stage, &target, &current).await.unwrap();
    assert_eq!(tokio::fs::read(&target).await.unwrap(), b"remote version");
    tokio::fs::remove_dir_all(&dir).await.unwrap();
}

#[cfg(test)]
#[test]
fn atomic_install_new_keeps_an_existing_target() {
    let dir = std::env::temp_dir().join(format!("projectsync-install-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&dir).unwrap();
    let stage = dir.join("staged");
    let target = dir.join("notes.txt");
    fs::write(&stage, b"remote copy").unwrap();
    fs::write(&target, b"local copy").unwrap();
    let result = atomic_install_new(&stage, &target);
    let local = fs::read(&target).unwrap();
    fs::remove_file(&target).unwrap();
    atomic_install_new(&stage, &target).unwrap();
    let restored = fs::read(&target).unwrap();
    fs::remove_file(&target).unwrap();
    fs::remove_dir(&dir).unwrap();
    assert!(result.is_err());
    assert_eq!(local, b"local copy");
    assert_eq!(restored, b"remote copy");
}

fn atomic_commit(staging: &Path, target: &Path, replace: bool) -> AppResult<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from = staging
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let to = target
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let flags = MOVEFILE_WRITE_THROUGH | if replace { MOVEFILE_REPLACE_EXISTING } else { 0 };
        let moved = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                flags,
            )
        };
        if moved == 0 {
            if !replace && std::io::Error::last_os_error().kind() == std::io::ErrorKind::AlreadyExists {
                return Err(AppError::new("LOCAL_FILE_CHANGED", "本地目标已存在，未覆盖"));
            }
            return Err(AppError::new(
                "LOCAL_REPLACE_FAILED",
                "原子替换本地文件失败；临时文件已保留",
            ));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if replace {
            fs::rename(staging, target)?;
        } else {
            fs::hard_link(staging, target).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AlreadyExists {
                    AppError::new("LOCAL_FILE_CHANGED", "本地目标已存在，未覆盖")
                } else {
                    AppError::from(error)
                }
            })?;
            let _ = fs::remove_file(staging);
        }
        Ok(())
    }
}

pub(crate) fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

pub fn move_to_trash(
    data_dir: &Path,
    root_id: &str,
    relative_path: &str,
    source: &Path,
) -> AppResult<PathBuf> {
    move_to_trash_checked(data_dir, root_id, relative_path, source, None)
}

fn move_to_trash_checked(
    data_dir: &Path,
    root_id: &str,
    relative_path: &str,
    source: &Path,
    expected_hash: Option<&str>,
) -> AppResult<PathBuf> {
    let safe = validate_relative_path(relative_path)?;
    let destination = data_dir
        .join("trash")
        .join(root_id)
        .join(format!(
            "{}-{}",
            crate::security::unix_ms(),
            uuid::Uuid::new_v4().simple()
        ))
        .join(safe);
    let parent = destination
        .parent()
        .ok_or_else(|| AppError::new("LOCAL_PATH_INVALID", "回收站路径无效"))?;
    fs::create_dir_all(parent)?;
    let mut input = open_for_recycle(source)?;
    let source_hash = hash_reader(&mut input)?;
    if expected_hash.is_some_and(|expected| expected != source_hash) {
        return Err(AppError::retryable("LOCAL_FILE_CHANGED", "回收前本地文件发生变化；原文件已保留"));
    }
    input
        .seek(SeekFrom::Start(0))
        .map_err(|e| AppError::new("LOCAL_TRASH_FAILED", e.to_string()))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&destination)
        .map_err(|e| AppError::new("LOCAL_TRASH_FAILED", format!("无法创建回收站副本：{e}")))?;
    if let Err(error) = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all()) {
        let _ = fs::remove_file(&destination);
        return Err(AppError::new(
            "LOCAL_TRASH_FAILED",
            format!("复制文件到回收站失败：{error}"),
        ));
    }
    if hash_file(&destination)? != source_hash {
        let _ = fs::remove_file(&destination);
        return Err(AppError::retryable(
            "LOCAL_FILE_CHANGED",
            "文件在移入回收站期间发生变化",
        ));
    }
    remove_recycled_source(&input, source).map_err(|e| {
        AppError::new(
            "LOCAL_TRASH_FAILED",
            format!("回收站副本已创建，但无法移除原文件：{e}"),
        )
    })?;
    drop(input);
    Ok(destination)
}

fn open_for_recycle(source: &Path) -> AppResult<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_SHARE_READ,
        };
        options.access_mode(FILE_GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(not(windows))]
    if fs::symlink_metadata(source)?.file_type().is_symlink() {
        return Err(AppError::new("LOCAL_PATH_INVALID", "回收站目标不是普通文件"));
    }
    let file = options.open(source).map_err(|error| {
        AppError::retryable("LOCAL_TRASH_FAILED", format!("无法独占待回收文件：{error}"))
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || is_reparse_point(&metadata) {
        return Err(AppError::new("LOCAL_PATH_INVALID", "回收站目标不是普通文件"));
    }
    Ok(file)
}

#[cfg(windows)]
fn remove_recycled_source(file: &File, _source: &Path) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, SetFileInformationByHandle, FILE_DISPOSITION_INFO,
    };

    let disposition = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // The handle is open with DELETE access and still denies rename and writes.
    let result = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            (&disposition as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&disposition) as u32,
        )
    };
    if result == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_recycled_source(_file: &File, source: &Path) -> std::io::Result<()> {
    fs::remove_file(source)
}

#[cfg(all(test, windows))]
#[test]
fn recycle_handle_prevents_concurrent_rename() {
    let base = std::env::temp_dir().join(format!("projectsync-recycle-handle-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&base).unwrap();
    let source = base.join("source.md");
    let renamed = base.join("renamed.md");
    fs::write(&source, "original").unwrap();
    let handle = open_for_recycle(&source).unwrap();
    let rename = fs::rename(&source, &renamed);
    drop(handle);
    assert!(rename.is_err());
    assert_eq!(fs::read_to_string(&source).unwrap(), "original");
    fs::remove_file(&source).unwrap();
    fs::remove_dir(&base).unwrap();
}

pub async fn move_to_trash_if_unchanged_async(data_dir: &Path, root_id: &str, relative_path: &str, source: &Path, expected_hash: &str) -> AppResult<PathBuf> {
    let data_dir = data_dir.to_owned();
    let root_id = root_id.to_owned();
    let relative_path = relative_path.to_owned();
    let source = source.to_owned();
    let expected_hash = expected_hash.to_owned();
    tokio::task::spawn_blocking(move || move_to_trash_checked(&data_dir, &root_id, &relative_path, &source, Some(&expected_hash)))
        .await.map_err(|error| AppError::new("LOCAL_TRASH_FAILED", format!("本地回收任务失败：{error}")))?
}

#[cfg(test)]
#[tokio::test]
async fn async_recycle_keeps_a_verified_copy_before_removing_the_original() {
    let dir = std::env::temp_dir().join(format!("projectsync-recycle-test-{}", uuid::Uuid::new_v4()));
    let source = dir.join("project").join("notes.md");
    tokio::fs::create_dir_all(source.parent().unwrap()).await.unwrap();
    let contents = vec![b'x'; 1024 * 1024];
    tokio::fs::write(&source, &contents).await.unwrap();
    let stale_hash = blake3::hash(b"outdated").to_hex().to_string();
    assert_eq!(move_to_trash_if_unchanged_async(&dir, "root", "notes.md", &source, &stale_hash).await.unwrap_err().code, "LOCAL_FILE_CHANGED");
    assert_eq!(tokio::fs::read(&source).await.unwrap(), contents);
    let current = blake3::hash(&contents).to_hex().to_string();
    let trash = move_to_trash_if_unchanged_async(&dir, "root", "notes.md", &source, &current).await.unwrap();
    assert!(!tokio::fs::try_exists(&source).await.unwrap());
    assert_eq!(tokio::fs::read(&trash).await.unwrap(), contents);
    tokio::fs::remove_dir_all(&dir).await.unwrap();
}

pub fn unique_conflict_path(original: &str, device_name: &str) -> AppResult<String> {
    let normalized = validate_relative_path(original)?;
    let source = Path::new(&normalized);
    let parent = source.parent().unwrap_or_else(|| Path::new(""));
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let extension = source
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let safe_device = device_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(24)
        .collect::<String>();
    let name = format!(
        "{stem}.conflict-{}-{}-{:.6}{extension}",
        if safe_device.is_empty() {
            "device"
        } else {
            &safe_device
        },
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        uuid::Uuid::new_v4().simple()
    );
    let path = parent.join(name).to_string_lossy().replace('\\', "/");
    validate_relative_path(&path)
}

pub fn copy_create_new(source: &Path, destination: &Path) -> AppResult<()> {
    let mut input = File::open(source)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| AppError::new("CONFLICT_COPY_FAILED", format!("无法创建唯一冲突副本：{e}")))?;
    if let Err(error) = std::io::copy(&mut input, &mut output)
        .and_then(|_| output.flush())
        .and_then(|_| output.sync_all())
    {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(AppError::new(
            "CONFLICT_COPY_FAILED",
            format!("冲突副本写入失败：{error}"),
        ));
    }
    Ok(())
}

pub fn copy_to_trash(
    data_dir: &Path,
    root_id: &str,
    relative_path: &str,
    label: &str,
    source: &Path,
) -> AppResult<PathBuf> {
    let safe_relative = validate_relative_path(relative_path)?;
    let safe_label = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect::<String>();
    let destination = data_dir
        .join("trash")
        .join(root_id)
        .join(format!(
            "{}-{}",
            crate::security::unix_ms(),
            uuid::Uuid::new_v4().simple()
        ))
        .join(if safe_label.is_empty() {
            "backup"
        } else {
            &safe_label
        })
        .join(safe_relative);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let source_hash = hash_file(source)?;
    copy_create_new(source, &destination)?;
    if hash_file(&destination)? != source_hash {
        let _ = fs::remove_file(&destination);
        return Err(AppError::retryable(
            "LOCAL_FILE_CHANGED",
            "文件在备份到回收站期间发生变化",
        ));
    }
    Ok(destination)
}

pub async fn copy_to_trash_async(data_dir: &Path, root_id: &str, relative_path: &str, label: &str, source: &Path) -> AppResult<PathBuf> {
    let data_dir = data_dir.to_owned();
    let root_id = root_id.to_owned();
    let relative_path = relative_path.to_owned();
    let label = label.to_owned();
    let source = source.to_owned();
    tokio::task::spawn_blocking(move || copy_to_trash(&data_dir, &root_id, &relative_path, &label, &source))
        .await.map_err(|error| AppError::new("LOCAL_TRASH_FAILED", format!("本地备份任务失败：{error}")))?
}

#[cfg(test)]
mod rule_tests {
    use super::*;
    use crate::domain::RuleType;

    fn rule(kind: RuleType, pattern: &str) -> SyncRuleDto {
        SyncRuleDto {
            id: None,
            rule_type: kind,
            pattern: pattern.into(),
            enabled: true,
            priority: 0,
        }
    }

    #[test]
    fn exclusion_of_directories_applies_to_files_at_any_depth() {
        for pattern in ["**/node_modules/**", "node_modules"] {
            let engine = RuleEngine::compile(&[rule(RuleType::Exclude, pattern)]).unwrap();
            assert!(!engine.includes("node_modules/package/index.js"));
        }
        let engine = RuleEngine::compile(&[rule(RuleType::Exclude, "**/node_modules/**")]).unwrap();
        assert!(!engine.includes("apps/web/node_modules/package/index.js"));
        assert!(engine.includes("apps/web/src/index.js"));
    }

    #[test]
    fn selective_rules_include_root_and_nested_documents_but_exclude_dependencies() {
        let engine = RuleEngine::compile(&[
            rule(RuleType::Include, "**/*.md"),
            rule(RuleType::Exclude, "**/node_modules/**"),
        ])
        .unwrap();
        assert!(engine.includes("README.md"));
        assert!(engine.includes("docs/guide.md"));
        assert!(!engine.includes("src/main.rs"));
        assert!(!engine.includes("node_modules/pkg/README.md"));
        assert!(!engine.includes(".projectsync/state.md"));
    }
}
