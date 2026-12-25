//! Поиск телефона с DroidCam: mDNS и сканирование подсети.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant};

pub const DEFAULT_PORT: u16 = 4747;
const SERVICES: [&str; 2] = ["_droidcamobs._tcp.local.", "_droidcam._tcp.local."];

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub host: String,
    pub port: u16,
    /// нашёлся по mDNS — это точно DroidCam, а не просто открытый порт
    pub confirmed: bool,
}

pub fn local_ipv4() -> Vec<Ipv4Addr> {
    let mut ips: Vec<Ipv4Addr> = Vec::new();
    if let Ok(name) = std::env::var("COMPUTERNAME") {
        if let Ok(addrs) = (name.as_str(), 0).to_socket_addrs() {
            for a in addrs {
                if let IpAddr::V4(v4) = a.ip() {
                    ips.push(v4);
                }
            }
        }
    }
    // адрес интерфейса по умолчанию (пакеты не отправляются)
    if let Ok(s) = UdpSocket::bind("0.0.0.0:0") {
        if s.connect("10.255.255.255:1").is_ok() {
            if let Ok(SocketAddr::V4(a)) = s.local_addr() {
                ips.push(*a.ip());
            }
        }
    }
    ips.retain(|ip| !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified());
    ips.sort();
    ips.dedup();
    ips
}

fn encode_name(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for part in name.trim_matches('.').split('.') {
        out.push(part.len() as u8);
        out.extend_from_slice(part.as_bytes());
    }
    out.push(0);
    out
}

fn skip_name(data: &[u8], mut pos: usize) -> usize {
    while pos < data.len() {
        let n = data[pos] as usize;
        if n == 0 {
            return pos + 1;
        }
        if n & 0xC0 == 0xC0 {
            return pos + 2;
        }
        pos += 1 + n;
    }
    pos
}

fn parse_srv_port(data: &[u8]) -> Option<u16> {
    if data.len() < 12 {
        return None;
    }
    let rd = |p: usize| -> Option<u16> { Some(u16::from_be_bytes([*data.get(p)?, *data.get(p + 1)?])) };
    let qd = rd(4)?;
    let total = rd(6)? as u32 + rd(8)? as u32 + rd(10)? as u32;
    let mut pos = 12;
    for _ in 0..qd {
        pos = skip_name(data, pos) + 4;
    }
    for _ in 0..total {
        pos = skip_name(data, pos);
        let rtype = rd(pos)?;
        let rdlen = rd(pos + 8)? as usize;
        pos += 10;
        if rtype == 33 && rdlen >= 6 {
            return rd(pos + 4); // SRV: priority, weight, port, target
        }
        pos += rdlen;
    }
    None
}

pub fn mdns_scan(timeout: Duration) -> Vec<(String, u16)> {
    let mut found: BTreeMap<String, u16> = BTreeMap::new();
    let mut socks = Vec::new();
    let mut ips = local_ipv4();
    if ips.is_empty() {
        ips.push(Ipv4Addr::UNSPECIFIED);
    }
    for ip in ips {
        let Ok(s) = UdpSocket::bind((ip, 0)) else { continue };
        let _ = s.set_multicast_ttl_v4(1);
        let _ = s.set_nonblocking(true);
        for svc in SERVICES {
            // QU-вопрос (unicast-ответ), тип PTR
            let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            q.extend_from_slice(&encode_name(svc));
            q.extend_from_slice(&[0, 12, 0x80, 0x01]);
            let _ = s.send_to(&q, "224.0.0.251:5353");
        }
        socks.push(s);
    }
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline && !socks.is_empty() {
        for s in &socks {
            if let Ok((n, addr)) = s.recv_from(&mut buf) {
                let data = &buf[..n];
                let lower: Vec<u8> = data.iter().map(|b| b.to_ascii_lowercase()).collect();
                if lower.windows(8).any(|w| w == b"droidcam") {
                    found.insert(addr.ip().to_string(), parse_srv_port(data).unwrap_or(DEFAULT_PORT));
                }
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    found.into_iter().collect()
}

pub fn subnet_scan(port: u16, timeout: Duration) -> Vec<String> {
    let mut targets = Vec::new();
    for ip in local_ipv4() {
        let o = ip.octets();
        for i in 1..255u8 {
            if i != o[3] {
                targets.push(Ipv4Addr::new(o[0], o[1], o[2], i));
            }
        }
    }
    let mut hits = Vec::new();
    for chunk in targets.chunks(128) {
        let handles: Vec<_> = chunk
            .iter()
            .map(|ip| {
                let ip = *ip;
                std::thread::spawn(move || {
                    TcpStream::connect_timeout(&SocketAddr::from((ip, port)), timeout).ok().map(|_| ip.to_string())
                })
            })
            .collect();
        for h in handles {
            if let Ok(Some(ip)) = h.join() {
                hits.push(ip);
            }
        }
    }
    hits
}

/// Служба, объявленная в сети: имя экземпляра и адрес.
#[derive(Clone, Debug, PartialEq)]
pub struct Service {
    pub instance: String,
    pub addr: SocketAddr,
}

fn read_name(data: &[u8], mut pos: usize) -> Option<String> {
    let mut out = String::new();
    for _ in 0..64 {
        let n = *data.get(pos)? as usize;
        if n == 0 {
            return Some(out);
        }
        if n & 0xC0 == 0xC0 {
            pos = (n & 0x3F) << 8 | *data.get(pos + 1)? as usize;
            continue;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(data.get(pos + 1..pos + 1 + n)?));
        pos += 1 + n;
    }
    None // указатели по кругу
}

/// Записи SRV нужной службы из ответа mDNS: (имя экземпляра, порт). Прощания (TTL 0) не в счёт.
fn parse_services(data: &[u8], service: &str) -> Vec<(String, u16)> {
    let rd = |p: usize| data.get(p..p + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let mut out = Vec::new();
    let mut walk = || -> Option<()> {
        let total = rd(6)? as u32 + rd(8)? as u32 + rd(10)? as u32;
        let mut pos = 12;
        for _ in 0..rd(4)? {
            pos = skip_name(data, pos) + 4;
        }
        for _ in 0..total {
            let name = read_name(data, pos)?;
            pos = skip_name(data, pos);
            let (kind, ttl, len) = (rd(pos)?, (rd(pos + 4)? as u32) << 16 | rd(pos + 6)? as u32, rd(pos + 8)? as usize);
            pos += 10;
            if kind == 33 && ttl > 0 && len >= 6 {
                if let Some(i) = name.to_ascii_lowercase().strip_suffix(service).and_then(|n| n.strip_suffix('.')) {
                    out.push((name[..i.len()].to_string(), rd(pos + 4)?));
                }
            }
            pos += len;
        }
        Some(())
    };
    walk();
    out
}

/// Опрос одной службы: выходит сразу, как только нашёлся подходящий экземпляр.
pub fn browse(service: &str, timeout: Duration, want: impl Fn(&Service) -> bool) -> Vec<Service> {
    let mut query = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    query.extend_from_slice(&encode_name(service));
    query.extend_from_slice(&[0, 12, 0x80, 0x01]);
    let mut ips = local_ipv4();
    if ips.is_empty() {
        ips.push(Ipv4Addr::UNSPECIFIED);
    }
    let socks: Vec<UdpSocket> = ips.into_iter().filter_map(|ip| UdpSocket::bind((ip, 0)).ok()).collect();
    for s in &socks {
        let _ = s.set_multicast_ttl_v4(1);
        let _ = s.set_nonblocking(true);
        let _ = s.send_to(&query, "224.0.0.251:5353");
    }
    let end = Instant::now() + timeout;
    let mut buf = [0u8; 9000];
    while Instant::now() < end {
        for s in &socks {
            while let Ok((n, from)) = s.recv_from(&mut buf) {
                let found: Vec<Service> = parse_services(&buf[..n], service)
                    .into_iter()
                    .map(|(instance, port)| Service { instance, addr: SocketAddr::new(from.ip(), port) })
                    .filter(|s| want(s))
                    .collect();
                if !found.is_empty() {
                    return found;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Vec::new()
}

/// Лучшие — первыми. Занимает 1–2 секунды, вызывать из фонового потока.
pub fn discover(port: u16) -> Vec<Found> {
    let mut out: Vec<Found> = mdns_scan(Duration::from_millis(1200))
        .into_iter()
        .map(|(host, port)| Found { host, port, confirmed: true })
        .collect();
    for host in subnet_scan(port, Duration::from_millis(400)) {
        if !out.iter().any(|f| f.host == host) {
            out.push(Found { host, port, confirmed: false });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(encode_name("_a._tcp.local."), b"\x02_a\x04_tcp\x05local\x00");
    }

    #[test]
    fn services() {
        let answer = |ttl: u8| {
            let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
            p.extend_from_slice(&encode_name("AB-12._camo._tcp.local"));
            p.extend_from_slice(&[0, 33, 0x80, 1, 0, 0, 0, ttl, 0, 8, 0, 0, 0, 0, 0x12, 0x8B, 0xC0, 0x0C]);
            p
        };
        assert_eq!(parse_services(&answer(120), "_camo._tcp.local"), [("AB-12".to_string(), 4747)]);
        assert!(parse_services(&answer(120), "_camopairing._tcp.local").is_empty());
        assert!(parse_services(&answer(0), "_camo._tcp.local").is_empty());
        let mut looped = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0xC0, 0x0C];
        looped.extend_from_slice(&[0; 20]);
        assert!(parse_services(&looped, "_camo._tcp.local").is_empty());
    }

    #[test]
    fn srv_port() {
        // заголовок: 0 вопросов, 1 ответ; имя-указатель, тип SRV, длина 8, порт 4747
        let mut p = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        p.extend_from_slice(&[0xC0, 0x0C, 0, 33, 0, 1, 0, 0, 0, 10, 0, 8, 0, 0, 0, 0, 0x12, 0x8B, 0xC0, 0x0C]);
        assert_eq!(parse_srv_port(&p), Some(4747));
        assert_eq!(parse_srv_port(&[0u8; 5]), None);
    }
}
