// SPDX-License-Identifier: MPL-2.0
//! Windows-only Scoop handoff. This runs in the Rust CLI sidecar so the GUI
//! can exit before Scoop switches the versioned application directory.
use crate::update;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    env, fs,
    ffi::OsString,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tyut_keepalive_ipc as ipc;

const APP: &str = "tyut-keepalive";
const MANIFEST_URL: &str =
    "https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json";
const INSTALLER: &str = "$ErrorActionPreference = 'Stop'; [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; $script = Join-Path $env:TEMP ('tyut-scoop-bootstrap-' + $PID + '.ps1'); try { Invoke-WebRequest -UseBasicParsing -Uri 'https://get.scoop.sh' -OutFile $script; Unblock-File -LiteralPath $script; & $script; if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { exit $LASTEXITCODE } } finally { Remove-Item -LiteralPath $script -Force -ErrorAction SilentlyContinue }";

fn has_http_request_line_terminator(request: &[u8]) -> bool {
    request.windows(2).any(|window| window == b"\r\n")
}

fn log(message: &str) {
    eprintln!("[scoop-update] {message}");
    if let Ok(directory) = ipc::data_dir() {
        let _ = fs::create_dir_all(&directory);
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(directory.join("scoop-update.log"))
        {
            let _ = writeln!(file, "{message}");
        }
    }
}

struct ManifestServer {
    url: String,
    shutdown: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ManifestServer {
    fn start(manifest: Vec<u8>) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .context("无法启动本地 Scoop 清单服务")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let request_path = format!("/{}/{nonce}/tyut-keepalive.json", std::process::id());
        let thread_path = request_path.clone();
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            while !thread_shutdown.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut request = Vec::new();
                        let mut chunk = [0u8; 512];
                        while request.len() < 4096 {
                            let length = stream.read(&mut chunk).unwrap_or(0);
                            if length == 0 {
                                break;
                            }
                            request.extend_from_slice(&chunk[..length]);
                            if has_http_request_line_terminator(&request) {
                                break;
                            }
                        }
                        let line = String::from_utf8_lossy(&request)
                            .lines()
                            .next()
                            .unwrap_or("")
                            .to_string();
                        let mut fields = line.split_whitespace();
                        let method = fields.next().unwrap_or("");
                        let path = fields.next().unwrap_or("");
                        let get = method == "GET" && path == thread_path;
                        let head = method == "HEAD" && path == thread_path;
                        let (status, body) = if get || head {
                            ("200 OK", manifest.as_slice())
                        } else {
                            ("404 Not Found", &[][..])
                        };
                        let header = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(header.as_bytes());
                        if get {
                            let _ = stream.write_all(body);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(40));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            url: format!("http://{address}{request_path}"),
            shutdown,
            thread: Some(handle),
        })
    }
}

impl Drop for ManifestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    let normalize = |value: &Path| {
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

fn scoop_root(legacy_exe: &Path) -> Result<PathBuf> {
    if let Some(root) = legacy_exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(Path::parent)
    {
        if root.join("apps").join(APP).is_dir() {
            return Ok(root.to_path_buf());
        }
    }
    if let Some(root) = env::var_os("SCOOP") {
        return Ok(PathBuf::from(root));
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            if directory.join("scoop.ps1").is_file() {
                if let Some(root) = directory.parent() {
                    return Ok(root.to_path_buf());
                }
            }
        }
    }
    if let Some(root) = env::var_os("USERPROFILE") {
        return Ok(PathBuf::from(root).join("scoop"));
    }
    bail!("无法确定 Scoop 安装目录")
}

fn scoop_script(root: &Path) -> Option<PathBuf> {
    [
        root.join("shims").join("scoop.ps1"),
        root.join("apps").join("scoop").join("current").join("bin").join("scoop.ps1"),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

fn scoop_child_path(root: &Path) -> OsString {
    let mut paths = vec![root.join("shims")];
    if let Some(existing) = env::var_os("PATH") {
        paths.extend(env::split_paths(&existing));
    }
    env::join_paths(paths).unwrap_or_else(|_| env::var_os("PATH").unwrap_or_default())
}

fn scoop_output_reports_running_process(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("running process detected") || lower.contains("skip updating")
}

fn powershell(root: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass"]);
    command.args(args);
    command.env("SCOOP", root);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.output().context("无法启动 Windows PowerShell")
}

fn ensure_scoop(root: &Path) -> Result<()> {
    if scoop_script(root).is_some() {
        return Ok(());
    }
    log("未检测到 Scoop，使用官方安装脚本进行当前用户安装");
    let output = powershell(root, &["-Command", INSTALLER])?;
    if !output.status.success() {
        bail!(
            "Scoop 安装失败：{}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(2000)
                .collect::<String>()
        );
    }
    ensure!(
        scoop_script(root).is_some(),
        "Scoop 安装命令已结束，但未找到 Scoop PowerShell 入口"
    );
    Ok(())
}

fn run_scoop(root: &Path, args: &[String]) -> Result<()> {
    let script = scoop_script(root).context("找不到 Scoop PowerShell 入口")?;
    let mut command = Command::new("powershell.exe");
    command.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ]);
    command.arg(script);
    command.args(args);
    command.env("SCOOP", root);
    command.env("PATH", scoop_child_path(root));
    let output = command.output().context("无法执行 Scoop")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // Scoop's running-process guard returns exit code 0 after printing
    // "Running process detected, skip updating.", so status alone is not enough.
    if scoop_output_reports_running_process(&stdout)
        || scoop_output_reports_running_process(&stderr)
    {
        log(&format!("{stdout}\n{stderr}"));
        bail!("Scoop 检测到应用进程仍在运行，已跳过更新；请完全退出应用后重试");
    }
    if !output.status.success() {
        let details = if stderr.trim().is_empty() { stdout } else { stderr };
        bail!(
            "Scoop 命令失败：{}",
            details.chars().take(3000).collect::<String>()
        );
    }
    if !stdout.is_empty() {
        log(&String::from_utf8_lossy(&output.stdout));
    }
    Ok(())
}

fn app_root(root: &Path) -> PathBuf {
    root.join("apps").join(APP)
}

fn read_json(directory: &Path, names: &[&str]) -> Option<Value> {
    names.iter().find_map(|name| {
        fs::read(directory.join(name))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    })
}

fn install_info_path(root: &Path) -> Result<PathBuf> {
    let directory = app_root(root).join("current");
    ["scoop-install.json", "install.json"]
        .iter()
        .map(|name| directory.join(name))
        .find(|path| path.is_file())
        .context("Scoop 未保存应用安装记录")
}

fn install_info(root: &Path) -> Option<Value> {
    read_json(
        &app_root(root).join("current"),
        &["scoop-install.json", "install.json"],
    )
}

fn installed_manifest(root: &Path) -> Option<Value> {
    read_json(
        &app_root(root).join("current"),
        &["scoop-manifest.json", "manifest.json"],
    )
}

fn config_bool(path: &Path, key: &str) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    value
        .as_object()
        .and_then(|object| {
            object
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value)
        })
        .is_some_and(|value| {
            value.as_bool().unwrap_or_else(|| {
                value
                    .as_str()
                    .is_some_and(|text| text.eq_ignore_ascii_case("true"))
            })
        })
}

fn scoop_config_path(root: &Path) -> Result<PathBuf> {
    // Scoop's portable root config takes precedence over the user config.
    let portable_config = root.join("config.json");
    if portable_config.is_file() {
        return Ok(portable_config);
    }

    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("USERPROFILE")
                .map(|home| PathBuf::from(home).join(".config"))
        })
        .context("无法确定 Scoop 配置目录")?;
    Ok(config_home.join("scoop").join("config.json"))
}

fn scoop_no_junction_enabled(root: &Path) -> bool {
    scoop_config_path(root)
        .map(|path| config_bool(&path, "NO_JUNCTION"))
        .unwrap_or(false)
}

struct ScoopConfigBackup {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

fn restore_scoop_config(backup: &ScoopConfigBackup) -> Result<()> {
    match &backup.original {
        Some(bytes) => {
            fs::write(&backup.path, bytes)
                .with_context(|| format!("无法恢复 Scoop 配置：{}", backup.path.display()))?;
        }
        None => match fs::remove_file(&backup.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("无法移除临时 Scoop 配置：{}", backup.path.display())
                });
            }
        },
    }
    Ok(())
}

fn scoop_last_update_timestamp() -> String {
    jiff::Zoned::now()
        .strftime("%Y-%m-%dT%H:%M:%S%.7f%:z")
        .to_string()
}

fn suppress_scoop_core_update_at(path: PathBuf) -> Result<ScoopConfigBackup> {
    let original = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("无法读取 Scoop 配置：{}", path.display()));
        }
    };
    let mut config: Value = match original.as_deref() {
        Some(bytes) => serde_json::from_slice(bytes)
            .with_context(|| format!("Scoop 配置不是有效 JSON：{}", path.display()))?,
        None => serde_json::json!({}),
    };
    ensure!(
        config.is_object(),
        "Scoop 配置必须是 JSON 对象：{}",
        path.display()
    );
    config["last_update"] = Value::String(scoop_last_update_timestamp());

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let backup = ScoopConfigBackup { path, original };
    let bytes = serde_json::to_vec_pretty(&config)?;
    if let Err(error) = fs::write(&backup.path, bytes) {
        if let Err(restore_error) = restore_scoop_config(&backup) {
            return Err(error).context(format!(
                "临时写入 Scoop 配置失败，恢复原配置也失败：{restore_error:#}"
            ));
        }
        return Err(error).context("无法临时抑制 Scoop Core 自动更新");
    }
    Ok(backup)
}

fn suppress_scoop_core_update(root: &Path) -> Result<ScoopConfigBackup> {
    suppress_scoop_core_update_at(scoop_config_path(root)?)
}

fn run_scoop_app_update(root: &Path) -> Result<()> {
    // Scoop's upstream update command also updates Scoop Core and syncs all
    // buckets when LAST_UPDATE is older than three hours. Temporarily mark
    // it recent so this operation only updates the requested application.
    let backup = suppress_scoop_core_update(root)?;
    let update_result = run_scoop(root, &["update".into(), APP.into()]);
    let restore_result = restore_scoop_config(&backup);
    match (update_result, restore_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(update_error), Ok(())) => Err(update_error),
        (Ok(()), Err(restore_error)) => {
            Err(restore_error).context("Scoop 应用更新成功，但恢复用户配置失败")
        }
        (Err(update_error), Err(restore_error)) => Err(update_error).context(format!(
            "Scoop 应用更新失败，恢复用户配置也失败：{restore_error:#}"
        )),
    }
}

fn is_local_manifest_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    let Some((port, path)) = rest.split_once('/') else {
        return false;
    };
    if port.parse::<u16>().is_err() {
        return false;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    parts.len() == 3
        && parts[0].parse::<u32>().is_ok()
        && parts[1].parse::<u128>().is_ok()
        && parts[2] == "tyut-keepalive.json"
}

fn is_managed_by_us(root: &Path) -> bool {
    install_info(root)
        .and_then(|value| value.get("url").and_then(Value::as_str).map(str::to_owned))
        .is_some_and(|url| url == MANIFEST_URL || is_local_manifest_url(&url))
}

fn current_version(root: &Path) -> Option<String> {
    installed_manifest(root)
        .and_then(|value| value.get("version").and_then(Value::as_str).map(str::to_owned))
}

fn restore_install_info_bytes(original: &[u8]) -> Result<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(original)?;
    if value
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(is_local_manifest_url)
    {
        // Recover interrupted older updates to the durable official URL.
        value["url"] = Value::String(MANIFEST_URL.to_string());
        return Ok(serde_json::to_vec_pretty(&value)?);
    }
    Ok(original.to_vec())
}

fn set_install_url(root: &Path, url: &str) -> Result<(PathBuf, Vec<u8>)> {
    let path = fs::canonicalize(install_info_path(root)?)
        .context("无法解析 Scoop 当前版本的安装记录路径")?;
    let original = fs::read(&path)?;
    let restore_bytes = restore_install_info_bytes(&original)?;
    let mut value: Value = serde_json::from_slice(&original)?;
    value["url"] = Value::String(url.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&value)?)?;
    // Canonicalization pins the backup to the physical version directory,
    // not the mutable apps/<app>/current junction.
    Ok((path, restore_bytes))
}

fn restore_install_info(backup: Option<&(PathBuf, Vec<u8>)>) -> Result<()> {
    if let Some((path, bytes)) = backup {
        fs::write(path, bytes)
            .with_context(|| format!("无法恢复 Scoop 安装记录：{}", path.display()))?;
    }
    Ok(())
}

fn cleanup_stale_updater_copies_in(directory: &Path, current_exe: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("tyut-keepalive-updater-")
            && name.ends_with(".exe")
            && entry.path() != current_exe
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn wait_for_parent(pid: u32) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let filter = format!("PID eq {pid}");
        let output = Command::new("tasklist.exe")
            .args(["/FI", &filter, "/FO", "CSV", "/NH"])
            .output()
            .context("无法检查 GUI 进程状态")?;
        let found = String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| {
                line.split(',')
                    .nth(1)
                    .map(|value| value.trim().trim_matches('"') == pid.to_string())
                    .unwrap_or(false)
            });
        if !found {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "等待 GUI 退出超时");
        thread::sleep(Duration::from_millis(150));
    }
}

fn wait_for_service_stopped() -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while ipc::status().is_ok() {
        ensure!(Instant::now() < deadline, "旧版 Rust CLI 后台服务未停止");
        thread::sleep(Duration::from_millis(150));
    }
    Ok(())
}

fn app_running_processes(root: &Path) -> Result<Vec<(u32, String, String)>> {
    let current = app_root(root).join("current");
    if !current.is_dir() {
        return Ok(Vec::new());
    }
    // Scoop's test_running_process matches process paths against the resolved
    // current junction, so compare against the physical version directory.
    let physical = fs::canonicalize(&current).unwrap_or_else(|_| current.clone());
    let prefix = format!(
        "{}\\",
        physical
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    );
    let script = r#"Get-Process | Where-Object { $_.Path } | ForEach-Object { "$($_.Id)`t$($_.ProcessName)`t$($_.Path)" }"#;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .output()
        .context("无法检查旧版应用进程")?;
    ensure!(
        output.status.success(),
        "检查旧版应用进程失败：{}",
        String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(500)
            .collect::<String>()
    );
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let pid = fields.next()?.trim().parse::<u32>().ok()?;
            let name = fields.next()?.trim().to_string();
            let path = fields.next()?.trim().to_string();
            (path.replace('/', "\\").to_lowercase().starts_with(&prefix))
                .then_some((pid, name, path))
        })
        .collect())
}

fn wait_for_app_processes_exit(root: &Path) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let processes = app_running_processes(root)?;
        if processes.is_empty() {
            return Ok(());
        }
        for (pid, name, _) in &processes {
            if name == "tyut-keepalive" || name == "tyut-keepalive-cli" {
                let _ = Command::new("taskkill.exe")
                    .args(["/PID", &pid.to_string(), "/F"])
                    .output();
            }
        }
        ensure!(
            Instant::now() < deadline,
            "旧版应用进程仍在运行，Scoop 会跳过更新：{}",
            processes
                .iter()
                .map(|(pid, name, path)| format!("{name} ({pid}) {path}"))
                .take(3)
                .collect::<Vec<_>>()
                .join("；")
        );
        thread::sleep(Duration::from_millis(200));
    }
}

fn verify_installed(root: &Path, expected: &Value, version: &str) -> Result<()> {
    let installed = installed_manifest(root).context("Scoop 未保存已安装应用清单")?;
    ensure!(
        is_managed_by_us(root) && &installed == expected,
        "Scoop 安装结果与已验证的官方清单不一致（已安装版本 {:?}，托管={}，目标版本 {}）",
        installed["version"].as_str(),
        is_managed_by_us(root),
        version
    );
    ensure!(
        installed["version"].as_str() == Some(version),
        "Scoop 安装版本不匹配"
    );
    let current = app_root(root).join("current");
    ensure!(current.join("tyut-keepalive.exe").is_file(), "Scoop 安装缺少 GUI");
    ensure!(current.join("tyut-keepalive-cli.exe").is_file(), "Scoop 安装缺少 Rust CLI");
    let output = Command::new(current.join("tyut-keepalive-cli.exe"))
        .arg("--version")
        .output()
        .context("无法验证新版本 Rust CLI")?;
    ensure!(
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).contains(version),
        "新版本 Rust CLI 版本不匹配"
    );
    Ok(())
}

fn run_cli(cli: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new(cli)
        .args(args)
        .output()
        .with_context(|| format!("无法执行 {}", cli.display()))?;
    if !output.status.success() {
        bail!(
            "Rust CLI 操作失败：{}",
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(2000)
                .collect::<String>()
        );
    }
    Ok(())
}

fn wait_for_backend(child: &mut Child, version: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        if let Ok(status) = ipc::status() {
            if status["appVersion"].as_str() == Some(version) {
                return Ok(());
            }
        }
        if child.try_wait()?.is_some() {
            bail!("新 GUI 启动后意外退出");
        }
        ensure!(Instant::now() < deadline, "新 GUI 后台服务未能正常启动");
        thread::sleep(Duration::from_millis(250));
    }
}

fn restart_legacy(executable: &Path, autostart: bool) {
    if autostart {
        if let Some(directory) = executable.parent() {
            let cli = directory.join("tyut-keepalive-cli.exe");
            if cli.is_file() {
                let _ = run_cli(&cli, &["autostart", "enable"]);
            }
        }
    }
    if executable.is_file() {
        let _ = Command::new(executable).spawn();
    }
}

fn rollback(root: &Path, previous_version: Option<&str>) -> Result<()> {
    if let Some(version) = previous_version {
        let pinned = format!("{APP}@{version}");
        run_scoop(root, &["reset".into(), pinned])?;
    } else if app_root(root).exists() {
        run_scoop(root, &["uninstall".into(), APP.into()])?;
    }
    Ok(())
}

fn recover_failed_update(
    root: &Path,
    previous_version: Option<&str>,
    backup: Option<&(PathBuf, Vec<u8>)>,
) -> Result<()> {
    let rollback_result = rollback(root, previous_version);
    let restore_result = restore_install_info(backup);
    match (rollback_result, restore_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(rollback_error), Ok(())) => {
            Err(rollback_error).context("Scoop 版本回滚失败")
        }
        (Ok(()), Err(restore_error)) => {
            Err(restore_error).context("Scoop 原版本安装记录恢复失败")
        }
        (Err(rollback_error), Err(restore_error)) => bail!(
            "Scoop 版本回滚失败：{rollback_error:#}；原版本安装记录恢复失败：{restore_error:#}"
        ),
    }
}

fn run_with_update_recovery<T>(
    root: &Path,
    previous_version: Option<&str>,
    backup: Option<&(PathBuf, Vec<u8>)>,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match operation() {
        Ok(value) => Ok(value),
        Err(error) => match recover_failed_update(root, previous_version, backup) {
            Ok(()) => Err(error),
            Err(recovery_error) => Err(error.context(format!(
                "Scoop 更新失败，恢复过程也未完全成功：{recovery_error:#}"
            ))),
        },
    }
}

fn rollback_on_failure<T>(
    root: &Path,
    previous_version: Option<&str>,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match operation() {
        Ok(value) => Ok(value),
        Err(error) => match rollback(root, previous_version) {
            Ok(()) => Err(error),
            Err(rollback_error) => Err(error.context(format!(
                "新版本启动或健康检查失败，且版本回滚失败：{rollback_error:#}"
            ))),
        },
    }
}

fn is_msi_guid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 38
        && bytes[0] == b'{'
        && bytes[37] == b'}'
        && [9, 14, 19, 24].iter().all(|index| bytes[*index] == b'-')
        && bytes.iter().enumerate().all(|(index, byte)| {
            index == 0
                || index == 37
                || [9, 14, 19, 24].contains(&index)
                || byte.is_ascii_hexdigit()
        })
}

fn find_msi_product_code(install_directory: &Path) -> Result<Option<String>> {
    const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$expected = [System.IO.Path]::GetFullPath($env:TYUT_LEGACY_INSTALL_DIR).TrimEnd([char]92)
$roots = @(
  'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\*',
  'HKLM:\Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*'
)
$found = @(Get-ItemProperty -Path $roots -ErrorAction SilentlyContinue | Where-Object {
  $_.DisplayName -eq 'TYUT Keepalive' -and
  $_.WindowsInstaller -eq 1 -and
  $_.InstallLocation -and
  [System.IO.Path]::GetFullPath($_.InstallLocation).TrimEnd([char]92) -ieq $expected
})
if ($found.Count -ne 1) { exit 2 }
$found[0].PSChildName
"#;
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            SCRIPT,
        ])
        .env("TYUT_LEGACY_INSTALL_DIR", install_directory)
        .output()
        .context("无法查询旧 MSI 安装记录")?;
    if !output.status.success() {
        return Ok(None);
    }
    let code = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(is_msi_guid(&code).then_some(code))
}

fn schedule_legacy_msi_cleanup(
    root: &Path,
    helper_pid: u32,
    legacy_exe: &Path,
    autostart: bool,
) -> bool {
    let current = app_root(root).join("current");
    let cli = current.join("tyut-keepalive-cli.exe");
    if !cli.is_file() {
        return false;
    }
    let pid = helper_pid.to_string();
    let legacy = legacy_exe.to_string_lossy().into_owned();
    let autostart_arg = if autostart { "true" } else { "false" };
    let mut command = Command::new(cli);
    command.args(["scoop-cleanup", &pid, &legacy, autostart_arg]);
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    use std::os::windows::process::CommandExt;
    command.creation_flags(0x00000008 | 0x00000200 | 0x08000000);
    match command.spawn() {
        Ok(_) => {
            log("已安排旧 MSI 清理及开机自启迁移");
            true
        }
        Err(error) => {
            log(&format!("无法安排旧 MSI 清理：{error}"));
            false
        }
    }
}

fn update_after_parent_exit(
    expected_version: &str,
    staging: &Path,
    legacy_exe: &Path,
    autostart: bool,
) -> Result<()> {
    wait_for_service_stopped()?;
    let manifest_path = staging.join("tyut-keepalive.json");
    let signature_path = staging.join("tyut-keepalive.json.sig");
    let manifest_bytes = fs::read(&manifest_path)?;
    let manifest =
        update::verify_scoop_manifest(&manifest_path, &signature_path, expected_version)
            .context("Scoop 发布清单签名验证失败")?;
    let server = ManifestServer::start(manifest_bytes)?;

    let legacy_exe = fs::canonicalize(legacy_exe).unwrap_or_else(|_| legacy_exe.to_path_buf());
    let root = scoop_root(&legacy_exe)?;
    ensure_scoop(&root)?;
    ensure!(
        !scoop_no_junction_enabled(&root),
        "检测到 Scoop 配置 NO_JUNCTION=true；当前更新器依赖 current junction，已安全停止且未修改安装"
    );
    wait_for_app_processes_exit(&root)?;

    let previous_version = current_version(&root);
    let app_directory = app_root(&root);
    if app_directory.exists() && !app_directory.join("current").is_dir() {
        bail!("Scoop 应用目录缺少 current junction；可能启用了 NO_JUNCTION 或安装不完整。为避免覆盖，已停止更新");
    }
    let managed = is_managed_by_us(&root);
    if app_directory.exists() && !managed {
        bail!("Scoop 中已存在同名但来源不同的应用；为避免覆盖，已停止迁移");
    }

    let local_manifest_url = server.url.clone();
    let install_info_backup = if managed {
        Some(set_install_url(&root, &local_manifest_url)?)
    } else {
        None
    };

    run_with_update_recovery(
        &root,
        previous_version.as_deref(),
        install_info_backup.as_ref(),
        || {
            if managed {
                log("使用已验证的本地清单执行 scoop update tyut-keepalive");
                run_scoop_app_update(&root)?;
            } else {
                log("使用已验证的本地清单执行 Scoop 首次安装");
                run_scoop(&root, &["install".into(), local_manifest_url])?;
            }

            set_install_url(&root, MANIFEST_URL)
                .context("恢复官方 Manifest URL 失败")?;
            verify_installed(&root, &manifest, expected_version)
                .context("新版本验证失败")?;

            // Restore the old version's metadata as soon as the new version is
            // verified. A later GUI/health-check rollback must never reactivate
            // a version whose install URL still points at the temporary loopback server.
            restore_install_info(install_info_backup.as_ref())
                .context("旧版本安装记录恢复失败")?;
            Ok(())
        },
    )?;
    drop(server);

    let current = app_directory.join("current");
    let cli = current.join("tyut-keepalive-cli.exe");
    let gui = current.join("tyut-keepalive.exe");
    let migration = !path_is_within(&legacy_exe, &app_directory);

    log("启动 Scoop 管理的新 GUI");
    let mut gui_process = rollback_on_failure(&root, previous_version.as_deref(), || {
        let mut process =
            Command::new(&gui).spawn().context("无法启动 Scoop 版本 GUI")?;
        if let Err(error) = wait_for_backend(&mut process, expected_version) {
            let _ = process.kill();
            let _ = process.wait();
            return Err(error);
        }
        Ok(process)
    })?;

    if migration {
        if !schedule_legacy_msi_cleanup(&root, std::process::id(), &legacy_exe, autostart) {
            let result = if autostart {
                run_cli(&cli, &["autostart", "enable"])
            } else {
                run_cli(&cli, &["autostart", "disable"])
            };
            if let Err(error) = result {
                log(&format!("迁移成功，但开机自启状态未能更新：{error:#}"));
            }
        }
    } else {
        rollback_on_failure(&root, previous_version.as_deref(), || {
            let result = if autostart {
                run_cli(&cli, &["autostart", "enable"])
            } else {
                run_cli(&cli, &["autostart", "disable"])
            };
            if let Err(error) = result {
                let _ = gui_process.kill();
                let _ = gui_process.wait();
                return Err(error);
            }
            Ok(())
        })?;
    }

    if migration {
        log("Scoop 迁移和后台健康检查通过；旧 MSI 清理在后台继续");
    } else {
        log("Scoop 更新及后台健康检查通过");
    }
    let _ = fs::remove_dir_all(staging);
    Ok(())
}

pub fn update(
    parent_pid: u32,
    expected_version: &str,
    staging: &Path,
    legacy_exe: &Path,
    autostart: bool,
) -> Result<()> {
    if let (Ok(directory), Ok(current)) = (ipc::data_dir(), env::current_exe()) {
        cleanup_stale_updater_copies_in(&directory, &current);
    }
    if let Err(error) = wait_for_parent(parent_pid) {
        let _ = fs::remove_dir_all(staging);
        return Err(error);
    }
    match update_after_parent_exit(expected_version, staging, legacy_exe, autostart) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_dir_all(staging);
            log(&format!("更新失败，尝试恢复旧版：{error:#}"));
            let legacy = fs::canonicalize(legacy_exe).unwrap_or_else(|_| legacy_exe.to_path_buf());
            restart_legacy(&legacy, autostart);
            Err(error)
        }
    }
}

pub fn cleanup(parent_pid: u32, legacy_exe: &Path, autostart: bool) -> Result<()> {
    wait_for_parent(parent_pid)?;
    let root = scoop_root(legacy_exe).ok();
    if let Some(directory) = legacy_exe.parent() {
        match find_msi_product_code(directory) {
            Ok(Some(product_code)) => {
                log("新 GUI 与后台服务已验证，开始卸载旧 MSI");
                let output = Command::new("msiexec.exe")
                    .args(["/x", &product_code, "/qn", "/norestart"])
                    .output()
                    .context("无法启动旧 MSI 卸载程序")?;
                if matches!(output.status.code(), Some(0 | 3010)) {
                    if let Some(root) = root.as_deref() {
                        let _ = run_scoop(root, &["reset".into(), APP.into()]);
                    }
                    log("旧 MSI 已卸载");
                } else {
                    log(&format!(
                        "旧 MSI 未能自动卸载（代码 {:?}）；Scoop 版本已正常运行，可手动卸载旧版",
                        output.status.code()
                    ));
                }
            }
            Ok(None) => log("未找到与旧应用目录精确匹配的 MSI 记录，保留旧安装"),
            Err(error) => log(&format!("无法检查旧 MSI，保留旧安装：{error:#}")),
        }
    }
    if let Some(root) = root {
        let cli = app_root(&root).join("current").join("tyut-keepalive-cli.exe");
        let result = if autostart {
            run_cli(&cli, &["autostart", "enable"])
        } else {
            run_cli(&cli, &["autostart", "disable"])
        };
        if let Err(error) = result {
            log(&format!("无法恢复开机自启状态：{error:#}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_request_line_uses_the_real_crlf_delimiter() {
        assert!(has_http_request_line_terminator(
            b"GET /manifest.json HTTP/1.1\r\nHost: 127.0.0.1\r\n"
        ));
        assert!(!has_http_request_line_terminator(
            b"GET /manifest.json HTTP/1.1\\r\\n"
        ));
    }

    #[test]
    fn interrupted_loopback_metadata_is_restored_to_the_official_url() {
        let original = serde_json::json!({
            "architecture": "64bit",
            "url": "http://127.0.0.1:43122/1234/987654/tyut-keepalive.json"
        });
        let restored: Value = serde_json::from_slice(
            &restore_install_info_bytes(&serde_json::to_vec(&original).unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(restored["url"].as_str(), Some(MANIFEST_URL));
        assert_eq!(restored["architecture"].as_str(), Some("64bit"));
    }

    #[test]
    fn scoop_no_junction_config_is_detected_and_portable_config_wins() {
        let root = std::env::temp_dir().join(format!(
            "tyut-scoop-config-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("config.json"), r#"{"NO_JUNCTION": true}"#).unwrap();
        assert!(scoop_no_junction_enabled(&root));
        fs::write(root.join("config.json"), r#"{"NO_JUNCTION": false}"#).unwrap();
        assert!(!scoop_no_junction_enabled(&root));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scoop_last_update_timestamp_uses_local_offset_and_dotnet_precision() {
        let timestamp = scoop_last_update_timestamp();
        assert!(!timestamp.contains('['));
        assert!(timestamp.parse::<jiff::Timestamp>().is_ok());

        let offset = &timestamp[timestamp.len() - 6..];
        assert!(offset.starts_with('+') || offset.starts_with('-'));
        assert_eq!(&offset[3..4], ":");

        let fraction = &timestamp[timestamp.len() - 13..timestamp.len() - 6];
        assert_eq!(fraction.len(), 7);
        assert!(fraction.chars().all(|digit| digit.is_ascii_digit()));
    }

    #[test]
    fn temporary_scoop_last_update_override_restores_existing_config() {
        let root = std::env::temp_dir().join(format!(
            "tyut-scoop-last-update-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");
        let original = br#"{"no_junction":false,"show_update_log":false}"#.to_vec();
        fs::write(&path, &original).unwrap();

        let backup = suppress_scoop_core_update_at(path.clone()).unwrap();
        let temporary: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(temporary["last_update"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .is_ok());
        assert_eq!(temporary["no_junction"].as_bool(), Some(false));

        restore_scoop_config(&backup).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn temporary_scoop_last_update_override_removes_created_config() {
        let root = std::env::temp_dir().join(format!(
            "tyut-scoop-last-update-empty-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let path = root.join("config.json");

        let backup = suppress_scoop_core_update_at(path.clone()).unwrap();
        assert!(path.is_file());
        restore_scoop_config(&backup).unwrap();
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn msi_product_code_must_be_a_guid() {
        assert!(is_msi_guid("{01234567-89AB-CDEF-0123-456789ABCDEF}"));
        assert!(!is_msi_guid("01234567-89AB-CDEF-0123-456789ABCDEF"));
        assert!(!is_msi_guid("{not-a-product-code}"));
    }

    #[test]
    fn install_info_backup_is_pinned_to_the_original_version_directory() {
        use std::process::Command;

        let root = std::env::temp_dir().join(format!(
            "tyut-scoop-junction-test-{}",
            std::process::id()
        ));
        let app = app_root(&root);
        let old_version = app.join("0.8.0");
        let new_version = app.join("0.9.0");
        let current = app.join("current");
        fs::create_dir_all(&old_version).unwrap();
        fs::create_dir_all(&new_version).unwrap();
        fs::write(
            old_version.join("scoop-install.json"),
            serde_json::json!({"architecture":"64bit","url":MANIFEST_URL}).to_string(),
        ).unwrap();
        fs::write(
            new_version.join("scoop-install.json"),
            serde_json::json!({"architecture":"64bit","url":"https://example.org/v2.json"}).to_string(),
        ).unwrap();

        let create_junction = |target: &Path| {
            let output = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "New-Item -ItemType Junction -Path $env:TYUT_TEST_LINK -Target $env:TYUT_TEST_TARGET | Out-Null",
                ])
                .env("TYUT_TEST_LINK", &current)
                .env("TYUT_TEST_TARGET", target)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "junction creation failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        create_junction(&old_version);
        let backup = set_install_url(
            &root,
            "http://127.0.0.1:43122/1234/987654/tyut-keepalive.json",
        ).unwrap();

        fs::remove_dir(&current).unwrap();
        create_junction(&new_version);

        restore_install_info(Some(&backup)).unwrap();
        let old_info: Value =
            serde_json::from_slice(&fs::read(old_version.join("scoop-install.json")).unwrap())
                .unwrap();
        let new_info: Value =
            serde_json::from_slice(&fs::read(new_version.join("scoop-install.json")).unwrap())
                .unwrap();
        assert_eq!(old_info["url"].as_str(), Some(MANIFEST_URL));
        assert_eq!(new_info["url"].as_str(), Some("https://example.org/v2.json"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stale_loopback_manifest_url_is_recognized_for_recovery() {
        assert!(is_local_manifest_url(
            "http://127.0.0.1:43122/1234/987654/tyut-keepalive.json"
        ));
        assert!(!is_local_manifest_url(
            "http://example.org:43122/1234/987654/tyut-keepalive.json"
        ));
        assert!(!is_local_manifest_url(
            "http://127.0.0.1:43122/1234/tyut-keepalive.json"
        ));
    }

    #[test]
    fn path_prefix_check_is_component_safe_and_case_insensitive() {
        assert!(path_is_within(
            Path::new("C:/Users/Test/scoop/apps/tyut-keepalive/current/app.exe"),
            Path::new("c:/users/test/SCOOP/apps/tyut-keepalive")
        ));
        assert!(!path_is_within(
            Path::new("C:/Users/Test/scoop/apps/tyut-keepalive-old/app.exe"),
            Path::new("C:/Users/Test/scoop/apps/tyut-keepalive")
        ));
    }

    #[test]
    fn scoop_child_path_prepends_root_shims() {
        let path = scoop_child_path(Path::new("C:/Users/Test/scoop"));
        let first = env::split_paths(&path).next().unwrap();
        assert_eq!(
            first.to_string_lossy().replace('/', "\\").to_lowercase(),
            "c:\\users\\test\\scoop\\shims"
        );
    }

    #[test]
    fn scoop_running_process_skip_output_is_detected() {
        let skip = "Updating 'tyut-keepalive' (0.9.1 -> 0.9.2)\nERROR The following instances of \"tyut-keepalive\" are still running. Close them and try again.\nRunning process detected, skip updating.\n";
        assert!(scoop_output_reports_running_process(skip));
        assert!(!scoop_output_reports_running_process(
            "Updating 'tyut-keepalive' (0.9.1 -> 0.9.2)\n'tyut-keepalive' (0.9.1) was installed successfully!"
        ));
    }

    #[test]
    fn stale_updater_copies_are_removed_except_current() {
        let root = std::env::temp_dir().join(format!(
            "tyut-updater-cleanup-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let current = root.join("tyut-keepalive-updater-1.exe");
        let stale = root.join("tyut-keepalive-updater-2.exe");
        let unrelated = root.join("tyut-keepalive-cli.exe");
        for path in [&current, &stale, &unrelated] {
            fs::write(path, b"binary").unwrap();
        }
        cleanup_stale_updater_copies_in(&root, &current);
        assert!(current.is_file());
        assert!(!stale.exists());
        assert!(unrelated.is_file());
        let _ = fs::remove_dir_all(&root);
    }

    fn fake_scoop_root(name: &str, fail_commands: &[&str]) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "tyut-scoop-recovery-{}-{name}",
            std::process::id()
        ));
        let shims = root.join("shims");
        fs::remove_dir_all(&root).ok();
        fs::create_dir_all(&shims).unwrap();
        let log = root.join("scoop-command.log");
        let escaped_log = log.to_string_lossy().replace('\'', "''");
        let fail_marker = if fail_commands.is_empty() {
            String::new()
        } else {
            let conditions = fail_commands
                .iter()
                .map(|command| format!("$args[0] -eq '{command}'"))
                .collect::<Vec<_>>()
                .join(" -or ");
            format!(
                "if (({conditions}) -and (Test-Path (Join-Path $env:SCOOP 'fail-scoop-command'))) {{ exit 23 }}"
            )
        };
        let script = format!(
            "$ErrorActionPreference = 'Stop'\n[System.IO.File]::AppendAllText('{escaped_log}', (($args -join ' ') + [char]10))\n{fail_marker}\n"
        );
        fs::write(shims.join("scoop.ps1"), script).unwrap();
        if !fail_commands.is_empty() {
            fs::write(root.join("fail-scoop-command"), b"fail").unwrap();
        }
        (root, log)
    }

    fn staged_install_info(path: &Path) -> (PathBuf, Vec<u8>) {
        let original = serde_json::to_vec_pretty(&serde_json::json!({
            "architecture": "64bit",
            "url": MANIFEST_URL
        }))
        .unwrap();
        let restore = restore_install_info_bytes(&original).unwrap();
        let mut staged: Value = serde_json::from_slice(&original).unwrap();
        staged["url"] = Value::String(
            "http://127.0.0.1:43122/1234/987654/tyut-keepalive.json".into(),
        );
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec_pretty(&staged).unwrap()).unwrap();
        (path.to_path_buf(), restore)
    }

    #[test]
    fn failed_update_recovery_resets_previous_version_and_restores_metadata() {
        let (root, log) = fake_scoop_root("reset-success", &[]);
        let info = app_root(&root).join("0.9.1").join("scoop-install.json");
        let backup = staged_install_info(&info);

        recover_failed_update(&root, Some("0.9.1"), Some(&backup)).unwrap();

        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "reset tyut-keepalive@0.9.1\n"
        );
        assert_eq!(fs::read(&info).unwrap(), backup.1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn failed_scoop_reset_still_restores_previous_install_metadata() {
        let (root, log) = fake_scoop_root("reset-failure", &["reset"]);
        let info = app_root(&root).join("0.9.1").join("scoop-install.json");
        let backup = staged_install_info(&info);

        let error = recover_failed_update(&root, Some("0.9.1"), Some(&backup)).unwrap_err();

        assert!(format!("{error:#}").contains("Scoop 版本回滚失败"));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "reset tyut-keepalive@0.9.1\n"
        );
        assert_eq!(fs::read(&info).unwrap(), backup.1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn failed_first_install_uninstalls_partial_scoop_application() {
        let (root, log) = fake_scoop_root("first-install", &["install"]);
        fs::create_dir_all(app_root(&root).join("partial-install")).unwrap();

        let error = run_with_update_recovery(&root, None, None, || {
            run_scoop(&root, &["install".into(), "http://127.0.0.1/fixture".into()])
        })
        .unwrap_err();

        assert!(format!("{error:#}").contains("Scoop 命令失败"));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "install http://127.0.0.1/fixture\nuninstall tyut-keepalive\n"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn failed_scoop_update_command_rolls_back_and_restores_config_and_install_metadata() {
        let (root, log) = fake_scoop_root("download-failure", &["update"]);
        let config = root.join("config.json");
        let original_config = br#"{ "no_junction": false, "show_update_log": false }"#;
        fs::write(&config, original_config).unwrap();
        let info = app_root(&root).join("0.9.1").join("scoop-install.json");
        let backup = staged_install_info(&info);

        let error = run_with_update_recovery(
            &root,
            Some("0.9.1"),
            Some(&backup),
            || run_scoop_app_update(&root),
        )
        .unwrap_err();

        assert!(format!("{error:#}").contains("Scoop 命令失败"));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "update tyut-keepalive\nreset tyut-keepalive@0.9.1\n"
        );
        assert_eq!(fs::read(&config).unwrap(), original_config);
        assert_eq!(fs::read(&info).unwrap(), backup.1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn failed_installed_version_verification_rolls_back_previous_version() {
        let (root, log) = fake_scoop_root("verify-failure", &[]);
        let info = app_root(&root).join("0.9.1").join("scoop-install.json");
        let backup = staged_install_info(&info);

        let error = run_with_update_recovery(
            &root,
            Some("0.9.1"),
            Some(&backup),
            || -> Result<()> {
                run_scoop(&root, &["update".into(), APP.into()])?;
                bail!("simulated installed payload verification failure")
            },
        )
        .unwrap_err();

        assert!(
            format!("{error:#}").contains("simulated installed payload verification failure")
        );
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "update tyut-keepalive\nreset tyut-keepalive@0.9.1\n"
        );
        assert_eq!(fs::read(&info).unwrap(), backup.1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn failed_gui_startup_rolls_back_previous_version() {
        let (root, log) = fake_scoop_root("gui-startup-failure", &[]);

        let error = rollback_on_failure(&root, Some("0.9.1"), || -> Result<()> {
            bail!("simulated GUI startup failure")
        })
        .unwrap_err();

        assert!(format!("{error:#}").contains("simulated GUI startup failure"));
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "reset tyut-keepalive@0.9.1\n"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
