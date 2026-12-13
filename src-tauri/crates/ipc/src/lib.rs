// SPDX-License-Identifier: MPL-2.0
//! Loopback-only TLS RPC. A fresh certificate and random capability are scoped
//! to each daemon. OS-protected endpoint metadata is the only trust root.
use anyhow::{anyhow, ensure, Context, Result};
use rustls::{pki_types::{CertificateDer, ServerName}, ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{fs, io::{BufRead, BufReader, Read, Write}, net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf}, process::{Command as ProcessCommand, Stdio}, sync::Arc, time::{Duration, Instant}};

#[path = "../../../shared/identity.rs"]
mod identity;
pub use identity::{APP_DISPLAY_NAME, APP_IDENTIFIER, TEST_BUILD};
pub const VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Commands shared by the GUI, CLI and authenticated local IPC server.
/// Intentionally has no Debug implementation because Setup carries a password.
#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Command {
    Status, Telemetry, DnsList, DnsSet { servers: Vec<String> },
    Reconnect, Pause, Resume, Setup { account: String, password: String },
    Clear, Notifications { enabled: bool }, Shutdown, Suspend, Wake,
    AutostartStatus, AutostartSet { enabled: bool },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StdioRequest {
    version: u32,
    request: Command,
}

/// Decode the versioned JSONL request used by the CLI's private stdio mode.
/// Parse errors are deliberately generic so request credentials are never echoed.
pub fn decode_request(bytes: &[u8]) -> Result<Command> {
    let request: StdioRequest =
        serde_json::from_slice(bytes).map_err(|_| anyhow!("请求格式无效"))?;
    ensure!(request.version == VERSION, "IPC 协议版本不匹配");
    Ok(request.request)
}
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_DESCRIPTOR: u64 = 16 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const START_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint { version: u32, port: u16, certificate: Vec<u8>, token: [u8; 32] }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope { token: [u8; 32], version: u32, request: Value }

pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir().context("无法找到用户数据目录")?.join(APP_IDENTIFIER))
}
pub fn log(message: impl AsRef<str>) { eprintln!("{}", message.as_ref()); }

#[cfg(unix)]
fn private_dir(dir: &Path, create: bool) -> Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if create { fs::create_dir_all(dir)?; }
    let uid = unsafe { libc::geteuid() };
    let parent = fs::symlink_metadata(dir)?;
    ensure!(parent.is_dir() && parent.uid() == uid && parent.mode() & 0o022 == 0, "不安全的应用数据目录");
    let path = dir.join("ipc");
    if create {
        let mut builder = fs::DirBuilder::new(); builder.mode(0o700);
        match builder.create(&path) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    let meta = fs::symlink_metadata(&path)?;
    ensure!(meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0, "IPC 目录必须仅当前用户可访问");
    Ok(path)
}
#[cfg(windows)]
fn private_dir(dir: &Path, create: bool) -> Result<PathBuf> {
    let path = dir.join("ipc");
    if create { fs::create_dir_all(&path)?; }
    Ok(path)
}
#[cfg(windows)]
fn dpapi(data: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    use std::{ptr::{null, null_mut}, slice};
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN}};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len().try_into()?, pbData: data.as_ptr() as *mut u8 };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: input lives throughout the call, output is owned by LocalFree.
    // No machine-wide flag is used; UI prompts are forbidden.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        if ok == 0 { return Err(std::io::Error::last_os_error().into()); }
        ensure!(!output.pbData.is_null(), "DPAPI returned no data");
        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}
#[cfg(unix)]
fn protect(data: Vec<u8>, _encrypt: bool) -> Result<Vec<u8>> { Ok(data) }
#[cfg(windows)]
fn protect(data: Vec<u8>, encrypt: bool) -> Result<Vec<u8>> { dpapi(&data, encrypt) }

fn descriptor(dir: &Path) -> Result<Endpoint> {
    let path = private_dir(dir, false)?.join("endpoint");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(&path)?;
        ensure!(meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "IPC 端点文件权限不安全");
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(MAX_DESCRIPTOR + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_DESCRIPTOR, "IPC 端点文件过大");
    let endpoint: Endpoint = serde_json::from_slice(&protect(bytes, false)?)
        .map_err(|_| anyhow!("IPC 端点文件无效"))?;
    ensure!(endpoint.version == VERSION && endpoint.port != 0, "IPC 协议不匹配");
    Ok(endpoint)
}
fn line(reader: &mut impl BufRead, max: usize) -> Result<Vec<u8>> {
    let mut line = Vec::new();
    let n = reader.take((max + 1) as u64).read_until(b'\n', &mut line)?;
    ensure!(n > 0 && n <= max && line.last() == Some(&b'\n'), "IPC 帧不完整或超长");
    Ok(line)
}
fn write_json(writer: &mut impl Write, value: &impl Serialize, max: usize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() < max, "IPC 消息过大");
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}
fn client_config(endpoint: &Endpoint) -> Result<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from(endpoint.certificate.clone()))?;
    Ok(ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_root_certificates(roots).with_no_client_auth())
}
pub fn call_at(dir: &Path, request: Command) -> Result<Value> {
    let endpoint = descriptor(dir).context("后台服务未启动或端点不可用")?;
    let socket = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port)), Duration::from_secs(2))?;
    socket.set_read_timeout(Some(IO_TIMEOUT))?;
    socket.set_write_timeout(Some(IO_TIMEOUT))?;
    let conn = ClientConnection::new(Arc::new(client_config(&endpoint)?), ServerName::try_from("localhost")?)?;
    let mut stream = StreamOwned::new(conn, socket);
    let request = serde_json::to_value(request)?;
    write_json(&mut stream, &Envelope { token: endpoint.token, version: VERSION, request }, MAX_REQUEST_BYTES)?;
    let raw = line(&mut BufReader::new(&mut stream), MAX_RESPONSE)?;
    let response: Value = serde_json::from_slice(&raw).map_err(|_| anyhow!("IPC 响应无效"))?;
    ensure!(response["version"] == VERSION, "IPC 协议不匹配");
    if response["ok"] == true { Ok(response["data"].clone()) }
    else { Err(anyhow!("{}", response["error"].as_str().unwrap_or("后台操作失败"))) }
}
pub fn call(request: Command) -> Result<Value> { call_at(&data_dir()?, request) }
pub fn status() -> Result<Value> { call(Command::Status) }

pub fn ensure_running(executable: &Path) -> Result<Value> {
    if let Ok(value) = status() {
        ensure!(value["appVersion"] == env!("CARGO_PKG_VERSION"), "后台 CLI 版本不匹配，请停止旧服务再启动");
        return Ok(value);
    }
    let mut command = ProcessCommand::new(executable);
    command.arg("daemon").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x00000008 | 0x00000200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().context("无法启动内置 CLI")?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(value) = status() {
            // A GUI parent reaps the child without owning its lifetime.
            std::thread::spawn(move || { let _ = child.wait(); });
            ensure!(value["appVersion"] == env!("CARGO_PKG_VERSION"), "后台 CLI 版本不匹配");
            return Ok(value);
        }
        if Instant::now() >= deadline || child.try_wait()?.is_some() { break; }
        std::thread::sleep(Duration::from_millis(100));
    }
    status().context("后台启动未完成；请检查 CLI 和旧版本进程")
}
pub fn bundled_cli() -> Result<PathBuf> {
    let name = if cfg!(windows) { "tyut-keepalive-cli.exe" } else { "tyut-keepalive-cli" };
    let path = std::env::current_exe()?.parent().context("无可执行目录")?.join(name);
    ensure!(path.is_file(), "缺少内置 Rust CLI");
    Ok(path)
}

#[cfg(feature = "server")]
pub mod server {
    use super::*;
    use ring::rand::{SecureRandom, SystemRandom};
    use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig, ServerConnection};
    use std::net::TcpListener;

    pub struct Server { listener: TcpListener, config: Arc<ServerConfig>, endpoint: Endpoint }
    impl Server {
        /// Caller must hold the service lease while publishing.
        pub fn bind(dir: &Path) -> Result<Self> {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
            let rcgen::CertifiedKey { cert, signing_key } = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
            let certificate = cert.der().clone();
            let config = ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_no_client_auth()
                .with_single_cert(vec![certificate.clone()], PrivatePkcs8KeyDer::from(signing_key.serialize_der()).into())?;
            let mut token = [0;32];
            SystemRandom::new().fill(&mut token).map_err(|_| anyhow!("随机数生成失败"))?;
            let endpoint = Endpoint { version: VERSION, port: listener.local_addr()?.port(), certificate: certificate.to_vec(), token };
            let path = private_dir(dir, true)?;
            let mut file = tempfile::NamedTempFile::new_in(&path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                file.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            file.write_all(&protect(serde_json::to_vec(&endpoint)?, true)?)?;
            file.as_file().sync_all()?;
            file.persist(path.join("endpoint")).map_err(|e| e.error)?;
            Ok(Self { listener, config: Arc::new(config), endpoint })
        }
        /// One bounded request per connection; only authenticated requests
        /// may enter the serial command dispatcher.
        pub fn accept(&self, mut dispatch: impl FnMut(Result<Command>) -> (Result<Value>, bool)) -> Result<bool> {
            let (socket, _) = self.listener.accept()?;
            socket.set_read_timeout(Some(IO_TIMEOUT))?;
            socket.set_write_timeout(Some(IO_TIMEOUT))?;
            let conn = ServerConnection::new(self.config.clone())?;
            let mut stream = StreamOwned::new(conn, socket);
            let request = (|| -> Result<Value> {
                let raw = line(&mut BufReader::new(&mut stream), MAX_REQUEST_BYTES)?;
                let message: Envelope = serde_json::from_slice(&raw).map_err(|_| anyhow!("IPC 请求无效"))?;
                ensure!(message.version == VERSION, "IPC 协议不匹配");
                #[allow(deprecated)]
                ring::constant_time::verify_slices_are_equal(&self.endpoint.token, &message.token)
                    .map_err(|_| anyhow!("IPC 认证失败"))?;
                Ok(message.request)
            })();
            let command = match request {
                Ok(value) => serde_json::from_value::<Command>(value)
                    .map_err(|_| anyhow!("IPC 请求无效")),
                Err(_) => return Ok(false),
            };
            let (result, stop) = dispatch(command);
            let response = match result {
                Ok(data) => json!({"version": VERSION, "ok": true, "data": data}),
                Err(error) => json!({"version": VERSION, "ok": false, "error": error.to_string()}),
            };
            let _ = write_json(&mut stream, &response, MAX_RESPONSE);
            Ok(stop)
        }
    }
}


#[cfg(test)]
mod protocol_tests {
    use super::*;

    #[test]
    fn command_wire_format_is_stable_and_rejects_unknown_fields() {
        let value = serde_json::to_value(Command::DnsSet {
            servers: vec!["223.5.5.5".to_string()],
        }).unwrap();
        assert_eq!(value, json!({
            "command": "dns-set",
            "servers": ["223.5.5.5"]
        }));
        assert!(serde_json::from_value::<Command>(json!({
            "command": "dns-set",
            "servers": ["223.5.5.5"],
            "unexpected": true
        })).is_err());
    }

    #[test]
    fn stdio_decoder_checks_version_without_echoing_credentials() {
        assert!(matches!(
            decode_request(br#"{"version":1,"request":{"command":"status"}}"#),
            Ok(Command::Status)
        ));
        assert!(decode_request(br#"{"version":2,"request":{"command":"status"}}"#).is_err());
        let error = match decode_request(
            br#"{"version":1,"request":{"command":"setup","account":"secret-account"}}"#
        ) {
            Ok(_) => panic!("invalid setup request was accepted"),
            Err(error) => error,
        };
        assert!(!error.to_string().contains("secret-account"));
    }
}

#[cfg(all(test, feature = "server"))]
mod tests {
    use super::*;
    #[test]
    fn authenticated_round_trip_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            let server = server::Server::bind(dir.path()).unwrap();
            let handle = std::thread::spawn(move || {
                assert!(server.accept(|request| {
                    (request.and_then(|command| serde_json::to_value(command).map_err(anyhow::Error::from)), true)
                }).unwrap());
            });
            let response = call_at(dir.path(), Command::Status).unwrap();
            assert_eq!(response, json!({"command":"status"}));
            handle.join().unwrap();
        }
    }
    #[test]
    fn incorrect_capability_cannot_dispatch() {
        let dir = tempfile::tempdir().unwrap();
        let server = server::Server::bind(dir.path()).unwrap();
        let mut endpoint = descriptor(dir.path()).unwrap();
        endpoint.token[0] ^= 1;
        let path = private_dir(dir.path(), false).unwrap().join("endpoint");
        fs::write(path, protect(serde_json::to_vec(&endpoint).unwrap(), true).unwrap()).unwrap();
        let handle = std::thread::spawn(move || {
            assert!(!server.accept(|_| panic!("unauthorized dispatch")).unwrap());
        });
        assert!(call_at(dir.path(), Command::Status).is_err());
        handle.join().unwrap();
    }
}
