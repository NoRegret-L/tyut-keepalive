// SPDX-License-Identifier: MPL-2.0
//! Windows-only Scoop handoff. This runs in the Rust CLI sidecar so the GUI
//! can exit before Scoop switches the versioned application directory.
use crate::update;
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{
    env, fs,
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
                            if request.windows(2).any(|window| window == b"\\r\\n") {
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
    let output = command.output().context("无法执行 Scoop")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let details = if stderr.trim().is_empty() { stdout } else { stderr };
        bail!(
            "Scoop 命令失败：{}",
            details.chars().take(3000).collect::<String>()
        );
    }
    if !output.stdout.is_empty() {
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

fn set_install_url(root: &Path, url: &str) -> Result<(PathBuf, Vec<u8>)> {
    let path = install_info_path(root)?;
    let original = fs::read(&path)?;
    let mut value: Value = serde_json::from_slice(&original)?;
    value["url"] = Value::String(url.to_string());
    fs::write(&path, serde_json::to_vec_pretty(&value)?)?;
    Ok((path, original))
}

fn restore_install_info(backup: Option<(PathBuf, Vec<u8>)>) {
    if let Some((path, bytes)) = backup {
        let _ = fs::write(path, bytes);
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

fn verify_installed(root: &Path, expected: &Value, version: &str) -> Result<()> {
    let installed = installed_manifest(root).context("Scoop 未保存已安装应用清单")?;
    ensure!(
        is_managed_by_us(root) && &installed == expected,
        "Scoop 安装结果与已验证的官方清单不一致"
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

fn rollback(root: &Path, previous_version: Option<&str>) {
    if let Some(version) = previous_version {
        let pinned = format!("{APP}@{version}");
        let _ = run_scoop(root, &["reset".into(), pinned]);
    } else if app_root(root).exists() {
        let _ = run_scoop(root, &["uninstall".into(), APP.into()]);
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

    let previous_version = current_version(&root);
    let app_directory = app_root(&root);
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

    let update_result = if managed {
        log("使用已验证的本地清单执行 scoop update tyut-keepalive");
        run_scoop(&root, &["update".into(), APP.into()])
    } else {
        log("使用已验证的本地清单执行 Scoop 首次安装");
        run_scoop(&root, &["install".into(), local_manifest_url])
    };
    if let Err(error) = update_result {
        rollback(&root, previous_version.as_deref());
        restore_install_info(install_info_backup);
        return Err(error);
    }

    if let Err(error) = set_install_url(&root, MANIFEST_URL) {
        rollback(&root, previous_version.as_deref());
        restore_install_info(install_info_backup);
        return Err(error);
    }
    if let Err(error) = verify_installed(&root, &manifest, expected_version) {
        rollback(&root, previous_version.as_deref());
        restore_install_info(install_info_backup);
        return Err(error);
    }
    drop(server);

    let current = app_directory.join("current");
    let cli = current.join("tyut-keepalive-cli.exe");
    let gui = current.join("tyut-keepalive.exe");
    let migration = !path_is_within(&legacy_exe, &app_directory);

    log("启动 Scoop 管理的新 GUI");
    let mut gui_process = match Command::new(&gui).spawn() {
        Ok(process) => process,
        Err(error) => {
            rollback(&root, previous_version.as_deref());
            return Err(error).context("无法启动 Scoop 版本 GUI");
        }
    };
    if let Err(error) = wait_for_backend(&mut gui_process, expected_version) {
        let _ = gui_process.kill();
        rollback(&root, previous_version.as_deref());
        restart_legacy(&legacy_exe, autostart);
        return Err(error);
    }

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
        let result = if autostart {
            run_cli(&cli, &["autostart", "enable"])
        } else {
            run_cli(&cli, &["autostart", "disable"])
        };
        if let Err(error) = result {
            rollback(&root, previous_version.as_deref());
            restart_legacy(&legacy_exe, autostart);
            return Err(error);
        }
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
    fn msi_product_code_must_be_a_guid() {
        assert!(is_msi_guid("{01234567-89AB-CDEF-0123-456789ABCDEF}"));
        assert!(!is_msi_guid("01234567-89AB-CDEF-0123-456789ABCDEF"));
        assert!(!is_msi_guid("{not-a-product-code}"));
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
}
