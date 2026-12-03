// SPDX-License-Identifier: MPL-2.0

use anyhow::{bail, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use regex::Regex;
use reqwest::{
    blocking::Client,
    header::{HeaderMap, HeaderValue, ACCEPT, LOCATION, REFERER, USER_AGENT},
    redirect::Policy,
    Url,
};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
use std::thread;

use crate::{
    config::{xor_encode, Credentials},
    core::cancel::Cancellation,
    dns::DnsCache,
    log, LOGIN_DOMAIN, LOGIN_HOST, LOGIN_USER_AGENT, PORTAL_URL, REFERER_URL, TARGET,
    USER_AGENT_VALUE,
};

fn local_ip() -> Result<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect(format!("{TARGET}:80"))?;
    match socket.local_addr()?.ip() {
        IpAddr::V4(ip) => Ok(ip),
        _ => bail!("无法获取 IPv4 本地地址"),
    }
}

fn local_mac(ip: Ipv4Addr) -> Result<String> {
    for interface in netdev::get_interfaces() {
        if interface.ipv4_addrs().contains(&ip) {
            if let Some(mac) = interface.mac_addr {
                return Ok(mac.to_string().replace(':', "").to_ascii_lowercase());
            }
        }
    }
    bail!("未找到 {ip} 对应网卡的 MAC；可通过 --mac 手动指定")
}

pub(crate) fn client(campus_ips: Option<Vec<Ipv4Addr>>) -> Result<Client> {
    let mut builder = Client::builder()
        .no_proxy()
        .cookie_store(true)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15));
    if let Some(ips) = campus_ips {
        let addrs: Vec<_> = ips
            .into_iter()
            .map(|ip| SocketAddr::new(IpAddr::V4(ip), 804))
            .collect();
        builder = builder.resolve_to_addrs(LOGIN_DOMAIN, &addrs);
    }
    Ok(builder.build()?)
}

// Positive reachability evidence is scoped to the responding endpoint.
// Prefer the existing probe; a different provider is a fallback, not a vote.
const CONNECTIVITY_PROBES: [&str; 2] = [
    "https://connect.rom.miui.com/generate_204",
    "https://connectivitycheck.platform.hicloud.com/generate_204",
];

// Do not share login sessions or even retain cookies from probe responses.
pub(crate) fn probe_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?)
}

// Replaced by the scheduler on network/credential context changes.
#[derive(Default)]
pub(crate) struct NetworkResources {
    probe: Option<Client>,
    dns: DnsCache,
}
impl NetworkResources {
    pub(crate) fn probe(&mut self) -> Result<Client> {
        if self.probe.is_none() { self.probe = Some(probe_client()?); }
        Ok(self.probe.as_ref().expect("probe initialized").clone())
    }
    pub(crate) fn clear_failed_auth(&mut self) { self.dns.clear(); }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkObservation {
    Online,
    Captive,
    Unknown,
}

impl NetworkObservation {
    pub(crate) fn observed(self) -> Option<bool> {
        match self {
            Self::Online => Some(true),
            Self::Captive => Some(false),
            Self::Unknown => None,
        }
    }
}

fn portal_redirect(location: &str) -> bool {
    let Ok(base) = Url::parse(PORTAL_URL) else { return false; };
    let Ok(url) = base.join(location) else { return false; };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty() && url.password().is_none()
        && (url.host_str() == Some(LOGIN_DOMAIN)
            || (url.host_str() == base.host_str()
                && url.query_pairs().any(|(key, _)| key == "v46ip" || key == "wlan_user_ip")))
}

fn portal_body(body: &str) -> bool {
    portal_client_ip(body).is_some()
}

fn portal_client_ip(body: &str) -> Option<Ipv4Addr> {
    // Compile fixed protocol patterns once.
    static PATTERNS: OnceLock<[Regex; 2]> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| [
        r#"v46ip\s*[:=]\s*["']([^"']+)["']"#,
        r#"wlan_user_ip["']?\s*[:=]\s*["']([^"']+)["']"#,
    ].map(|pattern| Regex::new(pattern).expect("static portal IP pattern")));
    for re in patterns {
        if let Some(ip) = re.captures(body)
            .and_then(|capture| capture.get(1))
            .and_then(|matched| matched.as_str().parse::<Ipv4Addr>().ok())
        {
            return Some(ip);
        }
    }
    None
}

fn check_network_at(client: &Client, probes: &[&str], portal: &str, cancelled: &Cancellation) -> NetworkObservation {
    for url in probes {
        if cancelled.is_cancelled() { return NetworkObservation::Unknown; }
        if let Ok(response) = client.get(*url).timeout(Duration::from_secs(3)).send() {
            if response.status() == reqwest::StatusCode::NO_CONTENT {
                return NetworkObservation::Online;
            }
        }
    }
    if cancelled.is_cancelled() { return NetworkObservation::Unknown; }
    if let Ok(response) = client.get(portal).timeout(Duration::from_secs(5)).send() {
        if response.status().is_redirection() {
            if response.headers().get(LOCATION).and_then(|h| h.to_str().ok()).is_some_and(portal_redirect) {
                return NetworkObservation::Captive;
            }
        } else if response.status().is_success() && response.text().is_ok_and(|body| portal_body(&body)) {
            return NetworkObservation::Captive;
        }
    }
    NetworkObservation::Unknown
}

pub(crate) fn check_network(client: &Client, cancelled: &Cancellation) -> NetworkObservation {
    check_network_at(client, &CONNECTIVITY_PROBES, PORTAL_URL, cancelled)
}

fn portal_ip(client: &Client, cancelled: &Cancellation) -> Result<Option<Ipv4Addr>> {
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    log(format!("访问 Portal：{PORTAL_URL}"));
    let mut url = Url::parse(PORTAL_URL)?;
    let mut response = client
        .get(url.clone())
        .timeout(Duration::from_secs(10))
        .send()?;
    for _ in 0..10 {
        anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
        if !response.status().is_redirection() {
            break;
        }
        let location = match response.headers().get(LOCATION) {
            Some(header) => header.to_str()?.to_owned(),
            None => break,
        };
        url = url.join(&location)?;
        // Preserve campus redirect compatibility, but reject non-HTTP schemes
        // and embedded user credentials; authentication always uses LOGIN_HOST.
        anyhow::ensure!(matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none(),
            "Portal 重定向地址不安全");
        log("Portal 收到重定向响应");
        response = client
            .get(url.clone())
            .timeout(Duration::from_secs(10))
            .send()?;
    }
    if response.status().is_redirection() && response.headers().contains_key(LOCATION) {
        bail!("Portal 重定向次数过多");
    }
    if !response.status().is_success() {
        bail!("Portal HTTP 状态异常：{}", response.status());
    }
    let html = response.text()?;
    let ip = portal_client_ip(&html);
    if ip.is_some() { log("Portal 提取到客户端 IP"); }
    Ok(ip)
}

fn protocol_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(REFERER, HeaderValue::from_static(REFERER_URL));
    headers.insert(USER_AGENT, HeaderValue::from_static(USER_AGENT_VALUE));
    headers
}

fn timestamp_param() -> Result<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    Ok(((now % 10_000) + 500).to_string())
}

fn load_config(client: &Client, ip: Ipv4Addr, mac: &str) -> Result<()> {
    let ip_encoded = xor_encode(&STANDARD.encode(ip.to_string()));
    let mac_encoded = xor_encode(mac);
    let params = vec![
        ("callback", xor_encode("dr1003")),
        ("program_index", String::new()),
        ("wlan_vlan_id", xor_encode("46")),
        ("wlan_user_ip", ip_encoded),
        ("wlan_user_ipv6", String::new()),
        ("wlan_user_ssid", String::new()),
        ("wlan_user_areaid", String::new()),
        ("wlan_ac_ip", String::new()),
        ("wlan_ap_mac", mac_encoded.clone()),
        ("gw_id", mac_encoded),
        ("jsVersion", xor_encode("4.X")),
        ("encrypt", "1".to_owned()),
        ("v", timestamp_param()?),
        ("lang", "zh".to_owned()),
    ];
    log("请求 loadConfig ...");
    let response = client
        .get(format!("{LOGIN_HOST}/eportal/portal/page/loadConfig"))
        .headers(protocol_headers())
        .query(&params)
        .timeout(Duration::from_secs(15))
        .send()
        .map_err(|error| error.without_url())?;
    let status = response.status();
    if !status.is_success() {
        bail!("loadConfig 返回 HTTP {status}");
    }
    let _body = response.text().map_err(|error| error.without_url())?;
    log("loadConfig 请求完成");
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoginOutcome {
    Success,
    BadPassword,
    Indeterminate,
}

fn normalized_message(message: &str) -> &str {
    message.trim().trim_end_matches(['。', '！', '!', ' '])
}

fn rejected_message(message: &str) -> bool {
    // Only recognized rejection phrases at the start of a structured message.
    // A localized help suffix may follow punctuation, not arbitrary substrings.
    let first = message.split(['，', '。', '！', '；', ',', '!', ';']).next().unwrap_or("").trim();
    matches!(first, "密码错误" | "用户密码错误" | "密码不正确" | "账号或密码错误" | "用户名或密码错误" | "账号或密码不正确")
}

pub(crate) fn interpret_login(text: &str) -> LoginOutcome {
    let text = text.trim();
    match normalized_message(text) {
        "已在线" => return LoginOutcome::Success,
        "密码错误" => return LoginOutcome::BadPassword,
        _ => {}
    }
    let payload = if let Some(rest) = text.strip_prefix("dr1004(") {
        match rest.strip_suffix(");").or_else(|| rest.strip_suffix(')')) {
            Some(value) => value,
            None => return LoginOutcome::Indeterminate,
        }
    } else { text };
    if !payload.trim_start().starts_with('{') {
        return LoginOutcome::Indeterminate;
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum ResultCode {
        Number(i64),
        Text(String),
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        result: Option<ResultCode>,
        #[serde(alias = "message")]
        msg: Option<String>,
    }
    let Ok(reply) = serde_json::from_str::<Reply>(payload) else {
        return LoginOutcome::Indeterminate;
    };
    let result = match reply.result {
        Some(ResultCode::Number(value)) => Some(value),
        Some(ResultCode::Text(value)) => match value.parse::<i64>() {
            Ok(value) => Some(value),
            Err(_) => return LoginOutcome::Indeterminate,
        },
        None => None,
    };
    let message = reply.msg.as_deref().map(normalized_message).unwrap_or("");
    match (result, message) {
        (Some(1), "认证成功" | "已在线") => LoginOutcome::Success,
        (Some(0) | None, "已在线") => LoginOutcome::Success,
        (code, message) if code != Some(1) && rejected_message(message) => LoginOutcome::BadPassword,
        _ => LoginOutcome::Indeterminate,
    }
}

fn login_reply(response: reqwest::blocking::Response) -> Result<LoginOutcome> {
    let status = response.status();
    if !status.is_success() {
        bail!("登录接口 HTTP 状态异常：{status}");
    }
    let body = response.text().map_err(|error| error.without_url())?;
    Ok(interpret_login(&body))
}

fn login(client: &Client, ip: Ipv4Addr, credentials: &Credentials, cancelled: &Cancellation) -> Result<LoginOutcome> {
    let params = vec![
        ("callback", xor_encode("dr1004")),
        ("login_method", xor_encode("1")),
        ("user_account", credentials.account.clone()),
        ("user_password", credentials.password.clone()),
        ("wlan_user_ip", xor_encode(&ip.to_string())),
        ("wlan_user_ipv6", String::new()),
        ("wlan_user_mac", xor_encode("000000000000")),
        ("wlan_ac_ip", String::new()),
        ("wlan_ac_name", String::new()),
        ("mac_type", xor_encode("0")),
        ("authex_enable", String::new()),
        ("jsVersion", xor_encode("4.3")),
        ("web", xor_encode("0")),
        ("terminal_type", xor_encode("1")),
        ("lang", xor_encode("zh-cn")),
        ("user_agent", xor_encode(LOGIN_USER_AGENT)),
        ("enable_r3", xor_encode("0")),
        ("v", timestamp_param()?),
        ("encrypt", "1".to_owned()),
    ];
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    log("请求 login ...");
    let response = client
        .get(format!("{LOGIN_HOST}/eportal/portal/login"))
        .headers(protocol_headers())
        .query(&params)
        .timeout(Duration::from_secs(15))
        .send()
        .map_err(|error| error.without_url())?;
    let outcome = login_reply(response)?;
    match outcome {
        LoginOutcome::Success => log("登录接口确认成功或已在线"),
        LoginOutcome::BadPassword => log("登录失败：密码错误"),
        LoginOutcome::Indeterminate => log("登录响应无法确认结果；将检测网络连通性"),
    }
    Ok(outcome)
}

// The preflight is deliberately credential-free. A failed or cancelled
// preflight must never be followed by credential submission.
fn authenticate_after_preflight(
    cancelled: &Cancellation,
    preflight: impl FnOnce() -> Result<()>,
    submit: impl FnOnce() -> Result<LoginOutcome>,
) -> Result<LoginOutcome> {
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    preflight()?;
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    submit()
}

fn custom_dns_or_system(
    result: Result<Vec<Ipv4Addr>>,
    cancelled: &Cancellation,
) -> Result<Option<Vec<Ipv4Addr>>> {
    match result {
        Ok(addresses) => Ok(Some(addresses)),
        Err(error) if cancelled.is_cancelled() => Err(error),
        Err(_) => {
            log("自定义 DNS 全部失败或未配置，回退系统 DNS");
            Ok(None)
        }
    }
}

pub(crate) fn attempt_login(
    resources: &mut NetworkResources,
    credentials: &Credentials,
    mac_override: Option<&str>,
    cancelled: &Cancellation,
    dns_servers: &[IpAddr],
) -> Result<(LoginOutcome, NetworkObservation)> {
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    let ip = local_ip()?;
    let mac = match mac_override {
        Some(mac) => mac.to_owned(),
        None => local_mac(ip)?,
    };
    log("已获取本机网络接口信息");
    let resolved_ips = custom_dns_or_system(
        resources.dns.resolve(cancelled, dns_servers),
        cancelled,
    )?;
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    let client = client(resolved_ips)?;
    // Portal discovery is advisory; a missing or unfamiliar page must not
    // permanently block recovery. Never follow a rejected redirect again.
    // The credential-free HTTPS loadConfig at the fixed campus host remains
    // a mandatory gate before the login request.
    let user_ip = match portal_ip(&client, cancelled) {
        Ok(Some(discovered)) => discovered,
        Ok(None) | Err(_) => {
            log("Portal 未提供可用客户端 IP，尝试本机地址");
            ip
        }
    };
    log("已确定认证使用的客户端 IP");
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    let outcome = authenticate_after_preflight(
        cancelled,
        || load_config(&client, user_ip, &mac),
        || {
            anyhow::ensure!(cancelled.wait(Duration::from_millis(500)), "认证任务已取消");
            login(&client, user_ip, credentials, cancelled)
        },
    )?;
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    // Use an independent client; never send the login session to the public probe.
    let observation = if outcome == LoginOutcome::BadPassword {
        NetworkObservation::Unknown
    } else {
        resources.probe().map(|probe| check_network(&probe, cancelled))
            .unwrap_or(NetworkObservation::Unknown)
    };
    anyhow::ensure!(!cancelled.is_cancelled(), "认证任务已取消");
    Ok((outcome, observation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_dns_failure_falls_back_to_system_dns_but_cancellation_does_not() {
        let addresses = vec![Ipv4Addr::new(192, 0, 2, 10)];
        assert_eq!(
            custom_dns_or_system(Ok(addresses.clone()), &Cancellation::new()).unwrap(),
            Some(addresses)
        );
        assert_eq!(
            custom_dns_or_system(Err(anyhow::anyhow!("DNS timeout")), &Cancellation::new()).unwrap(),
            None
        );
        let cancelled = Cancellation::new();
        cancelled.cancel();
        assert!(custom_dns_or_system(
            Err(anyhow::anyhow!("DNS query cancelled")),
            &cancelled,
        ).is_err());
    }

    #[test]
    fn login_status_is_conservative_for_timeout() {
        assert_eq!(
            interpret_login(r#"dr1004({"result":1,"msg":"认证成功"})"#),
            LoginOutcome::Success
        );
        assert_eq!(interpret_login("已在线"), LoginOutcome::Success);
        assert_eq!(interpret_login("密码错误"), LoginOutcome::BadPassword);
        assert_eq!(interpret_login("认证超时"), LoginOutcome::Indeterminate);
    }

    #[test]
    fn structured_login_rejects_false_success() {
        use LoginOutcome::*;
        for text in [
            r#"{"result":10,"msg":"认证成功"}"#,
            r#"{"result":1,"msg":"密码错误"}"#,
            r#"{"result":0,"msg":"认证成功"}"#,
            r#"{"result":0,"msg":"尚未在线"}"#,
            r#"{"nested":{"result":1,"msg":"认证成功"}}"#,
            r#"[1,"认证成功"]"#,
            r#"{"result":1,"msg":"认证成功","result":0}"#,
            r#"other({"result":1,"msg":"认证成功"})"#,
            r#"dr1004({"result":1,"msg":"认证成功"}) trailing"#,
            "<html>认证成功 已在线</html>",
        ] {
            assert_eq!(interpret_login(text), Indeterminate, "{text}");
        }
        assert_eq!(interpret_login(r#"dr1004({"result":1,"msg":"认证成功"});"#), Success);
        assert_eq!(interpret_login(r#"{"result":0,"msg":"已在线"}"#), Success);
        assert_eq!(interpret_login(r#"{"result":0,"msg":"密码错误"}"#), BadPassword);
    }

    #[test]
    fn portal_evidence_is_not_online() {
        assert!(portal_redirect("https://drcom.tyut.edu.cn:804/eportal/portal/index"));
        assert!(portal_redirect("/?wlan_user_ip=192.0.2.1"));
        assert!(!portal_redirect("https://example.org/"));
        assert!(!portal_redirect("https://drcom.tyut.edu.cn.example.org/"));
        assert!(!portal_redirect("https://user@drcom.tyut.edu.cn/"));
        assert!(!portal_redirect("/"));
        assert!(portal_body("var v46ip = '192.0.2.1';"));
        assert!(!portal_body("<html>Server unavailable</html>"));
        assert_eq!(NetworkObservation::Captive.observed(), Some(false));
        assert_eq!(NetworkObservation::Unknown.observed(), None);
        assert_eq!(NetworkObservation::Online.observed(), Some(true));
        assert!(!portal_body("var wlan_user_ip = 'invalid';"));
        assert!(!portal_body("<html>wlan_user_ip documentation</html>"));
    }

    #[test]
    fn structured_legacy_variants_and_password_protection() {
        use LoginOutcome::*;
        assert_eq!(interpret_login(r#"dr1004({"result":"1","msg":"认证成功！"});"#), Success);
        assert_eq!(interpret_login(r#"{"result":"0","message":"账号或密码错误，请重新输入"}"#), BadPassword);
        assert_eq!(interpret_login(r#"{"result":2,"msg":"用户密码错误"}"#), BadPassword);
        assert_eq!(interpret_login(r#"{"result":0,"msg":"不是密码错误"}"#), Indeterminate);
        assert_eq!(interpret_login(r#"{"result":"x","msg":"已在线"}"#), Indeterminate);
        assert_eq!(interpret_login(r#"{"result":1,"msg":"认证成功，密码错误"}"#), Indeterminate);
        assert_eq!(interpret_login(r#"{"result":0,"msg":"已在线","message":"密码错误"}"#), Indeterminate);
    }

    // A finite, loopback-only HTTP fixture. No public DNS, TLS or campus
    // access in CI; production TLS/redirect policy is never disabled.
    fn mock_http(replies: Vec<(&'static str, &'static str, &'static str, &'static str)>) -> (String, thread::JoinHandle<()>) {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener, time::Instant};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = thread::spawn(move || {
            for (path, status, headers, body) in replies {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => thread::sleep(Duration::from_millis(1)),
                        Err(e) => panic!("mock request {path} not received: {e}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.split_whitespace().nth(1), Some(path));
                loop {
                    line.clear();
                    let n = reader.read_line(&mut line).unwrap();
                    if n == 0 || line == "\r\n" { break; }
                    let lower = line.to_ascii_lowercase();
                    assert!(!lower.starts_with("cookie:") && !lower.starts_with("authorization:"));
                }
                drop(reader);
                write!(stream, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len()).unwrap();
            }
            // The fixture also rejects unexpected extra requests (e.g. redirect
            // following) through the response sequence / outcome assertions.
        });
        (format!("http://{address}"), handle)
    }

    fn observe_mock(replies: Vec<(&'static str, &'static str, &'static str, &'static str)>) -> NetworkObservation {
        let (base, server) = mock_http(replies);
        let primary = format!("{base}/primary");
        let fallback = format!("{base}/fallback");
        let portal = format!("{base}/portal");
        let outcome = check_network_at(&probe_client().unwrap(), &[&primary, &fallback], &portal, &Cancellation::new());
        server.join().unwrap();
        outcome
    }

    #[test]
    fn http_probe_fallback_and_captive_classification() {
        use NetworkObservation::*;
        assert_eq!(observe_mock(vec![("/primary", "204 No Content", "", "")]), Online);
        assert_eq!(observe_mock(vec![
            ("/primary", "503 Service Unavailable", "", ""),
            ("/fallback", "204 No Content", "", ""),
        ]), Online);
        assert_eq!(observe_mock(vec![
            ("/primary", "302 Found", "Location: /unexpected\r\n", ""),
            ("/fallback", "200 OK", "Set-Cookie: probe=not-retained\r\n", "arbitrary HTML"),
            ("/portal", "302 Found", "Location: https://drcom.tyut.edu.cn:804/eportal/portal/index\r\n", ""),
        ]), Captive);
        assert_eq!(observe_mock(vec![
            ("/primary", "503 Service Unavailable", "", ""),
            ("/fallback", "503 Service Unavailable", "", ""),
            ("/portal", "200 OK", "", "var v46ip = '192.0.2.1';"),
        ]), Captive);
        assert_eq!(observe_mock(vec![
            ("/primary", "503 Service Unavailable", "", ""),
            ("/fallback", "503 Service Unavailable", "", ""),
            ("/portal", "200 OK", "", "unrecognized page"),
        ]), Unknown);
    }

    #[test]
    fn actual_http_login_reply_checks_status_and_structure() {
        let (base, server) = mock_http(vec![
            ("/rejected", "503 Service Unavailable", "", r#"{"result":1,"msg":"认证成功"}"#),
            ("/login", "200 OK", "", r#"dr1004({"result":"0","msg":"密码错误，请重试"});"#),
        ]);
        let client = probe_client().unwrap();
        assert!(login_reply(client.get(format!("{base}/rejected")).send().unwrap()).is_err());
        assert_eq!(login_reply(client.get(format!("{base}/login")).send().unwrap()).unwrap(), LoginOutcome::BadPassword);
        server.join().unwrap();
    }

    #[test]
    fn failed_or_cancelled_preflight_never_submits_credentials() {
        let (base, server) = mock_http(vec![("/config", "503 Service Unavailable", "", "")]);
        let client = probe_client().unwrap();
        let cancelled = Cancellation::new();
        let result = authenticate_after_preflight(&cancelled, || {
            let response = client.get(format!("{base}/config")).send()?;
            anyhow::ensure!(response.status().is_success(), "preflight failed");
            Ok(())
        }, || panic!("credential submission after failed preflight"));
        assert!(result.is_err());
        server.join().unwrap();
        let result = authenticate_after_preflight(&cancelled, || {
            cancelled.cancel();
            Ok(())
        }, || panic!("credential submission after cancellation"));
        assert!(result.is_err());
    }

    #[test]
    fn reused_probe_client_reuses_http_connection() {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            for _ in 0..2 {
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                loop {
                    line.clear();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" { break; }
                }
                drop(reader);
                stream.write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: keep-alive\r\n\r\n").unwrap();
            }
        });
        let mut resources = NetworkResources::default();
        let cancelled = Cancellation::new();
        for _ in 0..2 {
            assert_eq!(check_network_at(&resources.probe().unwrap(), &[&url], &url, &cancelled), NetworkObservation::Online);
        }
        server.join().unwrap();
    }

    #[test]
    fn cancelled_probe_does_not_contact_endpoints() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cancelled = Cancellation::new();
        cancelled.cancel();
        assert_eq!(check_network_at(&probe_client().unwrap(), &[&url], &url, &cancelled), NetworkObservation::Unknown);
        assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
    }
}
