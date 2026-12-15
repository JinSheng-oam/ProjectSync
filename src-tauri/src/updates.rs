use crate::{
    domain::{api, ApiResult, AppError, AppResult},
    filesystem::atomic_install_new_async,
    security::unix_ms,
    storage::Database,
};
use reqwest::{redirect::Policy, Client, Response, StatusCode};
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, process::Command, sync::Arc, time::Duration};
use tauri::{ipc::Channel, AppHandle, Emitter, Manager, State};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Notify},
    time::Instant,
};
use url::Url;

const REPOSITORY: &str = "JinSheng-oam/ProjectSync";
const AUTO_CHECK_KEY: &str = "autoCheckForUpdates";
const PROXY_MODE_KEY: &str = "updateProxyMode";
const PROXY_URL_KEY: &str = "updateProxyUrl";
const AUTO_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_METADATA: usize = 2 * 1024 * 1024;
const MAX_INSTALLER: u64 = 512 * 1024 * 1024;
const UPDATE_EVENT: &str = "app://update-state";

#[derive(Clone)]
pub(crate) struct AppUpdates {
    inner: Arc<UpdateService>,
}

struct UpdateService {
    db: Database,
    current: Version,
    client: Mutex<Client>,
    state: Mutex<UpdateSnapshot>,
    last_attempt: Mutex<Option<Instant>>,
    checking: Mutex<()>,
    downloading: Mutex<()>,
    wake: Notify,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateSnapshot {
    current_version: String,
    automatic: bool,
    checked_at: Option<i64>,
    checking: bool,
    proxy_mode: String,
    proxy_url: String,
    result: UpdateResult,
}

#[derive(Clone, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum UpdateResult {
    Idle,
    Current,
    NoRelease,
    MissingInstaller {
        version: String,
    },
    Available {
        version: String,
        installers: Vec<Installer>,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Serialize)]
struct Installer {
    name: String,
    size: u64,
    #[serde(skip)]
    sha256: [u8; 32],
    #[serde(skip)]
    url: Url,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

#[derive(Clone, Serialize)]
pub(crate) struct DownloadProgress {
    received: u64,
    total: u64,
}

impl AppUpdates {
    pub(crate) async fn new(db: Database, current: Version) -> AppResult<Self> {
        let automatic = db.setting(AUTO_CHECK_KEY).await?.as_deref() != Some("false");
        let proxy_mode = db
            .setting(PROXY_MODE_KEY)
            .await?
            .filter(|mode| matches!(mode.as_str(), "system" | "manual" | "off"))
            .unwrap_or_else(|| "system".into());
        let proxy_url = db.setting(PROXY_URL_KEY).await?.unwrap_or_default();
        let client = build_client(&current, &proxy_mode, &proxy_url)?;
        let state = UpdateSnapshot {
            current_version: current.to_string(),
            automatic,
            checked_at: None,
            checking: false,
            proxy_mode,
            proxy_url,
            result: UpdateResult::Idle,
        };
        Ok(Self {
            inner: Arc::new(UpdateService {
                db,
                current,
                client: Mutex::new(client),
                state: Mutex::new(state),
                last_attempt: Mutex::new(None),
                checking: Mutex::new(()),
                downloading: Mutex::new(()),
                wake: Notify::new(),
            }),
        })
    }

    pub(crate) fn start_background(&self, app: AppHandle) {
        let updates = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            loop {
                updates.check(&app, false).await;
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                    _ = updates.inner.wake.notified() => {}
                }
            }
        });
    }

    async fn check(&self, app: &AppHandle, manual: bool) -> UpdateSnapshot {
        let service = &self.inner;
        let Ok(_check) = service.checking.try_lock() else {
            return service.state.lock().await.clone();
        };
        {
            let mut last_attempt = service.last_attempt.lock().await;
            let mut state = service.state.lock().await;
            if !manual
                && (!state.automatic || last_attempt.is_some_and(|at| at.elapsed() < AUTO_INTERVAL))
            {
                return state.clone();
            }
            *last_attempt = Some(Instant::now());
            state.checking = true;
            let _ = app.emit(UPDATE_EVENT, &*state);
        }

        let client = service.client.lock().await.clone();
        let result = fetch_release(&client, &service.current)
            .await
            .unwrap_or_else(|error| UpdateResult::Failed {
                message: error.message,
            });
        let mut state = service.state.lock().await;
        state.checking = false;
        state.checked_at = Some(unix_ms());
        state.result = result;
        let _ = app.emit(UPDATE_EVENT, &*state);
        state.clone()
    }

    async fn set_automatic(
        &self,
        enabled: bool,
        on_change: impl FnOnce(&UpdateSnapshot),
    ) -> AppResult<()> {
        let mut state = self.inner.state.lock().await;
        self.inner
            .db
            .set_setting(AUTO_CHECK_KEY, if enabled { "true" } else { "false" })
            .await?;
        state.automatic = enabled;
        on_change(&state);
        if enabled {
            self.inner.wake.notify_one();
        }
        Ok(())
    }

    async fn set_proxy(&self, app: &AppHandle, mode: String, url: String) -> AppResult<UpdateSnapshot> {
        let service = &self.inner;
        let mode = match mode.as_str() {
            "system" | "off" => mode,
            "manual" => "manual".to_string(),
            _ => {
                return Err(AppError::new(
                    "UPDATE_PROXY_INVALID",
                    "不支持的代理模式",
                ))
            }
        };
        let url = if mode == "manual" {
            normalize_proxy_url(&url)?
        } else {
            url.trim().to_string()
        };
        let client = build_client(&service.current, &mode, &url)?;
        service.db.set_setting(PROXY_MODE_KEY, &mode).await?;
        service.db.set_setting(PROXY_URL_KEY, &url).await?;
        *service.client.lock().await = client;
        let mut state = service.state.lock().await;
        state.proxy_mode = mode;
        state.proxy_url = url;
        let snapshot = state.clone();
        drop(state);
        let _ = app.emit(UPDATE_EVENT, &snapshot);
        Ok(snapshot)
    }

    async fn download(
        &self,
        directory: &Path,
        version: &str,
        name: &str,
        progress: Channel<DownloadProgress>,
    ) -> AppResult<String> {
        let service = &self.inner;
        let _download = service
            .downloading
            .try_lock()
            .map_err(|_| AppError::new("UPDATE_BUSY", "已有安装包正在下载"))?;
        let installer = match &service.state.lock().await.result {
            UpdateResult::Available {
                version: available,
                installers,
            } if available == version => installers.iter().find(|item| item.name == name).cloned(),
            _ => None,
        }
        .ok_or_else(|| AppError::new("UPDATE_STALE", "可下载的版本已变化，请重新检查更新"))?;

        let client = service.client.lock().await.clone();
        save_installer(&client, &installer, directory, |received| {
            let _ = progress.send(DownloadProgress {
                received,
                total: installer.size,
            });
        })
        .await
        .map(|path| path.to_string_lossy().into_owned())
    }

    async fn install(&self, app: &AppHandle, path: &Path) -> AppResult<()> {
        let service = &self.inner;
        let installer = {
            let state = service.state.lock().await;
            let UpdateResult::Available { installers, .. } = &state.result else {
                return Err(AppError::new(
                    "UPDATE_STALE",
                    "可更新的版本已变化，请重新检查更新",
                ));
            };
            match_downloaded_installer(path, installers).cloned()
        };
        let installer = installer.ok_or_else(|| {
            AppError::new(
                "UPDATE_INSTALLER_MISMATCH",
                "安装包与当前下载的更新不一致，请重新下载",
            )
        })?;
        let bytes = tokio::fs::read(path).await?;
        if bytes.len() as u64 != installer.size {
            return Err(AppError::new(
                "UPDATE_INTEGRITY_FAILED",
                "安装包大小与发布信息不一致，请重新下载",
            ));
        }
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        if sha256 != installer.sha256 {
            return Err(AppError::new(
                "UPDATE_INTEGRITY_FAILED",
                "安装包 SHA-256 校验失败，请重新下载",
            ));
        }
        let executable = std::env::current_exe()
            .map_err(|error| AppError::new("UPDATE_INSTALL_PATH", error.to_string()))?;
        launch_installer(path, &executable)?;
        app.exit(0);
        Ok(())
    }
}

async fn save_installer(
    client: &Client,
    installer: &Installer,
    directory: &Path,
    progress: impl FnMut(u64),
) -> AppResult<std::path::PathBuf> {
    tokio::fs::create_dir_all(directory).await?;
    let staging = directory.join(format!(".projectsync-update-{}.part", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .await?;
    let result = async {
        let response = client
            .get(installer.url.clone())
            .timeout(Duration::from_secs(15 * 60))
            .send()
            .await
            .map_err(network_error)?;
        write_verified_installer(response, installer, &mut file, progress).await
    }
    .await;
    drop(file);
    let result = async {
        result?;
        let destination = directory.join(&installer.name);
        match atomic_install_new_async(&staging, &destination).await {
            Ok(()) => Ok(destination),
            Err(error) if error.code == "LOCAL_FILE_CHANGED" => {
                let (stem, extension) = installer
                    .name
                    .rsplit_once('.')
                    .expect("validated installer name");
                let suffix = uuid::Uuid::new_v4().simple().to_string();
                let unique = directory.join(format!("{stem}-{}.{extension}", &suffix[..8]));
                atomic_install_new_async(&staging, &unique).await?;
                Ok(unique)
            }
            Err(error) => Err(error),
        }
    }
    .await;
    let _ = tokio::fs::remove_file(staging).await;
    result
}

/// 只接受本次检查记录过的安装包（允许保存时附加的 8 位十六进制后缀）。
fn match_downloaded_installer<'a>(
    path: &Path,
    installers: &'a [Installer],
) -> Option<&'a Installer> {
    let name = path.file_name()?.to_str()?;
    let extension = path.extension()?.to_str()?;
    if !extension.eq_ignore_ascii_case("exe") && !extension.eq_ignore_ascii_case("msi") {
        return None;
    }
    let unsuffixed = strip_unique_suffix(name);
    installers.iter().find(|installer| {
        installer.name == name || unsuffixed.as_deref() == Some(installer.name.as_str())
    })
}

fn strip_unique_suffix(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    let (base, suffix) = stem.rsplit_once('-')?;
    (suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| format!("{base}.{extension}"))
}

/// 静默安装后重启新版：安装器必须脱离本进程运行，否则应用退出会中断安装。
fn launch_installer(installer: &Path, executable: &Path) -> AppResult<()> {
    let script = restart_command(installer, executable);
    // 直接用命令行而不是 .cmd 文件：批处理文件按 ANSI 解码，中文路径会被写坏。
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("cmd");
        command.raw_arg(format!("/c {script}"));
        command.creation_flags(0x0800_0000);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| AppError::new("UPDATE_INSTALL_LAUNCH", error.to_string()))
}

fn restart_command(installer: &Path, executable: &Path) -> String {
    let silent = if installer
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("msi"))
    {
        format!(
            "start \"\" /wait msiexec /i \"{}\" /quiet /norestart",
            installer.display()
        )
    } else {
        format!("start \"\" /wait \"{}\" /S", installer.display())
    };
    format!("{silent} & start \"\" \"{}\"", executable.display())
}

async fn fetch_release(client: &Client, current: &Version) -> AppResult<UpdateResult> {
    let response = client
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(network_error)?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(UpdateResult::NoRelease);
    }
    let mut response = response.error_for_status().map_err(network_error)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if body.len() + chunk.len() > MAX_METADATA {
            return Err(AppError::new(
                "UPDATE_INVALID_RELEASE",
                "更新信息超过允许大小",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    let release = serde_json::from_slice::<Release>(&body)
        .map_err(|_| AppError::new("UPDATE_INVALID_RELEASE", "无法读取 GitHub 发布信息"))?;
    let architecture = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        other => other,
    };
    select_installers(release, current, architecture)
}

/// 更新客户端只使用本应用自己的代理设置：系统代理、手动地址或直连。
/// 环境变量代理仍由 reqwest 默认行为处理，不受这里影响。
fn build_client(current: &Version, proxy_mode: &str, proxy_url: &str) -> AppResult<Client> {
    let mut builder = Client::builder()
        .user_agent(format!("ProjectSync/{current}"))
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || !allowed_redirect(attempt.url()) {
                attempt.error("unexpected update download redirect")
            } else {
                attempt.follow()
            }
        }));
    match proxy_mode {
        // 「不使用代理」要连环境变量代理也一并忽略，否则 reqwest 仍会读 HTTP_PROXY。
        "off" => builder = builder.no_proxy(),
        _ => {
            if let Some(proxy) = update_proxy(proxy_mode, proxy_url) {
                builder = builder.proxy(proxy);
            }
        }
    }
    builder
        .build()
        .map_err(|error| AppError::new("UPDATE_CLIENT_FAILED", error.to_string()))
}

fn update_proxy(mode: &str, url: &str) -> Option<reqwest::Proxy> {
    let proxy_url = match mode {
        "off" => return None,
        "manual" => normalize_proxy_url(url).ok()?,
        _ => system_proxy_url()?,
    };
    reqwest::Proxy::all(&proxy_url).ok()
}

#[cfg(windows)]
fn system_proxy_url() -> Option<String> {
    use winreg::{
        enums::{HKEY_CURRENT_USER, KEY_READ},
        RegKey,
    };
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey_with_flags(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings",
            KEY_READ,
        )
        .ok()?;
    let enabled: u32 = key.get_value("ProxyEnable").ok()?;
    if enabled == 0 {
        return None;
    }
    let server: String = key.get_value("ProxyServer").ok()?;
    parse_proxy_server(&server)
}

#[cfg(not(windows))]
fn system_proxy_url() -> Option<String> {
    None
}

/// Windows 的 ProxyServer 可能是 `host:port`，也可能按协议写成
/// `http=host:port;https=host:port`；统一取 http 代理。
fn parse_proxy_server(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let candidate = if value.contains('=') {
        value
            .split(';')
            .filter_map(|entry| entry.split_once('='))
            .find(|(scheme, _)| scheme.trim().eq_ignore_ascii_case("http"))
            .map(|(_, proxy)| proxy.trim())?
    } else {
        value
    };
    normalize_proxy_url(candidate).ok()
}

/// 校验并规范化代理地址：允许省略 `http://`，只接受 http / https 代理。
fn normalize_proxy_url(value: &str) -> AppResult<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(AppError::new(
            "UPDATE_PROXY_INVALID",
            "请输入代理地址，例如 http://127.0.0.1:7890",
        ));
    }
    let candidate = if value.contains("://") {
        value.to_string()
    } else {
        format!("http://{value}")
    };
    let url = Url::parse(&candidate)
        .map_err(|_| AppError::new("UPDATE_PROXY_INVALID", "代理地址格式不正确"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(AppError::new(
            "UPDATE_PROXY_INVALID",
            "仅支持 HTTP 或 HTTPS 代理",
        ));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(AppError::new("UPDATE_PROXY_INVALID", "代理地址缺少主机名"));
    }
    Ok(candidate)
}

fn select_installers(
    release: Release,
    current: &Version,
    architecture: &str,
) -> AppResult<UpdateResult> {
    if release.draft || release.prerelease {
        return Ok(UpdateResult::NoRelease);
    }
    let version = Version::parse(
        release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name),
    )
    .map_err(|_| AppError::new("UPDATE_INVALID_VERSION", "GitHub 发布标签不是有效的版本号"))?;
    if !version.pre.is_empty() {
        return Ok(UpdateResult::NoRelease);
    }
    if !version.cmp_precedence(current).is_gt() {
        return Ok(UpdateResult::Current);
    }
    let expected_names = [
        format!("ProjectSync_{version}_{architecture}-setup.exe"),
        format!("ProjectSync_{version}_{architecture}_en-US.msi"),
    ];
    let mut installers = Vec::new();
    for name in expected_names {
        let Some(asset) = release.assets.iter().find(|asset| {
            asset.name == name
                && asset.state == "uploaded"
                && (1..=MAX_INSTALLER).contains(&asset.size)
        }) else {
            continue;
        };
        let Some(sha256) = asset.digest.as_deref().and_then(parse_sha256) else {
            continue;
        };
        let mut url = Url::parse(&format!(
            "https://github.com/{REPOSITORY}/releases/download/"
        ))
        .expect("static GitHub URL");
        url.path_segments_mut()
            .expect("GitHub URL has path")
            .pop_if_empty()
            .push(&release.tag_name)
            .push(&name);
        installers.push(Installer {
            name,
            size: asset.size,
            sha256,
            url,
        });
    }
    let version = version.to_string();
    if installers.is_empty() {
        Ok(UpdateResult::MissingInstaller { version })
    } else {
        Ok(UpdateResult::Available {
            version,
            installers,
        })
    }
}

fn parse_sha256(digest: &str) -> Option<[u8; 32]> {
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn allowed_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
        )
}

async fn write_verified_installer(
    response: Response,
    installer: &Installer,
    file: &mut tokio::fs::File,
    mut progress: impl FnMut(u64),
) -> AppResult<()> {
    let mut response = response.error_for_status().map_err(network_error)?;
    if response.status() != StatusCode::OK {
        return Err(AppError::new(
            "UPDATE_DOWNLOAD_FAILED",
            "GitHub 未返回完整安装包",
        ));
    }
    let invalid = || {
        AppError::new(
            "UPDATE_INTEGRITY_FAILED",
            "安装包大小或 SHA-256 校验失败，请重新下载",
        )
    };
    if response
        .content_length()
        .is_some_and(|length| length != installer.size)
    {
        return Err(invalid());
    }
    let mut hasher = Sha256::new();
    let mut received = 0;
    let mut reported = 0;
    progress(0);
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        received += chunk.len() as u64;
        if received > installer.size {
            return Err(invalid());
        }
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
        if received - reported >= 256 * 1024 || received == installer.size {
            progress(received);
            reported = received;
        }
    }
    let sha256: [u8; 32] = hasher.finalize().into();
    if received != installer.size || sha256 != installer.sha256 {
        return Err(invalid());
    }
    file.sync_all().await?;
    Ok(())
}

fn network_error(error: reqwest::Error) -> AppError {    let message = match error.status() {
        Some(StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS) => {
            "GitHub 暂时限制访问，请稍后重试".into()
        }
        Some(status) => format!("GitHub 返回 HTTP {}", status.as_u16()),
        None if error.is_timeout() => "连接 GitHub 超时，请检查网络后重试".into(),
        None => "无法从 GitHub 获取更新，请检查网络后重试".into(),
    };
    AppError::retryable("UPDATE_NETWORK_ERROR", message)
}

#[tauri::command]
pub(crate) async fn get_update_state(updates: State<'_, AppUpdates>) -> ApiResult<UpdateSnapshot> {
    Ok(updates.inner.state.lock().await.clone())
}

#[tauri::command]
pub(crate) async fn check_app_update(
    app: AppHandle,
    updates: State<'_, AppUpdates>,
) -> ApiResult<UpdateSnapshot> {
    Ok(updates.check(&app, true).await)
}

#[tauri::command]
pub(crate) async fn set_auto_update_check(
    app: AppHandle,
    updates: State<'_, AppUpdates>,
    enabled: bool,
) -> ApiResult<()> {
    api(updates
        .set_automatic(enabled, |state| {
            let _ = app.emit(UPDATE_EVENT, state);
        })
        .await)
}

#[tauri::command]
pub(crate) async fn set_update_proxy(
    app: AppHandle,
    updates: State<'_, AppUpdates>,
    mode: String,
    url: String,
) -> ApiResult<UpdateSnapshot> {
    api(updates.set_proxy(&app, mode, url).await)
}

#[tauri::command]
pub(crate) async fn download_app_update(
    app: AppHandle,
    updates: State<'_, AppUpdates>,
    version: String,
    name: String,
    progress: Channel<DownloadProgress>,
) -> ApiResult<String> {
    api(async {
        let directory = app
            .path()
            .download_dir()
            .map_err(|_| AppError::new("UPDATE_DOWNLOAD_PATH", "无法找到 Windows 下载目录"))?;
        updates
            .download(&directory, &version, &name, progress)
            .await
    }
    .await)
}

#[tauri::command]
pub(crate) async fn install_app_update(
    app: AppHandle,
    updates: State<'_, AppUpdates>,
    path: String,
) -> ApiResult<()> {
    api(async {
        let directory = app
            .path()
            .download_dir()
            .map_err(|_| AppError::new("UPDATE_DOWNLOAD_PATH", "无法找到 Windows 下载目录"))?;
        let canonical = std::fs::canonicalize(&path).map_err(|_| {
            AppError::new(
                "UPDATE_INSTALLER_MISSING",
                "安装包已被移动或删除，请重新下载",
            )
        })?;
        let directory = std::fs::canonicalize(&directory)
            .map_err(|_| AppError::new("UPDATE_DOWNLOAD_PATH", "无法找到 Windows 下载目录"))?;
        if canonical.parent() != Some(directory.as_path()) {
            return Err(AppError::new(
                "UPDATE_INSTALLER_MISMATCH",
                "只允许安装本次下载到下载目录的安装包",
            ));
        }
        updates.install(&app, &canonical).await
    }
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[tokio::test]
    async fn automatic_check_preference_survives_reopen() {
        let path =
            std::env::temp_dir().join(format!("psync-update-test-{}.db", uuid::Uuid::new_v4()));
        for (expected, next) in [(true, false), (false, true), (true, true)] {
            let db = Database::open(&path).await.unwrap();
            let updates = AppUpdates::new(db.clone(), Version::new(1, 0, 0))
                .await
                .unwrap();
            assert_eq!(updates.inner.state.lock().await.automatic, expected);
            updates
                .set_automatic(next, |state| assert_eq!(state.automatic, next))
                .await
                .unwrap();
            db.pool.close().await;
        }
        // The SQLite worker can hold its file handle briefly after pool.close().
        for attempt in 0..20 {
            match tokio::fs::remove_file(&path).await {
                Ok(()) => return,
                Err(error) if attempt < 19 && error.raw_os_error() == Some(32) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("could not remove test database: {error}"),
            }
        }
    }

    fn release(tag: &str, digest: Option<&str>) -> Release {
        let version = tag.trim_start_matches('v');
        let asset = |name| ReleaseAsset {
            name,
            size: 12,
            state: "uploaded".into(),
            digest: digest.map(str::to_owned),
        };
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease: false,
            assets: vec![
                asset(format!("ProjectSync_{version}_x64-setup.exe")),
                asset(format!("ProjectSync_{version}_x64_en-US.msi")),
                asset(format!("ProjectSync_{version}_arm64-setup.exe")),
                asset("unrelated.exe".into()),
            ],
        }
    }

    #[test]
    fn proxy_settings_are_normalized_and_reject_unusable_values() {
        assert_eq!(
            parse_proxy_server("127.0.0.1:7897").unwrap(),
            "http://127.0.0.1:7897"
        );
        assert_eq!(
            parse_proxy_server("http=127.0.0.1:7897;https=127.0.0.1:7897").unwrap(),
            "http://127.0.0.1:7897"
        );
        assert!(parse_proxy_server("socks=127.0.0.1:1080").is_none());
        assert!(parse_proxy_server("   ").is_none());
        assert_eq!(
            normalize_proxy_url(" http://127.0.0.1:7890 ").unwrap(),
            "http://127.0.0.1:7890"
        );
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890").unwrap(),
            "http://127.0.0.1:7890"
        );
        assert_eq!(normalize_proxy_url("https://proxy.example:8443").unwrap(), "https://proxy.example:8443");
        assert!(normalize_proxy_url("socks5://127.0.0.1:1080").is_err());
        assert!(normalize_proxy_url("http://").is_err());
        assert!(normalize_proxy_url("").is_err());
    }

    #[test]
    fn update_proxy_mode_selects_direct_manual_or_system() {
        assert!(update_proxy("off", "http://127.0.0.1:7890").is_none());
        assert!(update_proxy("manual", "http://127.0.0.1:7890").is_some());
        assert!(update_proxy("manual", "not a url").is_none());
    }

    #[test]
    fn only_trusted_downloaded_installers_can_be_installed() {
        let installers = [Installer {
            name: "ProjectSync_1.2.1_x64-setup.exe".into(),
            size: 12,
            sha256: [0xab; 32],
            url: Url::parse("https://example.invalid/setup.exe").unwrap(),
        }];
        let downloaded = |name: &str| {
            match_downloaded_installer(Path::new(&format!("C:/Users/x/Downloads/{name}")), &installers)
                .cloned()
        };
        assert!(downloaded("ProjectSync_1.2.1_x64-setup.exe").is_some());
        assert!(downloaded("ProjectSync_1.2.1_x64-setup-1a2b3c4d.exe").is_some());
        assert!(downloaded("ProjectSync_1.2.1_x64-setup.zip").is_none());
        assert!(downloaded("ProjectSync_1.2.1_x64-setup-1a2b3c4d5e6f7890.exe").is_none());
        assert!(downloaded("unrelated.exe").is_none());
    }

    #[test]
    fn install_command_runs_silently_then_restarts_the_app() {
        assert_eq!(
            restart_command(
                Path::new("C:/Users/x/Downloads/ProjectSync_1.2.1_x64-setup.exe"),
                Path::new("D:/SoftWare/ProjectSync/projectsync.exe"),
            ),
            "start \"\" /wait \"C:/Users/x/Downloads/ProjectSync_1.2.1_x64-setup.exe\" /S & start \"\" \"D:/SoftWare/ProjectSync/projectsync.exe\""
        );
        let msi = restart_command(
            Path::new("C:/Users/x/Downloads/ProjectSync_1.2.1_x64_en-US.msi"),
            Path::new("D:/SoftWare/ProjectSync/projectsync.exe"),
        );
        assert!(msi.starts_with(
            "start \"\" /wait msiexec /i \"C:/Users/x/Downloads/ProjectSync_1.2.1_x64_en-US.msi\" /quiet /norestart & "
        ));
    }

    #[test]
    fn only_offers_newer_stable_versions_with_matching_verified_installers() {
        let current = Version::parse("1.2.0").unwrap();
        let digest = format!("sha256:{}", "ab".repeat(32));
        for tag in ["v1.1.9", "v1.2.0"] {
            assert!(matches!(
                select_installers(release(tag, Some(&digest)), &current, "x64").unwrap(),
                UpdateResult::Current
            ));
        }
        assert!(matches!(
            select_installers(release("v1.10.0-beta.1", Some(&digest)), &current, "x64").unwrap(),
            UpdateResult::NoRelease
        ));
        assert!(matches!(
            select_installers(release("v1.10.0", None), &current, "x64").unwrap(),
            UpdateResult::MissingInstaller { .. }
        ));
        let result = select_installers(release("v1.10.0", Some(&digest)), &current, "x64").unwrap();
        let json = serde_json::to_value(&result).unwrap();
        assert_eq!(json["status"], "available");
        assert_eq!(json["version"], "1.10.0");
        let UpdateResult::Available { installers, .. } = result else {
            panic!("expected update")
        };
        assert_eq!(installers.len(), 2);
        assert_eq!(installers[0].url.as_str(), "https://github.com/JinSheng-oam/ProjectSync/releases/download/v1.10.0/ProjectSync_1.10.0_x64-setup.exe");
        assert_eq!(installers[1].sha256, [0xab; 32]);
    }

    fn serve_once(body: &'static [u8]) -> Url {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            loop {
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                line.clear();
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        });
        Url::parse(&format!("http://{address}/package.exe")).unwrap()
    }

    #[tokio::test]
    async fn download_preserves_existing_files_and_never_publishes_invalid_bytes() {
        let directory =
            std::env::temp_dir().join(format!("psync-update-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&directory).await.unwrap();
        let existing = directory.join("ProjectSync_1.2.1_x64-setup.exe");
        tokio::fs::write(&existing, b"existing").await.unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let mut installer = Installer {
            name: "ProjectSync_1.2.1_x64-setup.exe".into(),
            size: 4,
            sha256: Sha256::digest(b"good").into(),
            url: serve_once(b"bad!"),
        };
        let bad = save_installer(&client, &installer, &directory, |_| {}).await;
        assert_eq!(bad.unwrap_err().code, "UPDATE_INTEGRITY_FAILED");
        let mut files = tokio::fs::read_dir(&directory).await.unwrap();
        assert_eq!(files.next_entry().await.unwrap().unwrap().path(), existing);
        assert!(files.next_entry().await.unwrap().is_none());
        drop(files);

        installer.url = serve_once(b"good");
        let mut reported = Vec::new();
        let saved = save_installer(&client, &installer, &directory, |bytes| {
            reported.push(bytes)
        })
        .await
        .unwrap();
        assert_eq!(reported, [0, 4]);
        assert_ne!(saved, existing);
        assert_eq!(tokio::fs::read(&existing).await.unwrap(), b"existing");
        assert_eq!(tokio::fs::read(&saved).await.unwrap(), b"good");
        tokio::fs::remove_file(saved).await.unwrap();
        tokio::fs::remove_file(existing).await.unwrap();
        tokio::fs::remove_dir(directory).await.unwrap();
    }
}
