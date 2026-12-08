// SPDX-License-Identifier: MPL-2.0
//! The foreground CLI and GUI's private child-process protocol share this host.
use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tyut_keepalive_ipc as ipc;
// Reuse the reviewed native platform backends without the Tauri plugin.
#[path = "../../../vendor/tauri-plugin-power-monitor/src/platform/mod.rs"]
mod platform;
#[path = "../../../vendor/tauri-plugin-power-monitor/src/events.rs"]
mod events;
#[path = "../../../vendor/tauri-plugin-power-monitor/src/models.rs"]
mod models;
mod error;
mod power;
mod update;
#[cfg(windows)]
mod scoop;
use std::{
    io::{self, BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
};
use tyut_keepalive_core::{
    core::{config, credentials, dns},
    ownership::ServiceLock,
    state::{self, Event, Observer, Reply, Scheduler, SharedStatus, Status},
    telemetry::{Journal, Kind},
    APP_IDENTIFIER,
};

const PROTOCOL_VERSION: u32 = 1;
// Bound untrusted input, not network behavior. Requests contain only scalar
// controls, DNS addresses or credentials; responses use the journal's own cap.
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const HELP: &str = "TYUT Keepalive Rust CLI (development)\n\
  setup              设置账号和密码（隐藏密码）\n\
  clear              删除已保存凭据\n\
  migrate-credentials / clear-legacy-credentials  Linux 显式迁移/清除旧密钥库\n\
  dns list           显示校园 DNS\n\
  dns set [IP ...]   设置 DNS，空列表使用系统 DNS\n\
  run                前台自动保活（Ctrl+C 退出）\n\
  start / stop       启动或停止独立后台服务\n\
  status [--json]    查询后台状态\n\
  pause / resume     暂停或恢复\n\
  reconnect          立即重连\n\
  logs               运行记录\n\
  autostart enable|disable|status  用户自启\n\
  serve              私有管道 JSONL 服务（供客户端使用）\n\
  verify-update ARCHIVE SIG  校验签名更新归档（不自动覆盖）\n\
  --version          版本\n\
  --help             帮助\n\
先退出旧 GUI；不要同时运行旧版 v0.7.0。";

fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("无法找到用户数据目录")?.join(APP_IDENTIFIER))
}
fn encoded(account: &str, password: &str) -> Result<config::Credentials> {
    anyhow::ensure!(!account.trim().is_empty() && !password.is_empty(), "账号和密码不能为空");
    Ok(config::Credentials {
        account: config::xor_encode(account.trim()),
        password: config::xor_encode(password),
        saved_at: Some(tyut_keepalive_core::wall_clock::local_datetime(&jiff::Zoned::now())),
    })
}
fn dns_list(dir: &Path) -> Vec<String> {
    dns::load_servers(&dir.join("settings.json"))
        .unwrap_or_else(|_| dns::default_servers())
        .into_iter().map(|ip| ip.to_string()).collect()
}

struct HostObserver {
    journal: Arc<Mutex<Journal>>,
    human: bool,
    notification: Arc<Mutex<(u64, Option<Kind>)>>,
}
impl Observer for HostObserver {
    fn status(&self, status: &Status) {
        if self.human { tyut_keepalive_core::log(&status.message); }
    }
    fn state(&self, status: &Status, observation: Option<bool>, authenticated: bool) {
        if let Ok(mut journal) = self.journal.lock() {
            if let Some(kind) = journal.state(status.state, observation, authenticated) {
                if let Ok(mut item) = self.notification.lock() {
                    item.0 = item.0.wrapping_add(1);
                    item.1 = Some(kind);
                }
            }
        }
    }
    fn context_changed(&self, kind: Kind) {
        if let Ok(mut journal) = self.journal.lock() { journal.context_changed(kind); }
    }
    fn credentials_changed(&self) {
        if let Ok(mut journal) = self.journal.lock() { journal.reset_observation(); }
    }
}

struct Host {
    scheduler: Scheduler,
    status: SharedStatus,
    journal: Arc<Mutex<Journal>>,
    worker: Option<std::thread::JoinHandle<()>>,
    _lease: Arc<ServiceLock>,
    power: Option<power::Monitor>,
    notification: Arc<Mutex<(u64, Option<Kind>)>>,
    epoch: String,
}
impl Host {
    fn start(dir: PathBuf, human: bool) -> Result<Self> {
        let lease = Arc::new(ServiceLock::acquire(&dir)?);
        let status = SharedStatus::default();
        let journal = Arc::new(Mutex::new(Journal::open(dir.join("telemetry"))));
        let notification = Arc::new(Mutex::new((0, None)));
        let observer = HostObserver { journal: journal.clone(), human, notification: notification.clone() };
        let (scheduler, worker) = state::start_worker_locked(dir.clone(), status.clone(), observer, lease.clone())?;
        let power = power::Monitor::start(scheduler.clone());
        let epoch = format!("{}-{}", std::process::id(), jiff::Timestamp::now());
        Ok(Self { scheduler, status, journal, worker: Some(worker), _lease: lease,
            power, notification, epoch })
    }
    fn send(&self, event: Event) -> Result<()> {
        self.scheduler.send(event).map_err(|e| anyhow!(e))
    }
    fn reply(&self, build: impl FnOnce(Reply) -> Event) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.send(build(tx))?;
        rx.recv().context("后台调度器已停止")?.map_err(|e| anyhow!(e))?;
        Ok(Value::Null)
    }
    fn shutdown(&mut self) -> Result<()> {
        self.power.take();
        if let Some(worker) = self.worker.take() {
            let _ = self.send(Event::Shutdown);
            worker.join().map_err(|_| anyhow!("后台调度器异常退出"))?;
        }
        Ok(())
    }
    fn dispatch(&mut self, command: Command) -> Result<Value> {
        match command {
            Command::Status => {
                anyhow::ensure!(self.worker.as_ref().is_some_and(|w| !w.is_finished()), "后台调度器已退出");
                let mut value = serde_json::to_value(&*self.status.lock().map_err(|_| anyhow!("状态不可用"))?)?;
                let notification = self.notification.lock().map_err(|_| anyhow!("通知状态不可用"))?;
                value["notificationSeq"] = json!(notification.0);
                value["notification"] = json!(notification.1);
                value["serviceEpoch"] = json!(self.epoch);
                value["appVersion"] = json!(env!("CARGO_PKG_VERSION"));
                Ok(value)
            },
            Command::Telemetry => Ok(serde_json::to_value(self.journal.lock().map_err(|_| anyhow!("统计不可用"))?.snapshot())?),
            Command::DnsList => {
                let (tx, rx) = mpsc::channel();
                self.send(Event::GetDnsServers(tx))?;
                let servers = rx.recv().context("后台调度器已停止")?;
                Ok(json!(servers.into_iter().map(|ip| ip.to_string()).collect::<Vec<_>>()))
            },
            Command::DnsSet { servers } => {
                let servers = dns::parse_servers(&servers)?;
                self.reply(|tx| Event::SetDnsServers(servers, tx))
            }
            Command::Reconnect => { self.send(Event::Reconnect)?; Ok(Value::Null) }
            Command::Pause => self.reply(|tx| Event::SetPaused(true, Some(tx))),
            Command::Resume => self.reply(|tx| Event::SetPaused(false, Some(tx))),
            Command::Setup { account, password } => {
                let value = encoded(&account, &password)?;
                self.reply(|tx| Event::Save(value, tx))
            }
            Command::Clear => self.reply(Event::Clear),
            Command::Notifications { enabled } => Ok(json!(self.journal.lock().map_err(|_| anyhow!("统计不可用"))?.set_enabled(enabled).map_err(|e| anyhow!(e))?)),
            Command::Suspend => { self.send(Event::Suspend)?; Ok(Value::Null) }
            Command::Wake => { self.send(Event::Wake)?; Ok(Value::Null) }
            Command::AutostartStatus => Ok(json!(autostart(None)?)),
            Command::AutostartSet { enabled } => Ok(json!(autostart(Some(enabled))?)),
            Command::Shutdown => { self.shutdown()?; Ok(Value::Null) }
        }
    }
}
impl Drop for Host {
    fn drop(&mut self) { let _ = self.shutdown(); }
}

// No Debug implementation: requests may carry passwords.
#[derive(Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case", deny_unknown_fields)]
enum Command {
    Status, Telemetry, DnsList, DnsSet { servers: Vec<String> },
    Reconnect, Pause, Resume, Setup { account: String, password: String },
    Clear, Notifications { enabled: bool }, Shutdown, Suspend, Wake,
    AutostartStatus, AutostartSet { enabled: bool },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    request: Command,
}
fn decode(line: &[u8]) -> Result<Command> {
    let req: Request = serde_json::from_slice(line).map_err(|_| anyhow!("请求格式无效"))?;
    anyhow::ensure!(req.version == PROTOCOL_VERSION, "IPC 协议版本不匹配");
    Ok(req.request)
}
fn frame(input: &mut impl BufRead) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let n = input.take((MAX_REQUEST_BYTES + 1) as u64).read_until(b'\n', &mut line)?;
    if n == 0 { return Ok(None); }
    anyhow::ensure!(n <= MAX_REQUEST_BYTES && line.last() == Some(&b'\n'), "请求过大或缺少换行");
    Ok(Some(line))
}
fn respond(output: &mut impl Write, result: Result<Value>) -> Result<()> {
    let value = match result {
        Ok(data) => json!({"version": PROTOCOL_VERSION, "ok": true, "data": data}),
        Err(error) => json!({"version": PROTOCOL_VERSION, "ok": false, "error": error.to_string()}),
    };
    serde_json::to_writer(&mut *output, &value)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}
fn serve(dir: PathBuf) -> Result<()> {
    anyhow::ensure!(!io::stdin().is_terminal() && !io::stdout().is_terminal(),
        "serve 仅接受客户端创建的私有管道；请使用 run 进行前台保活");
    let mut host = Host::start(dir, false)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    // Logs use stderr; stdout contains exactly one JSON response per request.
    while let Some(line) = frame(&mut input)? {
        let command = decode(&line);
        let stopping = matches!(&command, Ok(Command::Shutdown));
        respond(&mut output, command.and_then(|c| host.dispatch(c)))?;
        if stopping { break; }
    }
    host.shutdown()
}

fn daemon(dir: PathBuf, human: bool) -> Result<()> {
    let mut host = Host::start(dir.clone(), human)?;
    let server = ipc::server::Server::bind(&dir)?;
    loop {
        if server.accept(|value| {
            let command = serde_json::from_value::<Command>(value).map_err(|_| anyhow!("IPC 请求无效"));
            let stop = matches!(&command, Ok(Command::Shutdown));
            (command.and_then(|c| host.dispatch(c)), stop)
        })? { break; }
    }
    host.shutdown()
}

fn autostart(enabled: Option<bool>) -> Result<bool> {
    let exe = std::env::current_exe()?;
    let mut builder = auto_launch::AutoLaunchBuilder::new();
    builder.set_app_name(APP_IDENTIFIER).set_app_path(exe.to_str().context("路径不是 UTF-8")?).set_args(&["daemon"]);
    #[cfg(target_os = "linux")]
    builder.set_linux_launch_mode(auto_launch::LinuxLaunchMode::Systemd);
    #[cfg(target_os = "macos")]
    builder.set_macos_launch_mode(auto_launch::MacOSLaunchMode::LaunchAgent);
    let launcher = builder.build()?;
    match enabled {
        Some(true) => launcher.enable()?,
        Some(false) => launcher.disable()?,
        None => (),
    }
    Ok(launcher.is_enabled()?)
}

fn main_result() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] | ["--help"] | ["-h"] => { println!("{HELP}"); return Ok(()); }
        ["--version"] | ["-V"] => { println!("tyut-keepalive-cli {}", env!("CARGO_PKG_VERSION")); return Ok(()); }
        _ => {}
    }
    let dir = data_dir()?;
    match args.as_slice() {
        ["verify-update", archive, signature] => println!("签名及版本验证通过：{}", update::verify(Path::new(archive), Path::new(signature))?),
        #[cfg(windows)]
        ["scoop-update", parent_pid, version, staging, legacy_exe, autostart] => {
            scoop::update(
                parent_pid.parse()?,
                version,
                Path::new(staging),
                Path::new(legacy_exe),
                autostart.parse()?,
            )?;
        }
        #[cfg(windows)]
        ["scoop-cleanup", parent_pid, legacy_exe, autostart] => {
            scoop::cleanup(
                parent_pid.parse()?,
                Path::new(legacy_exe),
                autostart.parse()?,
            )?;
        }
        ["run"] => daemon(dir, true)?,
        ["serve"] => serve(dir)?,
        ["daemon"] => daemon(dir, false)?,
        ["start"] => { println!("{}", ipc::ensure_running(&std::env::current_exe()?)?); }
        ["status"] | ["status", "--json"] => println!("{}", ipc::status()?),
        ["stop"] => { ipc::call(json!({"command":"shutdown"}))?; }
        ["pause"] => { ipc::call(json!({"command":"pause"}))?; }
        ["resume"] => { ipc::call(json!({"command":"resume"}))?; }
        ["reconnect"] => { ipc::call(json!({"command":"reconnect"}))?; }
        ["logs"] => println!("{}", ipc::call(json!({"command":"telemetry"}))?),
        ["autostart", "status"] => println!("{}", autostart(None)?),
        ["autostart", "enable"] => println!("{}", autostart(Some(true))?),
        ["autostart", "disable"] => println!("{}", autostart(Some(false))?),
        ["setup"] => {
            anyhow::ensure!(io::stdin().is_terminal(), "请在终端交互设置凭据");
            eprint!("校园网账号："); io::stderr().flush()?;
            let mut account = String::new();
            io::stdin().read_line(&mut account)?;
            #[cfg(target_os = "linux")]
            eprintln!("Linux 凭据保存为当前用户独占文件（非加密），无需解锁系统密钥库。");
            let password = rpassword::prompt_password("校园网密码：").context("无法从终端读取密码")?;
            if ipc::status().is_ok() {
                ipc::call(json!({"command":"setup","account":account.trim(),"password":password}))?;
            } else {
                let _lease = ServiceLock::acquire(&dir)?;
                credentials::save(&dir.join("config.enc"), &encoded(&account, &password)?)?;
            }
            #[cfg(target_os = "linux")]
            println!("凭据已保存到本地私有文件。");
            #[cfg(not(target_os = "linux"))]
            println!("凭据已保存到系统凭据库。");
        }
        ["clear"] => {
            if ipc::status().is_ok() { ipc::call(json!({"command":"clear"}))?; }
            else { let _lease = ServiceLock::acquire(&dir)?; credentials::clear(&dir.join("config.enc"))?; }
            println!("凭据已清除。");
            #[cfg(target_os = "linux")]
            eprintln!("如曾使用旧版本，旧系统密钥库记录不会自动删除或恢复；可执行 clear-legacy-credentials 清除。");
        }
        #[cfg(target_os = "linux")]
        ["migrate-credentials"] => {
            let _lease = ServiceLock::acquire(&dir)?;
            eprintln!("显式迁移旧密钥库，可能要求解锁；本地文件使用权限保护而非加密。");
            credentials::migrate_native(&dir.join("config.enc"))?;
            println!("旧凭据已迁移到本地私有文件。");
        }
        #[cfg(target_os = "linux")]
        ["clear-legacy-credentials"] => {
            let _lease = ServiceLock::acquire(&dir)?;
            eprintln!("清除旧密钥库记录，可能要求解锁；不影响当前本地凭据。");
            credentials::clear_native()?;
            println!("旧密钥库记录已清除。");
        }
        ["dns", "list"] => {
            let value = if ipc::status().is_ok() { ipc::call(json!({"command":"dns-list"}))? }
                else { json!(dns_list(&dir)) };
            println!("{}", serde_json::to_string_pretty(&value)?);
        },
        ["dns", "set", servers @ ..] => {
            let values = servers.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            let servers = dns::parse_servers(&values)?;
            if ipc::status().is_ok() { ipc::call(json!({"command":"dns-set","servers":values}))?; }
            else { let _lease = ServiceLock::acquire(&dir)?; dns::save_servers(&dir.join("settings.json"), &servers)?; }
            println!("DNS 配置已保存。");
        }
        _ => bail!("不支持的命令；请运行 --help"),
    }
    Ok(())
}
fn main() {
    if let Err(error) = main_result() {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol_rejects_invalid_version_without_echoing_input() {
        assert!(matches!(decode(br#"{"version":1,"request":{"command":"status"}}"#), Ok(Command::Status)));
        assert!(decode(br#"{"version":2,"request":{"command":"status"}}"#).is_err());
        let bad = decode(br#"{"version":1,"request":{"command":"setup","account":"secret-account"}}"#);
        assert!(matches!(bad, Err(e) if !e.to_string().contains("secret-account")));
    }
    #[test]
    fn frame_requires_bounded_complete_line() {
        assert_eq!(frame(&mut &b"{}\n"[..]).unwrap().unwrap(), b"{}\n");
        assert!(frame(&mut &b"{}"[..]).is_err());
        assert!(frame(&mut &vec![b'x'; MAX_REQUEST_BYTES+1][..]).is_err());
        assert!(frame(&mut &b""[..]).unwrap().is_none());
    }
}
