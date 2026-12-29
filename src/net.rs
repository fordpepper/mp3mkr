//! Web requests.

use crate::USER_AGENT;
use std::io::Read;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::LazyLock;
use std::time::Duration;

fn agent_with(timeout: Option<Duration>) -> ureq::Agent {
    let mut b = ureq::AgentBuilder::new().user_agent(USER_AGENT).redirects(8);
    if let Some(t) = timeout {
        b = b.timeout(t);
    } else {
        b = b.timeout_connect(Duration::from_secs(30)).timeout_read(Duration::from_secs(60));
    }
    if crate::is_android() && !std::path::Path::new("/etc/resolv.conf").exists() {
        b = b.resolver(PublicDns);
    }
    b.build()
}

/// For pages and API calls: everything must arrive within a minute.
pub static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| agent_with(Some(Duration::from_secs(60))));
/// For big downloads: no limit on the whole transfer, only on silence.
pub static AGENT_LONG: LazyLock<ureq::Agent> = LazyLock::new(|| agent_with(None));

pub fn host_of(u: &str) -> String {
    let rest = u.split("://").nth(1).unwrap_or(u);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_string()
}

fn read_body(r: ureq::Response, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut b = Vec::new();
    r.into_reader().take(limit).read_to_end(&mut b)?;
    Ok(b)
}

/// GET with retries on network errors, 429 and 5xx.
pub fn get(u: &str, hdr: &[(&str, &str)]) -> Result<Vec<u8>, String> {
    let mut last = String::new();
    for attempt in 0..3u64 {
        let mut req = AGENT.get(u).set("Accept-Language", "en-US,en;q=0.9");
        for (k, v) in hdr {
            req = req.set(k, v);
        }
        match req.call() {
            Ok(r) => return read_body(r, 64 << 20).map_err(|e| e.to_string()),
            Err(ureq::Error::Status(code, _)) if code == 429 || code >= 500 => {
                last = format!("HTTP {code}");
                std::thread::sleep(Duration::from_secs((attempt + 1) * 3));
            }
            Err(ureq::Error::Status(code, _)) => return Err(format!("HTTP {code} from {}", host_of(u))),
            Err(e) => {
                last = short_err(&e);
                std::thread::sleep(Duration::from_secs(attempt + 1));
            }
        }
    }
    Err(last)
}

/// Like get, but the answer's status code is kept (no retries).
pub fn get_status(u: &str) -> Result<(u16, Vec<u8>), String> {
    get_status_with(u, &[])
}

/// The same with headers.
pub fn get_status_with(u: &str, hdr: &[(&str, &str)]) -> Result<(u16, Vec<u8>), String> {
    let mut req = AGENT.get(u);
    for (k, v) in hdr {
        req = req.set(k, v);
    }
    match req.call() {
        Ok(r) => {
            let s = r.status();
            Ok((s, read_body(r, 64 << 20).unwrap_or_default()))
        }
        Err(ureq::Error::Status(code, r)) => Ok((code, read_body(r, 1 << 20).unwrap_or_default())),
        Err(e) => Err(short_err(&e)),
    }
}

pub fn post_json(u: &str, body: &str, hdr: &[(&str, &str)]) -> Result<(u16, Vec<u8>), String> {
    let mut req = AGENT.post(u).set("Content-Type", "application/json");
    for (k, v) in hdr {
        req = req.set(k, v);
    }
    match req.send_string(body) {
        Ok(r) => {
            let s = r.status();
            Ok((s, read_body(r, 32 << 20).map_err(|e| e.to_string())?))
        }
        Err(ureq::Error::Status(code, r)) => Ok((code, read_body(r, 1 << 20).unwrap_or_default())),
        Err(e) => Err(short_err(&e)),
    }
}

/// Whether a URL answers 200 (offline: yes, so pictures show once online).
pub fn exists(u: &str) -> bool {
    match AGENT.head(u).call() {
        Ok(r) => r.status() == 200,
        Err(ureq::Error::Status(..)) => false,
        Err(_) => true,
    }
}

pub fn short_err(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(c, r) => format!("HTTP {c} from {}", host_of(r.get_url())),
        ureq::Error::Transport(t) => {
            let s = t.to_string();
            s.split(": ").last().unwrap_or(&s).to_string()
        }
    }
}

/// Downloads a big file, reporting progress.
pub fn download(u: &str, dest: &std::path::Path, mut progress: impl FnMut(u64, u64)) -> Result<(), String> {
    let r = match AGENT_LONG.get(u).call() {
        Ok(r) => r,
        Err(e) => return Err(short_err(&e)),
    };
    let total: u64 = r.header("Content-Length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let tmp = dest.with_extension("download");
    let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    let mut rd = r.into_reader();
    let mut buf = vec![0u8; 256 << 10];
    let mut n = 0u64;
    let mut last = std::time::Instant::now();
    loop {
        let k = rd.read(&mut buf).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        std::io::Write::write_all(&mut f, &buf[..k]).map_err(|e| e.to_string())?;
        n += k as u64;
        if last.elapsed() > Duration::from_millis(300) {
            last = std::time::Instant::now();
            progress(n, total);
        }
    }
    drop(f);
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- Android: DNS without resolv.conf

/// Android keeps no /etc/resolv.conf for programs like this one: ask public
/// DNS servers directly (a minimal DNS client for A and AAAA records).
struct PublicDns;

impl ureq::Resolver for PublicDns {
    fn resolve(&self, netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        if let Ok(a) = netloc.to_socket_addrs() {
            let v: Vec<_> = a.collect();
            if !v.is_empty() {
                return Ok(v);
            }
        }
        let (host, port) = netloc.rsplit_once(':').ok_or_else(|| std::io::Error::other("bad address"))?;
        let port: u16 = port.parse().map_err(|_| std::io::Error::other("bad port"))?;
        let mut last = std::io::Error::other("no DNS answer");
        for server in ["1.1.1.1:53", "8.8.8.8:53", "9.9.9.9:53"] {
            for qtype in [1u16, 28] {
                match dns_query(server, host, qtype) {
                    Ok(ips) if !ips.is_empty() => return Ok(ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect()),
                    Ok(_) => {}
                    Err(e) => last = e,
                }
            }
        }
        Err(last)
    }
}

pub fn dns_query(server: &str, host: &str, qtype: u16) -> std::io::Result<Vec<std::net::IpAddr>> {
    let sock = UdpSocket::bind("0.0.0.0:0")?;
    sock.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut id = [0u8; 2];
    let _ = getrandom::getrandom(&mut id);
    let mut q = vec![id[0], id[1], 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(std::io::Error::other("bad host name"));
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.extend_from_slice(&[0, (qtype >> 8) as u8, qtype as u8, 0, 1]);
    sock.send_to(&q, server)?;
    let mut buf = [0u8; 1500];
    let n = sock.recv(&mut buf)?;
    let b = &buf[..n];
    if n < 12 || b[0] != id[0] || b[1] != id[1] {
        return Err(std::io::Error::other("bad DNS answer"));
    }
    let an = u16::from_be_bytes([b[6], b[7]]) as usize;
    let mut i = 12;
    // skip the question
    let skip_name = |mut i: usize| -> Option<usize> {
        loop {
            let l = *b.get(i)? as usize;
            if l == 0 {
                return Some(i + 1);
            }
            if l & 0xC0 == 0xC0 {
                return Some(i + 2);
            }
            i += 1 + l;
        }
    };
    i = skip_name(i).ok_or_else(|| std::io::Error::other("bad DNS answer"))? + 4;
    let mut out = Vec::new();
    for _ in 0..an {
        i = match skip_name(i) {
            Some(j) => j,
            None => break,
        };
        if i + 10 > n {
            break;
        }
        let t = u16::from_be_bytes([b[i], b[i + 1]]);
        let len = u16::from_be_bytes([b[i + 8], b[i + 9]]) as usize;
        let d = i + 10;
        if d + len > n {
            break;
        }
        if t == 1 && len == 4 {
            out.push(std::net::IpAddr::from([b[d], b[d + 1], b[d + 2], b[d + 3]]));
        } else if t == 28 && len == 16 {
            let mut a = [0u8; 16];
            a.copy_from_slice(&b[d..d + 16]);
            out.push(std::net::IpAddr::from(a));
        }
        i = d + len;
    }
    Ok(out)
}

/// Percent-encoding for a query value (like Go's url.QueryEscape).
pub fn query_escape(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            b' ' => o.push('+'),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

pub fn query_unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1
            }
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1
                    }
                }
            }
            c => {
                out.push(c);
                i += 1
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The path part of a URL, and its query parameters.
pub fn split_url(u: &str) -> (String, Vec<(String, String)>) {
    let u = u.split('#').next().unwrap_or(u);
    let (path, q) = u.split_once('?').unwrap_or((u, ""));
    let params = q
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (query_unescape(k), query_unescape(v))
        })
        .collect();
    (path.to_string(), params)
}

/// The path of an absolute URL ("https://h/a/b?x" -> "/a/b").
pub fn url_path(u: &str) -> String {
    let rest = u.split("://").nth(1).unwrap_or("");
    let p = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    p.split(['?', '#']).next().unwrap_or("/").to_string()
}

pub fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find(';').filter(|&e| e <= 10);
        let ent = end.map(|e| &rest[1..e]);
        let rep = match ent {
            Some("amp") => Some("&".to_string()),
            Some("lt") => Some("<".into()),
            Some("gt") => Some(">".into()),
            Some("quot") => Some("\"".into()),
            Some("apos") | Some("#39") => Some("'".into()),
            Some(e) if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32).map(String::from),
            Some(e) if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32).map(String::from),
            _ => None,
        };
        match (rep, end) {
            (Some(r), Some(e)) => {
                out.push_str(&r);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helpers() {
        assert_eq!(host_of("https://music.apple.com/at/x"), "music.apple.com");
        assert_eq!(query_escape("a b&c"), "a+b%26c");
        assert_eq!(query_unescape("EgWKAQIIAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D"), "EgWKAQIIAWoQEAMQBBAJEAoQBRAREBAQFQ==");
        assert_eq!(html_unescape("Tom &amp; Jerry &#39;x&#39; &bogus"), "Tom & Jerry 'x' &bogus");
        assert_eq!(url_path("https://open.spotify.com/playlist/abc?si=1"), "/playlist/abc");
    }
}
