// SPDX-License-Identifier: MPL-2.0

//! Update sources are compiled into the application. The WebView receives
//! version metadata only; it cannot choose an installer, URL, or executable.
use serde::Serialize;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Mutex,
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

const ENDPOINT: &str = "https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/latest.json";
const DOWNLOAD_PREFIX: &str = "/NoRegret-L/tyut-keepalive/releases/download/";
#[cfg(windows)]
const SCOOP_MANIFEST_URL: &str =
    "https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json";
#[cfg(windows)]
const SCOOP_MANIFEST_SIGNATURE_URL: &str =
    "https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json.sig";

#[derive(Default)]
pub(crate) struct UpdateState {
    busy: AtomicBool,
    pending: Mutex<Option<PendingUpdate>>,
}

enum PendingUpdate {
    Scoop { version: String },
    Tauri(Update),
}

struct BusyGuard<'a>(&'a AtomicBool);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
impl UpdateState {
    fn enter(&self) -> Result<BusyGuard<'_>, String> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| BusyGuard(&self.busy))
            .map_err(|_| "更新操作正在执行".into())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateInfo {
    version: String,
    notes: String,
    migration_required: bool,
    method: &'static str,
}

fn policy(config: &serde_json::Value) -> bool {
    config
        .get("pubkey")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
        && config.get("endpoints") == Some(&serde_json::json!([ENDPOINT]))
        && config
            .get("requireSignedVersion")
            .and_then(|v| v.as_bool())
            == Some(true)
        && config
            .get("allowDowngrades")
            .and_then(|v| v.as_bool())
            == Some(false)
        && config
            .get("dangerousInsecureTransportProtocol")
            .and_then(|v| v.as_bool())
            == Some(false)
}

fn enabled(app: &AppHandle) -> bool {
    if cfg!(target_os = "linux") {
        return false;
    }
    !crate::TEST_BUILD
        && app.config().identifier == crate::APP_IDENTIFIER
        && app.config().plugins.0.get("updater").is_some_and(policy)
}

fn trusted_download(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("github.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path().starts_with(DOWNLOAD_PREFIX)
}

#[cfg(windows)]
fn stable_version(value: &str) -> Option<(u64, u64, u64)> {
    let mut parts = value.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

#[cfg(windows)]
fn validate_scoop_manifest(value: &Value) -> Result<String, String> {
    let Some(object) = value.as_object() else {
        return Err("Scoop 发布清单必须是 JSON 对象".into());
    };
    let allowed = ["version", "description", "homepage", "license", "url", "hash", "bin", "shortcuts", "notes"];
    if !object.keys().all(|key| allowed.contains(&key.as_str())) {
        return Err("Scoop 发布清单包含未审核字段".into());
    }
    let version = value
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "Scoop 发布清单缺少版本".to_string())?;
    let parsed = stable_version(version).ok_or_else(|| "Scoop 发布版本格式无效".to_string())?;
    let current = stable_version(env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| "当前应用版本格式无效".to_string())?;
    if parsed < current {
        return Err("Scoop 发布版本低于当前版本，已拒绝降级".into());
    }
    let name = format!("TYUT-Keepalive-GUI-v{version}-windows-x64.zip");
    let expected_url = format!(
        "https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{version}/{name}"
    );
    if value.get("url").and_then(Value::as_str) != Some(expected_url.as_str()) {
        return Err("Scoop 安装包地址不符合官方发布策略".into());
    }
    let hash = value
        .get("hash")
        .and_then(Value::as_str)
        .ok_or_else(|| "Scoop 发布清单缺少 SHA256".to_string())?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Scoop 发布清单 SHA256 格式无效".into());
    }
    if value.get("bin").and_then(Value::as_str) != Some("tyut-keepalive-cli.exe") {
        return Err("Scoop CLI 入口不符合预期".into());
    }
    Ok(version.to_string())
}

#[cfg(windows)]
async fn fetch_scoop_manifest() -> Result<(Vec<u8>, Value, String), String> {
    let response = reqwest::get(SCOOP_MANIFEST_URL)
        .await
        .map_err(|_| "无法获取 Scoop 发布清单，请检查网络".to_string())?;
    if !response.status().is_success() {
        return Err("获取 Scoop 发布清单失败".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| "读取 Scoop 发布清单失败".to_string())?;
    if bytes.len() > 64 * 1024 {
        return Err("Scoop 发布清单过大".into());
    }
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| "Scoop 发布清单格式无效".to_string())?;
    let version = validate_scoop_manifest(&value)?;
    Ok((bytes.to_vec(), value, version))
}

#[cfg(windows)]
fn path_is_within(path: &std::path::Path, root: &std::path::Path) -> bool {
    let normalize = |value: &std::path::Path| {
        value
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let path = normalize(path);
    let root = normalize(root);
    path == root || path.starts_with(&(root + "\\"))
}

#[cfg(windows)]
fn scoop_root(executable: &std::path::Path) -> Option<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    if let Some(root) = executable
        .parent()
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::parent)
    {
        if root.join("apps").join("tyut-keepalive").is_dir() {
            return Some(root.to_path_buf());
        }
    }
    if let Some(root) = env::var_os("SCOOP") {
        return Some(PathBuf::from(root));
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            if directory.join("scoop.ps1").is_file() {
                if let Some(root) = directory.parent() {
                    return Some(root.to_path_buf());
                }
            }
        }
    }
    env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("scoop"))
}

#[cfg(windows)]
fn scoop_managed() -> bool {
    use std::fs;
    let Ok(executable) = std::env::current_exe() else {
        return false;
    };
    let Some(root) = scoop_root(&executable) else {
        return false;
    };
    let app_root = root.join("apps").join("tyut-keepalive");
    if !path_is_within(&executable, &app_root) {
        return false;
    }
    let Some(directory) = executable.parent() else {
        return false;
    };
    let info = ["scoop-install.json", "install.json"]
        .iter()
        .find_map(|name| fs::read(directory.join(name)).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    info.and_then(|value| value.get("url").and_then(Value::as_str).map(str::to_owned))
        .as_deref()
        == Some(SCOOP_MANIFEST_URL)
}

#[tauri::command]
pub(crate) fn update_enabled(app: AppHandle) -> bool {
    enabled(&app)
}

#[tauri::command]
pub(crate) async fn check_update(
    app: AppHandle,
    state: State<'_, UpdateState>,
) -> Result<Option<UpdateInfo>, String> {
    let _busy = state.enter()?;
    *state
        .pending
        .lock()
        .map_err(|_| "更新状态不可用".to_string())? = None;
    if !enabled(&app) {
        return Err("签名更新尚未配置可信公钥或安全策略".into());
    }

    #[cfg(windows)]
    {
        let (_bytes, _manifest, version) = fetch_scoop_manifest().await?;
        let migration_required = !scoop_managed();
        if version == env!("CARGO_PKG_VERSION") && !migration_required {
            return Ok(None);
        }
        *state
            .pending
            .lock()
            .map_err(|_| "更新状态不可用".to_string())? =
            Some(PendingUpdate::Scoop { version: version.clone() });
        let notes = if migration_required {
            "首次迁移到 Scoop：将自动安装 Scoop、迁移应用并保留现有凭据和配置。".to_string()
        } else {
            "将通过 Scoop 更新 TYUT Keepalive，不会更新其他已安装软件。".to_string()
        };
        return Ok(Some(UpdateInfo {
            version,
            notes,
            migration_required,
            method: "scoop",
        }));
    }

    #[cfg(not(windows))]
    {
        let updater = app
            .updater()
            .map_err(|_| "更新组件初始化失败".to_string())?;
        let update = updater
            .check()
            .await
            .map_err(|_| "检查更新失败：请确认网络和发布清单".to_string())?;
        let Some(update) = update else {
            return Ok(None);
        };
        if !trusted_download(&update.download_url) || update.signature.trim().is_empty() {
            return Err("更新地址或签名不符合信任策略".into());
        }
        let info = UpdateInfo {
            version: update.version.clone(),
            notes: update.body.as_deref().unwrap_or("").chars().take(4000).collect(),
            migration_required: false,
            method: "tauri",
        };
        *state
            .pending
            .lock()
            .map_err(|_| "更新状态不可用".to_string())? = Some(PendingUpdate::Tauri(update));
        Ok(Some(info))
    }
}

#[tauri::command]
pub(crate) async fn install_update(
    app: AppHandle,
    state: State<'_, UpdateState>,
    version: String,
) -> Result<(), String> {
    let _busy = state.enter()?;
    if !enabled(&app) {
        return Err("签名更新不可用".into());
    }
    let pending = state
        .pending
        .lock()
        .map_err(|_| "更新状态不可用".to_string())?
        .take()
        .ok_or_else(|| "请先检查更新".to_string())?;

    #[cfg(windows)]
    {
        let PendingUpdate::Scoop { version: pending_version } = pending else {
            return Err("更新信息已改变，请重新检查".into());
        };
        if pending_version != version {
            return Err("更新信息已改变，请重新检查".into());
        }
        let (manifest_bytes, _manifest, latest_version) = fetch_scoop_manifest().await?;
        if latest_version != version {
            return Err("Scoop 发布版本已改变，请重新检查更新".into());
        }
        let signature_response = reqwest::get(SCOOP_MANIFEST_SIGNATURE_URL)
            .await
            .map_err(|_| "无法获取 Scoop 清单签名".to_string())?;
        if !signature_response.status().is_success() {
            return Err("获取 Scoop 清单签名失败".into());
        }
        let signature = signature_response
            .bytes()
            .await
            .map_err(|_| "读取 Scoop 清单签名失败".to_string())?;
        if signature.is_empty() || signature.len() > 16 * 1024 {
            return Err("Scoop 清单签名大小无效".into());
        }

        use std::{
            fs::{self, OpenOptions},
            io::Write,
            process::{Command, Stdio},
            time::{SystemTime, UNIX_EPOCH},
        };
        let data_dir = tyut_keepalive_ipc::data_dir().map_err(|_| "应用数据目录不可用".to_string())?;
        fs::create_dir_all(&data_dir).map_err(|_| "无法创建更新暂存目录".to_string())?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "系统时间不可用".to_string())?
            .as_nanos();
        let staging = data_dir.join(format!("scoop-update-{}-{nonce}", std::process::id()));
        fs::create_dir(&staging).map_err(|_| "无法创建更新暂存目录".to_string())?;
        let write_staged = || -> Result<(), String> {
            let mut manifest_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.join("tyut-keepalive.json"))
                .map_err(|_| "无法写入 Scoop 发布清单".to_string())?;
            manifest_file
                .write_all(&manifest_bytes)
                .and_then(|_| manifest_file.sync_all())
                .map_err(|_| "写入 Scoop 发布清单失败".to_string())?;
            let mut signature_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.join("tyut-keepalive.json.sig"))
                .map_err(|_| "无法写入 Scoop 清单签名".to_string())?;
            signature_file
                .write_all(&signature)
                .and_then(|_| signature_file.sync_all())
                .map_err(|_| "写入 Scoop 清单签名失败".to_string())?;
            Ok(())
        };
        if let Err(error) = write_staged() {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }

        let cli = tyut_keepalive_ipc::bundled_cli().map_err(|_| "缺少内置 Rust CLI".to_string())?;
        let legacy_executable =
            std::env::current_exe().map_err(|_| "无法定位当前应用".to_string())?;
        let parent_pid = std::process::id().to_string();
        let staging_arg = staging.to_string_lossy().into_owned();
        let legacy_arg = legacy_executable.to_string_lossy().into_owned();
        let log_path = data_dir.join("scoop-update.log");
        let log_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
            .map_err(|_| "无法创建更新日志".to_string())?;
        let log_clone = log_file.try_clone().map_err(|_| "更新日志不可用".to_string())?;
        let autostart = match crate::state::request(serde_json::json!({"command":"autostart-status"})).await {
            Ok(value) => match value.as_bool() {
                Some(enabled) => enabled,
                None => {
                    let _ = fs::remove_dir_all(&staging);
                    return Err("无法读取开机自启状态，已取消更新".into());
                }
            },
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };
        let mut command = Command::new(&cli);
        command.args([
            "scoop-update",
            &parent_pid,
            &version,
            &staging_arg,
            &legacy_arg,
            if autostart { "true" } else { "false" },
        ]);
        command.stdin(Stdio::null());
        command.stdout(Stdio::from(log_clone));
        command.stderr(Stdio::from(log_file));
        if let Err(error) = crate::state::request(serde_json::json!({"command":"shutdown"})).await {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008 | 0x00000200 | 0x08000000);
        if let Err(error) = command.spawn() {
            let _ = tyut_keepalive_ipc::ensure_running(&cli);
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("无法启动 Scoop 更新辅助进程：{error}"));
        }
        app.exit(0);
        return Ok(());
    }

    #[cfg(not(windows))]
    {
        let PendingUpdate::Tauri(update) = pending else {
            return Err("更新信息已改变，请重新检查".into());
        };
        if update.version != version || !trusted_download(&update.download_url) {
            return Err("更新信息已改变，请重新检查".into());
        }
        let bytes = update
            .download(|_, _| {}, || {})
            .await
            .map_err(|_| "更新下载或签名验证失败".to_string())?;
        crate::state::request(serde_json::json!({"command":"shutdown"})).await?;
        if let Err(_error) = update.install(&bytes) {
            let _ = tauri::async_runtime::spawn_blocking(|| {
                tyut_keepalive_ipc::bundled_cli()
                    .and_then(|path| tyut_keepalive_ipc::ensure_running(&path))
            })
            .await;
            return Err("更新安装未完成，请重新检查更新".into());
        }
        app.restart();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_without_key_and_rejects_insecure_policy() {
        let mut p = serde_json::json!({
            "pubkey": "", "endpoints": [ENDPOINT], "requireSignedVersion": true,
            "allowDowngrades": false, "dangerousInsecureTransportProtocol": false
        });
        assert!(!policy(&p));
        p["pubkey"] = serde_json::json!("configured-for-test");
        assert!(policy(&p));
        p["allowDowngrades"] = serde_json::json!(true);
        assert!(!policy(&p));
        p["allowDowngrades"] = serde_json::json!(false);
        p["requireSignedVersion"] = serde_json::json!(false);
        assert!(!policy(&p));
        p["requireSignedVersion"] = serde_json::json!(true);
        p["endpoints"] = serde_json::json!(["https://example.org/latest.json"]);
        assert!(!policy(&p));
    }

    #[test]
    fn download_url_must_be_exact_repository_https() {
        let valid = format!("https://github.com{DOWNLOAD_PREFIX}v0.4.0/app.msi");
        assert!(trusted_download(&reqwest::Url::parse(&valid).unwrap()));
        for bad in [
            "http://github.com/NoRegret-L/tyut-keepalive/releases/download/v0.4.0/app.msi",
            "https://github.com.evil.example/NoRegret-L/tyut-keepalive/releases/download/v0.4.0/app.msi",
            "https://github.com/Code-famer-horse/tyut-keepalive/releases/download/v0.4.0/app.msi",
            "https://user@github.com/NoRegret-L/tyut-keepalive/releases/download/v0.4.0/app.msi",
        ] {
            assert!(!trusted_download(&reqwest::Url::parse(bad).unwrap()));
        }
    }

    #[test]
    fn update_operations_are_serialized() {
        let state = UpdateState::default();
        let guard = state.enter().unwrap();
        assert!(state.enter().is_err());
        drop(guard);
        assert!(state.enter().is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn scoop_manifest_requires_exact_release_url_and_hash() {
        let mut value = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "url": format!("https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{}/TYUT-Keepalive-GUI-v{}-windows-x64.zip", env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_VERSION")),
            "hash": "a".repeat(64),
            "bin": "tyut-keepalive-cli.exe"
        });
        assert_eq!(validate_scoop_manifest(&value).unwrap(), env!("CARGO_PKG_VERSION"));
        value["url"] = serde_json::json!("https://example.org/evil.zip");
        assert!(validate_scoop_manifest(&value).is_err());
        value["url"] = serde_json::json!(format!("https://github.com/NoRegret-L/tyut-keepalive/releases/download/v{}/TYUT-Keepalive-GUI-v{}-windows-x64.zip", env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_VERSION")));
        value["hash"] = serde_json::json!("bad");
        assert!(validate_scoop_manifest(&value).is_err());
    }
}
