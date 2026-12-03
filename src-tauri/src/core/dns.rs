// SPDX-License-Identifier: MPL-2.0

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::Path,
    time::{Duration, Instant},
};

use crate::{core::cancel::Cancellation, log, LOGIN_DOMAIN};

// Four sequential servers keep worst-case DNS wait below the 15-second
// authentication HTTP timeout (2 seconds per upstream).
const MAX_DNS_SERVERS: usize = 4;
const DNS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn default_servers() -> Vec<IpAddr> {
    vec![
        IpAddr::V4(Ipv4Addr::new(202, 207, 240, 225)),
        IpAddr::V4(Ipv4Addr::new(202, 207, 247, 227)),
    ]
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredDnsSettings {
    #[serde(default = "default_servers")]
    servers: Vec<IpAddr>,
}

pub(crate) fn validate_servers(servers: &[IpAddr]) -> Result<()> {
    anyhow::ensure!(servers.len() <= MAX_DNS_SERVERS, "最多配置 {MAX_DNS_SERVERS} 个 DNS 服务器");
    let mut unique = HashSet::new();
    for server in servers {
        anyhow::ensure!(
            !server.is_unspecified()
                && !server.is_multicast()
                && *server != IpAddr::V4(Ipv4Addr::BROADCAST),
            "DNS 服务器必须使用有效的单播 IP 地址"
        );
        anyhow::ensure!(unique.insert(*server), "DNS 服务器地址不能重复");
    }
    Ok(())
}

pub(crate) fn parse_servers(values: &[String]) -> Result<Vec<IpAddr>> {
    let servers = values
        .iter()
        .map(|value| {
            value
                .trim()
                .parse::<IpAddr>()
                .with_context(|| format!("DNS 地址无效：{value}"))
        })
        .collect::<Result<Vec<_>>>()?;
    validate_servers(&servers)?;
    Ok(servers)
}

pub(crate) fn load_servers(path: &Path) -> Result<Vec<IpAddr>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(default_servers()),
        Err(error) => return Err(error.into()),
    };
    let settings: StoredDnsSettings =
        serde_json::from_str(&raw).context("DNS 配置文件格式无效")?;
    validate_servers(&settings.servers)?;
    Ok(settings.servers)
}

pub(crate) fn save_servers(path: &Path, servers: &[IpAddr]) -> Result<()> {
    validate_servers(servers)?;
    let parent = path.parent().context("DNS 配置目录无效")?;
    fs::create_dir_all(parent)?;
    let raw = serde_json::to_vec_pretty(&StoredDnsSettings {
        servers: servers.to_vec(),
    })?;
    let temporary = path.with_file_name(format!("settings-{}.tmp", rand::random::<u64>()));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)?;
    file.write_all(&raw)?;
    file.sync_all()?;
    drop(file);
    // Windows rename does not replace an existing destination.
    #[cfg(windows)]
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&temporary, path)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

fn get_u16(data: &[u8], offset: usize) -> Result<u16> {
    let bytes = data.get(offset..offset + 2).context("DNS 数据被截断")?;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

fn skip_dns_name(data: &[u8], mut offset: usize) -> Result<usize> {
    loop {
        let len = *data.get(offset).context("DNS 名称被截断")?;
        if len == 0 {
            return Ok(offset + 1);
        }
        if len & 0xc0 == 0xc0 {
            data.get(offset + 1).context("DNS 指针被截断")?;
            return Ok(offset + 2);
        }
        if len & 0xc0 != 0 {
            bail!("DNS 标签长度非法");
        }
        offset += 1 + len as usize;
        if offset > data.len() {
            bail!("DNS 标签超出数据范围");
        }
    }
}

fn parse_dns_response(data: &[u8], expected_id: u16) -> Result<Vec<Ipv4Addr>> {
    if data.len() < 12 || get_u16(data, 0)? != expected_id {
        bail!("DNS 响应 ID 不匹配或长度不足");
    }
    let flags = get_u16(data, 2)?;
    if flags & 0x8000 == 0 || flags & 0x000f != 0 || flags & 0x0200 != 0 {
        bail!("DNS 响应标志错误或被截断");
    }
    let mut offset = 12;
    for _ in 0..get_u16(data, 4)? {
        offset = skip_dns_name(data, offset)?;
        data.get(offset..offset + 4).context("DNS 问题不完整")?;
        offset += 4;
    }
    let mut addresses = Vec::new();
    for _ in 0..get_u16(data, 6)? {
        offset = skip_dns_name(data, offset)?;
        data.get(offset..offset + 10).context("DNS 记录头不完整")?;
        let record_type = get_u16(data, offset)?;
        let record_class = get_u16(data, offset + 2)?;
        let data_length = get_u16(data, offset + 8)? as usize;
        offset += 10;
        let raw = data
            .get(offset..offset + data_length)
            .context("DNS 记录值不完整")?;
        if record_type == 1 && record_class == 1 && data_length == 4 {
            let addr = Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3]);
            if !addresses.contains(&addr) {
                addresses.push(addr);
            }
        }
        offset += data_length;
    }
    if addresses.is_empty() {
        bail!("校园 DNS 没有返回 IPv4 A 记录");
    }
    Ok(addresses)
}

// Cache only direct A answers whose question and owner match the exact query.
// Complex CNAME/compression forms remain usable through the existing parser,
// but deliberately are not persisted without validated chain lifetimes.
fn direct_answer_ttl(data: &[u8], question: &[u8]) -> Option<Duration> {
    if get_u16(data, 4).ok()? != 1 || get_u16(data, 2).ok()? & 0x7800 != 0 {
        return None;
    }
    if data.get(12..12 + question.len())? != question {
        return None;
    }
    let name = question.get(..question.len().checked_sub(4)?)?;
    let mut offset = 12 + question.len();
    let mut minimum = u32::MAX;
    let count = get_u16(data, 6).ok()?;
    if count == 0 { return None; }
    for _ in 0..count {
        let end = skip_dns_name(data, offset).ok()?;
        let owner = data.get(offset..end)?;
        // Either uncompressed exact name or a pointer to the question.
        if owner != name && owner != [0xc0, 0x0c] { return None; }
        if get_u16(data, end).ok()? != 1 || get_u16(data, end + 2).ok()? != 1 ||
            get_u16(data, end + 8).ok()? != 4 { return None; }
        let ttl = u32::from_be_bytes(data.get(end + 4..end + 8)?.try_into().ok()?);
        // RFC 2181 high-bit TTL is zero.
        if ttl == 0 || ttl & 0x8000_0000 != 0 { return None; }
        minimum = minimum.min(ttl);
        offset = end + 14;
        data.get(..offset)?;
    }
    Some(Duration::from_secs(minimum as u64))
}

fn query_campus_dns(server: IpAddr, host: &str) -> Result<(Vec<Ipv4Addr>, Option<Duration>)> {
    let id: u16 = rand::random();
    let mut packet = Vec::new();
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&0x0100_u16.to_be_bytes());
    packet.extend_from_slice(&1_u16.to_be_bytes());
    packet.extend_from_slice(&[0_u8; 6]);
    for part in host.split('.') {
        if part.is_empty() || part.len() > 63 || !part.is_ascii() {
            bail!("DNS 查询域名无效");
        }
        packet.push(part.len() as u8);
        packet.extend_from_slice(part.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 1, 0, 1]);
    let bind_address = if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let socket = UdpSocket::bind(bind_address)?;
    socket.set_read_timeout(Some(DNS_TIMEOUT))?;
    socket.set_write_timeout(Some(DNS_TIMEOUT))?;
    socket.connect(SocketAddr::new(server, 53))?;
    socket.send(&packet)?;
    let mut buf = [0_u8; 4096];
    let len = socket.recv(&mut buf)?;
    let data = &buf[..len];
    Ok((parse_dns_response(data, id)?, direct_answer_ttl(data, &packet[12..])))
}

fn campus_host_ips(
    cancelled: &Cancellation,
    servers: &[IpAddr],
) -> Result<(Vec<Ipv4Addr>, Option<Duration>)> {
    let mut errors = Vec::new();
    for server in servers.iter().copied() {
        anyhow::ensure!(!cancelled.is_cancelled(), "DNS 查询已取消");
        let response = query_campus_dns(server, LOGIN_DOMAIN);
        anyhow::ensure!(!cancelled.is_cancelled(), "DNS 查询已取消");
        match response {
            Ok(addresses) => {
                log("自定义校园 DNS 解析成功");
                return Ok(addresses);
            }
            Err(error) => errors.push(format!("{server}: {error:#}")),
        }
    }
    if errors.is_empty() {
        bail!("未配置自定义 DNS 服务器");
    }
    bail!("自定义 DNS 解析失败：{}", errors.join("; "))
}

// A single positive entry scoped to the current network context.
#[derive(Default)]
pub(crate) struct DnsCache {
    entry: Option<(Instant, Vec<Ipv4Addr>)>,
}
impl DnsCache {
    pub(crate) fn clear(&mut self) { self.entry = None; }
    fn get(&mut self, now: Instant) -> Option<Vec<Ipv4Addr>> {
        if let Some((expires, addresses)) = &self.entry {
            if now < *expires { return Some(addresses.clone()); }
        }
        self.clear();
        None
    }
    fn remember(&mut self, started: Instant, addresses: &[Ipv4Addr], ttl: Option<Duration>) {
        self.entry = ttl.filter(|ttl| !ttl.is_zero()).and_then(|ttl| started.checked_add(ttl))
            .map(|end| (end, addresses.to_vec()));
    }
    pub(crate) fn resolve(
        &mut self,
        cancelled: &Cancellation,
        servers: &[IpAddr],
    ) -> Result<Vec<Ipv4Addr>> {
        anyhow::ensure!(!cancelled.is_cancelled(), "DNS 查询已取消");
        let started = Instant::now();
        if let Some(addresses) = self.get(started) { return Ok(addresses); }
        let (addresses, ttl) = campus_host_ips(cancelled, servers)?;
        self.remember(started, &addresses, ttl);
        Ok(addresses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempSettings(std::path::PathBuf);
    impl TempSettings {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "tyut-dns-settings-{}-{}", std::process::id(), rand::random::<u64>()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> std::path::PathBuf { self.0.join("settings.json") }
    }
    impl Drop for TempSettings {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn defaults_match_the_two_campus_resolvers_in_priority_order() {
        assert_eq!(
            default_servers(),
            vec![
                IpAddr::V4(Ipv4Addr::new(202, 207, 240, 225)),
                IpAddr::V4(Ipv4Addr::new(202, 207, 247, 227)),
            ]
        );
    }

    #[test]
    fn dns_settings_validate_and_round_trip_ipv4_ipv6_and_system_only_mode() {
        let temp = TempSettings::new();
        let path = temp.file();
        assert_eq!(load_servers(&path).unwrap(), default_servers());
        let servers = parse_servers(&[
            "1.1.1.1".into(),
            "2001:4860:4860::8888".into(),
        ]).unwrap();
        save_servers(&path, &servers).unwrap();
        assert_eq!(load_servers(&path).unwrap(), servers);
        save_servers(&path, &[]).unwrap();
        assert!(load_servers(&path).unwrap().is_empty());
    }

    #[test]
    fn dns_settings_reject_duplicates_invalid_addresses_and_too_many_servers() {
        assert!(parse_servers(&["1.1.1.1".into(), "1.1.1.1".into()]).is_err());
        assert!(parse_servers(&["not-an-ip".into()]).is_err());
        assert!(parse_servers(&["0.0.0.0".into()]).is_err());
        assert!(parse_servers(&[
            "1.1.1.1".into(), "8.8.8.8".into(), "9.9.9.9".into(),
            "4.4.4.4".into(), "208.67.222.222".into(),
        ]).is_err());
        assert!(validate_servers(&[]).is_ok());
    }

    #[test]
    fn parse_dns_a_record() {
        let mut dns = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        dns.extend_from_slice(&[3, b'f', b'o', b'o', 0, 0, 1, 0, 1]);
        dns.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 1, 2, 3, 4]);
        assert_eq!(
            parse_dns_response(&dns, 0x1234).unwrap(),
            vec![Ipv4Addr::new(1, 2, 3, 4)]
        );
    }

    #[test]
    fn direct_ttl_requires_matching_question_and_all_answer_owners() {
        let mut dns = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0, 0];
        let question = [3, b'f', b'o', b'o', 0, 0, 1, 0, 1];
        dns.extend_from_slice(&question);
        dns.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4, 1, 2, 3, 4]);
        dns.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 10, 0, 4, 1, 2, 3, 5]);
        assert_eq!(direct_answer_ttl(&dns, &question), Some(Duration::from_secs(10)));
        let mut wrong = question;
        wrong[1] = b'b';
        assert_eq!(direct_answer_ttl(&dns, &wrong), None);
        let end = dns.len();
        dns[end - 15] = 0x0d; // second answer owner pointer
        assert_eq!(direct_answer_ttl(&dns, &question), None);
        dns[end - 15] = 0x0c;
        assert_eq!(direct_answer_ttl(&dns, &question), Some(Duration::from_secs(10)));
        dns[end - 10] = 0x80; // second answer TTL high bit
        assert_eq!(direct_answer_ttl(&dns, &question), None);
        dns[end - 10] = 0;
        dns[end - 7] = 0; // second answer TTL zero
        assert_eq!(direct_answer_ttl(&dns, &question), None);
    }

    #[test]
    fn ttl_cache_expires_and_never_caches_unvalidated_answers() {
        let now = Instant::now();
        let addresses = vec![Ipv4Addr::new(1, 2, 3, 4)];
        let mut cache = DnsCache::default();
        cache.remember(now, &addresses, Some(Duration::from_secs(30)));
        assert_eq!(cache.get(now + Duration::from_secs(29)), Some(addresses.clone()));
        assert_eq!(cache.get(now + Duration::from_secs(30)), None);
        cache.remember(now, &addresses, Some(Duration::from_secs(30)));
        cache.clear();
        assert_eq!(cache.get(now), None);
        cache.remember(now, &addresses, None);
        assert_eq!(cache.get(now), None);
        cache.remember(now, &addresses, Some(Duration::ZERO));
        assert_eq!(cache.get(now), None);
    }

    #[test]
    fn reject_wrong_dns_id() {
        let dns = [0u8; 12];
        assert!(parse_dns_response(&dns, 0x1234).is_err());
    }
}
