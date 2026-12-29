//! A small web server for the page: one thread per connection, keep-alive,
//! server-sent events for live updates. Only requests from the page itself
//! are accepted (and, in server mode, from browsers that have the key).

use crate::sched::HAD_WINDOW;
use crate::state::*;
use crate::{api, no_browser, platform, port, server_mode, APP_NAME};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::Duration;

static UI_HTML: &[u8] = include_bytes!("../ui.html");
static FONTS: [(&str, &[u8]); 2] = [
    ("adwaita-mono-regular.woff2", include_bytes!("../fonts/adwaita-mono-regular.woff2")),
    ("adwaita-mono-bold.woff2", include_bytes!("../fonts/adwaita-mono-bold.woff2")),
];

/// Identifies this build, so starting a different version can replace a running one.
pub fn build_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(UI_HTML);
        if let Ok(st) = std::env::current_exe().and_then(std::fs::metadata) {
            let mt = st.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
            h.update(format!("{} {}", st.len(), mt).as_bytes());
        }
        h.update(crate::VERSION.as_bytes());
        h.finalize()[..6].iter().map(|b| format!("{b:02x}")).collect()
    })
}

// ---------------------------------------------------------------- starting

/// Listens on the port. When another mp3mkr has it: the same build is just
/// opened (returns None); an older idle one is asked to quit.
pub fn listen(port: u16, everywhere: bool) -> Option<TcpListener> {
    let addr = if everywhere { SocketAddr::from(([0, 0, 0, 0], port)) } else { SocketAddr::from(([127, 0, 0, 1], port)) };
    match TcpListener::bind(addr) {
        Ok(l) => return Some(l),
        Err(e) if everywhere => {
            eprintln!("cannot use port {port}: {e}\nIs the server already running? Stop it with -stop, or pick another port with -port.");
            std::process::exit(1);
        }
        Err(_) => {}
    }
    let url = format!("http://127.0.0.1:{port}/");
    let local = |path: &str| -> Option<String> {
        let r = ureq::AgentBuilder::new().timeout(Duration::from_secs(3)).build().get(&format!("{url}{path}")).call().ok()?;
        r.into_string().ok()
    };
    if local("api/ping").as_deref() != Some(APP_NAME) {
        eprintln!("cannot listen on {addr}: port in use by another program");
        std::process::exit(1);
    }
    // the terminal version keeps the page too: open it there, both show the same
    if local("api/version").as_deref() == Some(build_tag()) || local("api/state").map(|s| s.contains(r#""terminal":true"#)).unwrap_or(false) {
        println!("mp3mkr is already running: {url}");
        if !no_browser() {
            platform::open_browser(&url);
        }
        return None;
    }
    if local("api/state").map(|s| s.contains(r#""state":"syncing""#)).unwrap_or(false) {
        println!("Another mp3mkr version is syncing right now; opening it instead: {url}");
        if !no_browser() {
            platform::open_browser(&url);
        }
        return None;
    }
    println!("Replacing the other running mp3mkr version…");
    let _ = ask_to_quit(port);
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(200));
        if let Ok(l) = TcpListener::bind(addr) {
            return Some(l);
        }
    }
    eprintln!("the other mp3mkr did not stop");
    std::process::exit(1)
}

/// Asks the mp3mkr on this computer's port to quit (also used by -stop).
pub fn ask_to_quit(port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/api/quit");
    match ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).build().post(&url).set("Content-Type", "application/json").send_string("{}") {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(c, _)) => Err(format!("mp3mkr on port {port} said HTTP {c}")),
        Err(_) => Err(format!("no mp3mkr is running on port {port}")),
    }
}

pub fn serve(l: TcpListener) {
    crate::doze::keep(&l);
    let _ = l.set_nonblocking(true);
    while !quitting() {
        match l.accept() {
            Ok((s, peer)) => {
                let _ = s.set_nonblocking(false);
                let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || conn(s, peer));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if !sleep_or_quit(Duration::from_millis(50)) {
                    break;
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    std::thread::sleep(Duration::from_millis(300)); // let the last answers go out
}

// ---------------------------------------------------------------- requests

struct Req {
    method: String,
    path: String,
    query: Vec<(String, String)>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
    peer: SocketAddr,
}
impl Req {
    fn h(&self, k: &str) -> &str {
        self.headers.get(k).map(|s| s.as_str()).unwrap_or("")
    }
    fn q(&self, k: &str) -> Option<&str> {
        self.query.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
fn resp(status: u16, ctype: &str, body: impl Into<Vec<u8>>) -> Resp {
    Resp { status, headers: vec![("Content-Type".into(), ctype.into())], body: body.into() }
}
fn json_resp(status: u16, v: &Value) -> Resp {
    resp(status, "application/json", format!("{v}\n"))
}
fn text(status: u16, s: &str) -> Resp {
    resp(status, "text/plain; charset=utf-8", format!("{s}\n"))
}

fn reason(c: u16) -> &'static str {
    match c {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "OK",
    }
}

fn read_req(r: &mut BufReader<TcpStream>, peer: SocketAddr) -> Option<Req> {
    let mut line = String::new();
    if r.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut it = line.split_whitespace();
    let method = it.next()?.to_string();
    let target = it.next()?.to_string();
    let mut headers = HashMap::new();
    let mut total = 0;
    loop {
        let mut h = String::new();
        let n = r.read_line(&mut h).ok()?;
        total += n;
        if n == 0 || total > 64 << 10 {
            return None;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    if len > 1 << 20 {
        return None;
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).ok()?;
    let (path, query) = crate::net::split_url(&target);
    Some(Req { method, path: crate::net::query_unescape(&path.replace('+', "%2B")), query, headers, body, peer })
}

fn write_resp(s: &mut TcpStream, r: &Resp, keep: bool) -> std::io::Result<()> {
    let mut h = format!("HTTP/1.1 {} {}\r\nContent-Length: {}\r\n", r.status, reason(r.status), r.body.len());
    for (k, v) in &r.headers {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str(if keep { "Connection: keep-alive\r\n\r\n" } else { "Connection: close\r\n\r\n" });
    let mut out = h.into_bytes();
    out.extend_from_slice(&r.body);
    s.write_all(&out)
}

fn conn(s: TcpStream, peer: SocketAddr) {
    let _j = crate::doze::job();
    let _ = s.set_read_timeout(Some(Duration::from_secs(75)));
    let _ = s.set_nodelay(true);
    let Ok(mut w) = s.try_clone() else { return };
    let mut r = BufReader::with_capacity(8 << 10, s);
    while let Some(req) = read_req(&mut r, peer) {
        if req.path == "/api/term" && req.method == "GET" {
            if let Some(deny) = guard(&req) {
                let _ = write_resp(&mut w, &deny, false);
                return;
            }
            let n = |k: &str, d: usize| req.q(k).and_then(|v| v.parse().ok()).unwrap_or(d);
            crate::tui::web_window(w, n("cols", 80), n("rows", 24), req.q("open").unwrap_or(""));
            return;
        }
        if req.path == "/api/events" && req.method == "GET" {
            if let Some(deny) = guard(&req) {
                let _ = write_resp(&mut w, &deny, false);
                return;
            }
            events(w);
            return;
        }
        let keep = !req.h("connection").eq_ignore_ascii_case("close");
        let res = guard(&req).unwrap_or_else(|| route(&req));
        if write_resp(&mut w, &res, keep).is_err() || !keep {
            return;
        }
    }
}

// ---------------------------------------------------------------- who may ask

const KEY_COOKIE: &str = "mp3mkr_key";

fn is_loopback(req: &Req) -> bool {
    let p = port();
    req.peer.ip().is_loopback() && (req.h("host") == format!("127.0.0.1:{p}") || req.h("host") == format!("localhost:{p}"))
}

/// None: let the request in; Some: the answer instead.
fn guard(req: &Req) -> Option<Resp> {
    let host = req.h("host");
    let origin = req.h("origin");
    if server_mode() {
        let key = server_key();
        if let Some(k) = req.q("key") {
            if same_key(k, &key) {
                // the link from the terminal: remember the key, then show the page without it
                let rest: Vec<String> = req.query.iter().filter(|(a, _)| a != "key").map(|(a, v)| format!("{}={}", crate::net::query_escape(a), crate::net::query_escape(v))).collect();
                let loc = if rest.is_empty() { req.path.clone() } else { format!("{}?{}", req.path, rest.join("&")) };
                let mut r = text(303, "");
                r.headers.push(("Location".into(), loc));
                r.headers.push(("Set-Cookie".into(), format!("{KEY_COOKIE}={key}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax", 400 * 24 * 3600)));
                return Some(r);
            }
        }
        let cookie_ok = req
            .h("cookie")
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .any(|(k, v)| k == KEY_COOKIE && same_key(v, &key));
        if !is_loopback(req) && !cookie_ok {
            return Some(resp(
                401,
                "text/html; charset=utf-8",
                r#"<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><title>mp3mkr</title><body style="font:16px system-ui,sans-serif;max-width:30em;margin:15vh auto;padding:0 20px;color:#333"><h1 style="font-size:22px">mp3mkr</h1><p>Open the link shown where mp3mkr is running (it ends in <code>?key=…</code>), or scan its QR code.</p>"#,
            ));
        }
        // the page may only be driven by itself
        if !origin.is_empty() && origin.trim_start_matches("http://").trim_start_matches("https://") != host {
            return Some(text(403, "forbidden"));
        }
    } else {
        let p = port();
        let ok = |h: &str| h == format!("127.0.0.1:{p}") || h == format!("localhost:{p}");
        if !ok(host) {
            return Some(text(403, "forbidden")); // DNS rebinding
        }
        if !origin.is_empty() && !ok(origin.trim_start_matches("http://")) {
            return Some(text(403, "forbidden")); // other websites
        }
    }
    if req.method == "POST" && !req.h("content-type").starts_with("application/json") {
        return Some(text(400, "bad content type"));
    }
    None
}

fn same_key(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The key in the server's link, made on first use.
pub fn server_key() -> String {
    let mut c = cfg();
    if c.server_key.len() < 16 {
        const ABC: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut rnd = [0u8; 20];
        let _ = getrandom::getrandom(&mut rnd);
        c.server_key = rnd.iter().map(|b| ABC[*b as usize % ABC.len()] as char).collect();
        save_config(&c);
    }
    c.server_key.clone()
}

// ---------------------------------------------------------------- routes

fn route(req: &Req) -> Resp {
    match (req.method.as_str(), req.path.as_str()) {
        ("GET" | "HEAD", "/") => {
            let mut r = resp(200, "text/html; charset=utf-8", UI_HTML);
            r.headers.push(("Cache-Control".into(), "no-store".into()));
            r
        }
        ("GET", p) if p.starts_with("/fonts/") => match FONTS.iter().find(|(n, _)| p == format!("/fonts/{n}")) {
            Some((_, b)) => {
                let mut r = resp(200, "font/woff2", *b);
                r.headers.push(("Cache-Control".into(), "max-age=31536000, immutable".into()));
                r
            }
            None => text(404, "404 page not found"),
        },
        ("GET", "/api/ping") => resp(200, "text/plain; charset=utf-8", APP_NAME),
        ("GET", "/api/version") => resp(200, "text/plain; charset=utf-8", build_tag()),
        ("GET", "/api/state") => json_resp(200, &api::snapshot()),
        ("GET", "/api/recent") => json_resp(200, &api::recent(96)),
        ("GET", "/api/art") => match api::art(req.q("id").unwrap_or(""), req.q("f").unwrap_or("")) {
            Some((mime, b)) => {
                let mut r = resp(200, &mime, b);
                r.headers.push(("Cache-Control".into(), "private, max-age=600".into()));
                r
            }
            None => text(404, "no cover"),
        },
        ("POST", p) if p.starts_with("/api/") => {
            let body: Body = serde_json::from_slice(&req.body).unwrap_or_default();
            match api::post(p, &body) {
                Ok(Some(v)) => json_resp(200, &v),
                Ok(None) => json_resp(200, &serde_json::json!({"ok": true})),
                Err(e) if e == "not found" => text(404, "404 page not found"),
                Err(e) => json_resp(400, &serde_json::json!({"error": e})),
            }
        }
        (_, p) if p.starts_with("/api/") => text(405, "method not allowed"),
        _ => text(404, "404 page not found"),
    }
}

/// Live updates for one window: the state, the log so far, then new events.
fn events(mut w: TcpStream) {
    let (id, rx, backlog) = subscribe_with_backlog();
    HAD_WINDOW.store(true, Ordering::SeqCst);
    let snap = api::snapshot();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\nevent: state\ndata: {snap}\n\nevent: logs\ndata: {backlog}\n\n"
    );
    let mut ok = w.write_all(head.as_bytes()).is_ok();
    while ok && !quitting() {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(m) => ok = w.write_all(&m).is_ok(),
            // a small ping finds windows that went away
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => ok = w.write_all(b": ping\n\n").is_ok(),
            Err(_) => break,
        }
    }
    HUB.unsubscribe(id);
    let _ = w.shutdown(std::net::Shutdown::Both);
}

// ---------------------------------------------------------------- server mode

/// This computer's addresses in the home network, best first.
pub fn lan_addrs() -> Vec<Ipv4Addr> {
    #[allow(unused_mut)]
    let (mut best, mut rest): (Vec<Ipv4Addr>, Vec<Ipv4Addr>) = (Vec::new(), Vec::new());
    #[cfg(unix)]
    unsafe {
        let mut ifa: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifa) == 0 {
            let mut p = ifa;
            while !p.is_null() {
                let i = &*p;
                p = i.ifa_next;
                if i.ifa_addr.is_null() || (*i.ifa_addr).sa_family as i32 != libc::AF_INET {
                    continue;
                }
                let flags = i.ifa_flags as i32;
                if flags & libc::IFF_UP as i32 == 0 || flags & libc::IFF_LOOPBACK as i32 != 0 {
                    continue;
                }
                let sin = &*(i.ifa_addr as *const libc::sockaddr_in);
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                let name = std::ffi::CStr::from_ptr(i.ifa_name).to_string_lossy();
                if ip.is_private() && !name.starts_with("docker") && !name.starts_with("br-") && !name.starts_with("veth") {
                    best.push(ip);
                } else {
                    rest.push(ip);
                }
            }
            libc::freeifaddrs(ifa);
        }
    }
    if best.is_empty() && rest.is_empty() {
        // the address the system would use to reach the internet (nothing is sent)
        if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if s.connect("1.1.1.1:80").is_ok() {
                if let Ok(SocketAddr::V4(a)) = s.local_addr() {
                    best.push(*a.ip());
                }
            }
        }
    }
    best.extend(rest);
    best.dedup();
    best
}

/// A firewall on this computer that keeps other devices out: how to let them in.
fn firewall_hint(port: u16) -> Option<String> {
    let q = |bin: &str, args: &[&str]| platform::look_path(bin).and_then(|p| platform::run_quiet(Duration::from_secs(5), &p, args)).map(|o| String::from_utf8_lossy(&o).trim().to_string());
    if q("systemctl", &["is-active", "firewalld"]).as_deref() == Some("active") {
        return Some(format!(
            "If other devices cannot connect, the firewall (firewalld) blocks them. Allow mp3mkr once with:\n  sudo firewall-cmd --permanent --add-port={port}/tcp && sudo firewall-cmd --reload"
        ));
    }
    if q("systemctl", &["is-active", "ufw"]).as_deref() == Some("active") {
        return Some(format!("If other devices cannot connect, allow mp3mkr in the firewall (ufw) once with:\n  sudo ufw allow {port}/tcp"));
    }
    None
}

/// Prints how to open mp3mkr from other devices.
pub fn announce(port: u16) {
    let key = server_key();
    let ips = lan_addrs();
    let me = std::env::args().next().map(|a| std::path::Path::new(&a).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(a)).unwrap_or_else(|| APP_NAME.into());
    println!();
    if ips.is_empty() {
        println!("mp3mkr is running, but this computer has no network address yet.\nOn this computer: http://127.0.0.1:{port}/");
        return;
    }
    let link = format!("http://{}:{port}/?key={key}", IpAddr::V4(ips[0]));
    println!("mp3mkr is shared in your network. On a phone, scan the code; anywhere else, open the link:\n");
    print!("{}", crate::qr::terminal(&link));
    println!("\n  {link}");
    for ip in &ips[1..] {
        println!("  http://{ip}:{port}/?key={key}");
    }
    println!();
    if let Some(hint) = firewall_hint(port) {
        println!("{hint}\n");
    }
    println!("Anyone with the link can use mp3mkr. Songs are saved on this computer.");
    println!("Stop: Ctrl+C here, ./{me} -stop elsewhere, or quit in the page's settings.");
    println!("New key (old links stop working): ./{me} -new-key");
    println!();
    let _ = std::io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(host: &str, origin: &str, ctype: &str, peer: &str, query: &str, cookie: &str) -> Req {
        let mut headers = HashMap::new();
        headers.insert("host".to_string(), host.to_string());
        if !origin.is_empty() {
            headers.insert("origin".to_string(), origin.to_string());
        }
        headers.insert("content-type".to_string(), ctype.to_string());
        if !cookie.is_empty() {
            headers.insert("cookie".to_string(), cookie.to_string());
        }
        let (_, q) = crate::net::split_url(&format!("/?{query}"));
        Req { method: "POST".into(), path: "/api/sync".into(), query: q, headers, body: vec![], peer: peer.parse().unwrap() }
    }

    #[test]
    fn guards() {
        let _g = crate::tests::setup();
        crate::SERVER_MODE.store(false, Ordering::SeqCst);
        let code = |r: &Req| guard(r).map(|x| x.status).unwrap_or(200);
        let lo = "127.0.0.1:5000";
        assert_eq!(code(&req("127.0.0.1:47823", "http://127.0.0.1:47823", "application/json", lo, "", "")), 200);
        assert_eq!(code(&req("evil.com", "", "application/json", lo, "", "")), 403, "DNS rebinding");
        assert_eq!(code(&req("127.0.0.1:47823", "http://evil.com", "application/json", lo, "", "")), 403, "other website");
        assert_eq!(code(&req("127.0.0.1:47823", "", "text/plain", lo, "", "")), 400, "form post");

        // server mode: a key is needed from other devices
        crate::SERVER_MODE.store(true, Ordering::SeqCst);
        let key = server_key();
        let lan = "192.168.1.20:5000";
        let host = "192.168.1.5:47823";
        assert_eq!(code(&req(host, "", "application/json", lan, "", "")), 401);
        assert_eq!(code(&req(host, "", "application/json", lan, "key=wrongwrongwrongwrong", "")), 401);
        let r = guard(&req(host, "", "application/json", lan, &format!("key={key}"), "")).unwrap();
        assert_eq!(r.status, 303);
        assert!(r.headers.iter().any(|(k, v)| k == "Set-Cookie" && v.contains(&key)));
        assert_eq!(code(&req(host, &format!("http://{host}"), "application/json", lan, "", &format!("mp3mkr_key={key}"))), 200);
        assert_eq!(code(&req(host, "http://evil.com", "application/json", lan, "", &format!("mp3mkr_key={key}"))), 403);
        assert_eq!(code(&req("127.0.0.1:47823", "", "application/json", lo, "", "")), 200, "the server computer itself");
        crate::SERVER_MODE.store(false, Ordering::SeqCst);
    }
}
