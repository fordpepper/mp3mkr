//! The terminal version: a numbered menu (type a number, it does that), and
//! commands for scripts (`list`, `add`, `sync`, …). It runs mp3mkr itself, or
//! drives the copy that is already running on this computer.

use crate::names::{expand_name, NameInfo};
use crate::sources;
use crate::state::*;
use crate::{APP_NAME, DEFAULT_PORT, VERSION};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

/// Prints; a closed output (`| head`) just ends the command.
macro_rules! outln {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        if writeln!(std::io::stdout(), $($a)*).is_err() {
            std::process::exit(0)
        }
    }};
}
macro_rules! outp {
    ($($a:tt)*) => {{
        use std::io::Write as _;
        if write!(std::io::stdout(), $($a)*).is_err() {
            std::process::exit(0)
        }
    }};
}

const GITHUB: &str = "https://github.com/fordpepper/mp3mkr";

// ---------------------------------------------------------------- the mp3mkr it talks to

/// This process (Local) or the mp3mkr already running on this computer (Remote).
#[derive(Clone)]
pub struct Link {
    remote: Option<String>,
}

impl Link {
    fn agent(timeout: Option<Duration>) -> ureq::Agent {
        let mut b = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(3));
        if let Some(t) = timeout {
            b = b.timeout(t);
        }
        b.build()
    }

    pub fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        match &self.remote {
            None => {
                let b: Body = serde_json::from_value(body).unwrap_or_default();
                crate::api::post(path, &b).map(|v| v.unwrap_or_else(|| json!({"ok": true})))
            }
            Some(base) => {
                let url = format!("{base}{}", path.trim_start_matches('/'));
                match Self::agent(Some(Duration::from_secs(60))).post(&url).set("Content-Type", "application/json").send_string(&body.to_string()) {
                    Ok(r) => rjson(r),
                    Err(ureq::Error::Status(_, r)) => {
                        let v: Value = rjson(r).unwrap_or_default();
                        Err(v["error"].as_str().unwrap_or("mp3mkr said no").to_string())
                    }
                    Err(_) => Err("mp3mkr has stopped".into()),
                }
            }
        }
    }

    pub fn state(&self) -> Result<Value, String> {
        match &self.remote {
            None => Ok(crate::api::snapshot()),
            Some(base) => Self::agent(Some(Duration::from_secs(10)))
                .get(&format!("{base}api/state"))
                .call()
                .map_err(|_| "mp3mkr has stopped".to_string())
                .and_then(rjson),
        }
    }
}

fn rjson(r: ureq::Response) -> Result<Value, String> {
    let t = r.into_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&t).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- live updates

#[derive(Default)]
struct Live {
    snap: Value,
    logs: Vec<(String, String)>,
    toast: Option<(String, Instant)>,
    alive: bool,
    gen: u64,
}

static LIVE: LazyLock<Mutex<Live>> = LazyLock::new(|| Mutex::new(Live { alive: true, ..Default::default() }));
const KEEP_LOGS: usize = 3000;

fn live() -> std::sync::MutexGuard<'static, Live> {
    LIVE.lock().unwrap_or_else(|e| e.into_inner())
}

fn dispatch(ev: &str, data: &str) {
    let mut l = live();
    match ev {
        "state" => {
            if let Ok(v) = serde_json::from_str(data) {
                l.snap = v;
            }
        }
        "logs" => {
            let v: Vec<Value> = serde_json::from_str(data).unwrap_or_default();
            l.logs = v.iter().map(|e| (sources::s(&e["t"]), sources::s(&e["msg"]))).collect();
        }
        "log" => {
            if let Ok(e) = serde_json::from_str::<Value>(data) {
                l.logs.push((sources::s(&e["t"]), sources::s(&e["msg"])));
                if l.logs.len() > KEEP_LOGS {
                    let cut = l.logs.len() - KEEP_LOGS * 9 / 10;
                    l.logs.drain(..cut);
                }
            }
        }
        "toast" => {
            if let Ok(s) = serde_json::from_str::<String>(data) {
                l.toast = Some((s, Instant::now()));
            }
        }
        _ => return,
    }
    l.gen += 1;
}

/// Reads server-sent events ("event: x\ndata: y\n\n") and hands them on.
fn read_events(r: impl BufRead) {
    let (mut ev, mut data) = (String::new(), String::new());
    for line in r.lines() {
        let Ok(line) = line else { break };
        if line.is_empty() {
            if !ev.is_empty() {
                dispatch(&ev, &data);
            }
            ev.clear();
            data.clear();
        } else if let Some(x) = line.strip_prefix("event: ") {
            ev = x.to_string();
        } else if let Some(x) = line.strip_prefix("data: ") {
            data.push_str(x);
        }
    }
}

/// Follows the state and the log. Counts as an open window, so a running
/// mp3mkr keeps running while the terminal shows it.
fn start_feed(link: &Link) {
    match &link.remote {
        None => {
            let (_id, rx, backlog) = subscribe_with_backlog();
            dispatch("logs", &backlog);
            dispatch("state", &crate::api::snapshot().to_string());
            std::thread::spawn(move || {
                for m in rx {
                    read_events(std::io::Cursor::new(m.as_slice()));
                }
            });
        }
        Some(base) => {
            let url = format!("{base}api/events");
            if let Ok(st) = link.state() {
                dispatch("state", &st.to_string());
            }
            std::thread::spawn(move || {
                if let Ok(r) = Link::agent(None).get(&url).call() {
                    read_events(std::io::BufReader::new(r.into_reader()));
                }
                let mut l = live();
                l.alive = false;
                l.gen += 1;
            });
        }
    }
}

fn snap_playlists(v: &Value) -> Vec<Playlist> {
    serde_json::from_value(v["playlists"].clone()).unwrap_or_default()
}
fn snap_settings(v: &Value) -> Settings {
    serde_json::from_value(v["settings"].clone()).unwrap_or_default()
}

// ---------------------------------------------------------------- start

struct Opts {
    port: u16,
}

pub fn main(args: Vec<String>) -> i32 {
    LOG_STDERR.store(false, Ordering::SeqCst);
    console_setup();
    crate::NO_BROWSER.store(true, Ordering::SeqCst);
    let mut o = Opts { port: DEFAULT_PORT };
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-port" | "--port" => {
                o.port = it.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| {
                    eprintln!("-port needs a number");
                    std::process::exit(2)
                })
            }
            "-h" | "-help" | "--help" | "help" => return help(),
            "-version" | "--version" | "version" => {
                outln!("{APP_NAME} {VERSION}");
                return 0;
            }
            _ => rest.push(a),
        }
    }
    let _ = crate::PORT.set(o.port);
    let cmd = if rest.is_empty() { String::new() } else { rest.remove(0) };
    let cmd = cmd.trim_start_matches('-').to_string();
    if cmd == "preview" {
        return preview(&rest);
    }
    if cmd == "stop" {
        return match crate::http::ask_to_quit(o.port) {
            Ok(()) => {
                outln!("mp3mkr is stopping.");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let known = ["", "list", "ls", "add", "sync", "check", "remove", "rm", "logs", "log", "songs"];
    if !known.contains(&cmd.as_str()) {
        eprintln!("unknown command {cmd:?}; try: {} help", exe_name());
        return 2;
    }
    let link = match connect(o.port) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    start_feed(&link);
    let code = match cmd.as_str() {
        "" => {
            if !std::io::stdout().is_terminal() || !std::io::stdin().is_terminal() {
                eprintln!("Not a terminal: use a command, see {} help", exe_name());
                return 2;
            }
            menu(&link)
        }
        "list" | "ls" => cmd_list(&link),
        "add" => cmd_add(&link, &rest),
        "sync" => cmd_sync(&link, &rest),
        "check" => cmd_check(&link, &rest),
        "remove" | "rm" => cmd_remove(&link, &rest),
        "logs" | "log" => cmd_logs(&rest),
        "songs" => cmd_songs(&link, &rest),
        _ => 2,
    };
    if link.remote.is_none() {
        crate::sync::kill_all();
        stop_app();
    }
    code
}

fn exe_name() -> String {
    std::env::args()
        .next()
        .and_then(|a| Path::new(&a).file_name().map(|f| f.to_string_lossy().into_owned()))
        .unwrap_or_else(|| APP_NAME.into())
}

/// Runs mp3mkr in this process, or uses the one already running.
fn connect(port: u16) -> Result<Link, String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    match TcpListener::bind(addr) {
        Ok(l) => {
            let cdir = crate::setup_dirs(APP_NAME);
            crate::open_log(&cdir);
            crate::TERMINAL.store(true, Ordering::SeqCst);
            load_config();
            crate::platform::init();
            logf!(
                "mp3mkr {} ({}) started in the terminal on {}/{}, {}, settings in {}",
                VERSION,
                crate::http::build_tag(),
                crate::os_name(),
                crate::platform::arch_name(),
                local_now().strftime("%-d %b %Y"),
                cdir.display()
            );
            start_pusher();
            std::thread::spawn(crate::tools::setup);
            std::thread::spawn(crate::sched::scheduler);
            // the page stays available, so opening the normal app shows the same
            std::thread::spawn(move || crate::http::serve(l));
            Ok(Link { remote: None })
        }
        Err(_) => {
            let base = format!("http://127.0.0.1:{port}/");
            let ping = Link::agent(Some(Duration::from_secs(3))).get(&format!("{base}api/ping")).call().ok().and_then(|r| r.into_string().ok());
            if ping.as_deref() == Some(APP_NAME) {
                Ok(Link { remote: Some(base) })
            } else {
                Err(format!("port {port} is used by another program (pick one with -port)"))
            }
        }
    }
}

fn help() -> i32 {
    let e = exe_name();
    let st = Sty::stdout();
    outln!(
        "{}  keeps playlists as tagged MP3 files\n\n\
         {}\n  {e}                       a simple menu: type a number and it does that\n  \
         {e} list                  playlists and whether they are up to date\n  \
         {e} add LINK [FOLDER]     add a playlist (-flat: no folder of its own, -sync: sync it now)\n  \
         {e} sync [NAME…|all]      download what is new, remove what is gone\n  \
         {e} check [NAME…]         look for changes without downloading\n  \
         {e} songs NAME            the songs of a playlist\n  \
         {e} preview LINK          show which YouTube version each song would get\n  \
         {e} remove NAME [-delete] stop syncing it (-delete: also delete its songs)\n  \
         {e} logs [-f]             what happened (-f: keep following)\n  \
         {e} stop                  stop the mp3mkr running on this computer\n\n\
         {}\n  -port N    the port of the mp3mkr to use (normal {DEFAULT_PORT}, server {})\n\n\
         NAME is a playlist's name, the start of it, or its number from {e} list.\n\
         When mp3mkr is already running (the app or the server), the commands use it.\n{}",
        st.b(&format!("mp3mkr {VERSION}")),
        st.b("Commands"),
        st.b("Options"),
        crate::SERVER_PORT,
        st.d(GITHUB)
    );
    0
}

// ---------------------------------------------------------------- text helpers

fn width(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Cuts text to a width, with "…" when it was too long.
fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut n = 0;
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if n + cw > w - 1 {
            break;
        }
        out.push(c);
        n += cw;
    }
    out.push('…');
    out
}

fn tilde(p: &str) -> String {
    let home = crate::platform::home_dir();
    if !home.is_empty() && p.starts_with(&home) && home.len() > 1 {
        return format!("~{}", &p[home.len()..]);
    }
    p.to_string()
}

fn untilde(p: &str) -> String {
    let p = p.trim();
    if p == "~" || p.starts_with("~/") || p.starts_with("~\\") {
        return format!("{}{}", crate::platform::home_dir(), &p[1..]);
    }
    p.to_string()
}

fn fmt_speed(b: f64) -> String {
    if b >= 1e6 {
        if b >= 1e7 {
            format!("{:.0} MB/s", b / 1e6)
        } else {
            format!("{:.1} MB/s", b / 1e6)
        }
    } else {
        format!("{} KB/s", ((b / 1e3).round() as i64).max(1))
    }
}

fn fmt_left(s: i64) -> String {
    if s < 60 {
        return format!("{s}s");
    }
    let m = (s as f64 / 60.0).round() as i64;
    if m < 60 {
        format!("{m} min")
    } else {
        format!("{}h {}m", m / 60, m % 60)
    }
}

fn svc(p: &Playlist) -> &str {
    sources::svc_name(&p.service)
}

fn songs_word(n: i64) -> String {
    if n == 1 {
        "1 song".into()
    } else {
        format!("{n} songs")
    }
}

/// Plain-text styles for the commands (none when the output is not a terminal).
struct Sty {
    on: bool,
}
impl Sty {
    fn stdout() -> Sty {
        Sty { on: std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() }
    }
    fn c(&self, code: &str, s: &str) -> String {
        if self.on {
            format!("\x1b[{}m{s}\x1b[0m", style(code))
        } else {
            s.to_string()
        }
    }
    fn b(&self, s: &str) -> String {
        self.c("1", s)
    }
    fn d(&self, s: &str) -> String {
        self.c("2", s)
    }
}

/// A playlist's status: text and colour.
fn status(p: &Playlist, spin: &str) -> (String, &'static str) {
    match p.state.as_str() {
        "syncing" => {
            let ph = if p.phase.is_empty() { "Syncing".to_string() } else { p.phase.clone() };
            return (format!("{spin} {ph}"), CYAN);
        }
        "checking" => return (format!("{spin} Checking"), DIM),
        "moving" => return (format!("{spin} Moving"), CYAN),
        _ => {}
    }
    if !p.error.is_empty() {
        return ("✗ Error".into(), RED);
    }
    if p.added + p.removed > 0 {
        let mut s = Vec::new();
        if p.added > 0 {
            s.push(format!("{} new", p.added));
        }
        if p.removed > 0 {
            s.push(format!("{} removed", p.removed));
        }
        return (format!("● {}", s.join(" · ")), YELLOW);
    }
    let failed = p.failed.as_ref().map(|f| f.len()).unwrap_or(0);
    if failed > 0 {
        return (format!("! {failed} failed"), RED);
    }
    if p.last_sync.is_zero() && p.synced == 0 {
        if p.name == "Loading…" || p.total == 0 {
            return (format!("{spin} Reading"), DIM);
        }
        return ("● Not synced yet".into(), YELLOW);
    }
    ("✓ Up to date".into(), GREEN)
}

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

// ---------------------------------------------------------------- commands for scripts

fn pick(snap: &Value, names: &[String]) -> Result<Vec<Playlist>, String> {
    let all = snap_playlists(snap);
    if names.is_empty() || (names.len() == 1 && names[0] == "all") {
        return Ok(all);
    }
    let mut out = Vec::new();
    for n in names {
        let l = n.to_lowercase();
        let found = n
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| all.get(i))
            .or_else(|| all.iter().find(|p| p.name.to_lowercase() == l || p.id == *n))
            .or_else(|| all.iter().find(|p| p.name.to_lowercase().starts_with(&l)))
            .or_else(|| all.iter().find(|p| p.name.to_lowercase().contains(&l)))
            .or_else(|| all.iter().find(|p| p.url == *n));
        match found {
            Some(p) => out.push(p.clone()),
            None => return Err(format!("no playlist called {n:?} (see list)")),
        }
    }
    Ok(out)
}

fn cmd_list(link: &Link) -> i32 {
    let snap = match link.state() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let ps = snap_playlists(&snap);
    let st = Sty::stdout();
    if ps.is_empty() {
        outln!("No playlists yet. Add one: {} add LINK [FOLDER]", exe_name());
        return 0;
    }
    let nw = ps.iter().map(|p| width(&p.name)).max().unwrap_or(4).min(40);
    for (i, p) in ps.iter().enumerate() {
        let (s, col) = status(p, "…");
        let name = fit(&p.name, nw);
        let pad = " ".repeat(nw - width(&name));
        outln!(
            "{} {}{}  {}  {}  {}",
            st.d(&format!("{:>2}", i + 1)),
            st.b(&name),
            pad,
            st.d(&format!("{:<13} {:>9}", svc(p), songs_word(p.total))),
            st.c(col, &format!("{s:<16}")),
            st.d(&tilde(&p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()))
        );
        if !p.error.is_empty() {
            outln!("   {}", st.c(RED, &p.error));
        }
    }
    0
}

/// Waits until the playlists are idle; prints the log and a live status line meanwhile.
fn follow(link: &Link, ids: &[String], show_log: bool) -> Vec<Playlist> {
    let st = Sty::stdout();
    let tty = st.on;
    let mut shown = live().logs.len();
    let mut status_on = false;
    let mut frame = 0usize;
    let mut idle_since: Option<Instant> = None;
    loop {
        std::thread::sleep(Duration::from_millis(120));
        frame += 1;
        let (snap, lines, alive) = {
            let l = live();
            let lines: Vec<(String, String)> = if l.logs.len() >= shown { l.logs[shown..].to_vec() } else { l.logs.clone() };
            shown = l.logs.len();
            (l.snap.clone(), lines, l.alive)
        };
        if status_on && (!lines.is_empty() || !alive) {
            outp!("\r\x1b[K");
            status_on = false;
        }
        if show_log {
            for (_, m) in &lines {
                if let Some(x) = short_log(m) {
                    outln!("  {}", st.c(log_color(&x), &x));
                }
            }
        }
        if !alive {
            eprintln!("mp3mkr has stopped");
            return Vec::new();
        }
        let ps: Vec<Playlist> = snap_playlists(&snap).into_iter().filter(|p| ids.contains(&p.id)).collect();
        let busy: Vec<&Playlist> = ps.iter().filter(|p| !p.state.is_empty()).collect();
        if busy.is_empty() {
            // state pushes come in batches: make sure it stays idle
            let t = *idle_since.get_or_insert_with(Instant::now);
            if t.elapsed() > Duration::from_millis(600) {
                let fresh = link.state().map(|s| snap_playlists(&s)).unwrap_or_default();
                if fresh.iter().filter(|p| ids.contains(&p.id)).all(|p| p.state.is_empty()) {
                    return fresh.into_iter().filter(|p| ids.contains(&p.id)).collect();
                }
                idle_since = None;
            }
            continue;
        }
        idle_since = None;
        if tty {
            let p = busy[0];
            let w = term_width().max(20);
            let mut s = format!("{} {}", SPIN[frame % SPIN.len()], p.name);
            if p.todo > 0 && p.state == "syncing" {
                s += &format!(" · {} {}/{}", if p.phase.is_empty() { "Syncing" } else { &p.phase }, p.done, p.todo);
            } else if !p.phase.is_empty() {
                s += &format!(" · {}", p.phase);
            } else if p.state == "checking" {
                s += " · checking";
            }
            if p.speed > 0.0 {
                s += &format!(" · {}", fmt_speed(p.speed));
            }
            if p.eta > 0 {
                s += &format!(" · {} left", fmt_left(p.eta));
            }
            outp!("\r\x1b[K{}", st.c(CYAN, &fit(&s, w - 1)));
            status_on = true;
            let _ = std::io::stdout().flush();
        }
    }
}

fn log_color(m: &str) -> &'static str {
    let t = m.trim_start();
    if t.starts_with('✗') || m.contains("failed") || m.contains("error") || m.contains("could not") {
        RED
    } else if t.starts_with('+') || t.starts_with('↻') || m.starts_with("Finished") {
        GREEN
    } else if t.starts_with('−') || t.starts_with("- ") {
        YELLOW
    } else if m.starts_with(' ') {
        DIM
    } else {
        ""
    }
}

fn cmd_add(link: &Link, a: &[String]) -> i32 {
    let mut pos = Vec::new();
    let (mut flat, mut sync) = (false, false);
    for x in a {
        match x.as_str() {
            "-flat" | "--flat" => flat = true,
            "-sync" | "--sync" => sync = true,
            _ => pos.push(x.clone()),
        }
    }
    if pos.is_empty() {
        eprintln!("usage: {} add LINK [FOLDER] [-flat] [-sync]", exe_name());
        return 2;
    }
    let root = pos.get(1).map(|f| untilde(f)).unwrap_or_else(default_root);
    let st = Sty::stdout();
    outln!("Reading the playlist…");
    let p = match add_playlist(link, &pos[0], &root, flat) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}", st.c(RED, &e));
            return 1;
        }
    };
    let p = &p;
    outln!(
        "Added {} ({}, {}) → {}",
        st.b(&p.name),
        svc(p),
        songs_word(p.total),
        tilde(&p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default())
    );
    if sync {
        return run_sync(link, vec![p.clone()]);
    }
    outln!("{}", st.d(&format!("Download the songs: {} sync \"{}\"", exe_name(), p.name)));
    0
}

fn cmd_sync(link: &Link, a: &[String]) -> i32 {
    let snap = live().snap.clone();
    match pick(&snap, a) {
        Err(e) => {
            eprintln!("{e}");
            2
        }
        Ok(ps) if ps.is_empty() => {
            outln!("No playlists yet. Add one: {} add LINK [FOLDER]", exe_name());
            0
        }
        Ok(ps) => run_sync(link, ps),
    }
}

fn run_sync(link: &Link, ps: Vec<Playlist>) -> i32 {
    let ids: Vec<String> = ps.iter().map(|p| p.id.clone()).collect();
    for p in &ps {
        if let Err(e) = link.post("/api/sync", json!({"id": p.id})) {
            eprintln!("{}: {e}", p.name);
        }
    }
    let after = follow(link, &ids, true);
    let st = Sty::stdout();
    let mut code = 0;
    for p in &after {
        let failed = p.failed.as_ref().map(|f| f.len()).unwrap_or(0);
        if !p.error.is_empty() {
            outln!("{} {}: {}", st.c(RED, "✗"), st.b(&p.name), p.error);
            code = 1;
        } else if failed > 0 {
            outln!("{} {}: {} failed", st.c(YELLOW, "!"), st.b(&p.name), failed);
            code = 1;
        } else {
            outln!("{} {}: {} up to date", st.c(GREEN, "✓"), st.b(&p.name), songs_word(p.total));
        }
    }
    if after.is_empty() {
        code = 1;
    }
    code
}

fn cmd_check(link: &Link, a: &[String]) -> i32 {
    let snap = live().snap.clone();
    let ps = match pick(&snap, a) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    for p in &ps {
        let _ = link.post("/api/check", json!({"id": p.id, "force": true}));
    }
    std::thread::sleep(Duration::from_millis(300));
    let ids: Vec<String> = ps.iter().map(|p| p.id.clone()).collect();
    follow(link, &ids, false);
    cmd_list(link)
}

fn cmd_remove(link: &Link, a: &[String]) -> i32 {
    let del = a.iter().any(|x| x == "-delete" || x == "--delete");
    let names: Vec<String> = a.iter().filter(|x| !x.starts_with('-')).cloned().collect();
    if names.is_empty() {
        eprintln!("usage: {} remove NAME [-delete]", exe_name());
        return 2;
    }
    let snap = live().snap.clone();
    let ps = match pick(&snap, &names) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    for p in ps {
        match link.post("/api/remove", json!({"id": p.id, "deleteFiles": del})) {
            Ok(_) => outln!("Removed {}{}", p.name, if del { " and its songs" } else { " (the songs stay)" }),
            Err(e) => {
                eprintln!("{}: {e}", p.name);
                return 1;
            }
        }
    }
    0
}

fn cmd_logs(a: &[String]) -> i32 {
    let st = Sty::stdout();
    let lines = live().logs.clone();
    for (t, m) in &lines {
        outln!("{} {}", st.d(t), st.c(log_color(m), m));
    }
    if a.iter().any(|x| x == "-f" || x == "--follow") {
        let mut shown = lines.len();
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let l = live();
            if !l.alive {
                return 0;
            }
            for (t, m) in &l.logs[shown.min(l.logs.len())..] {
                outln!("{} {}", st.d(t), st.c(log_color(m), m));
            }
            shown = l.logs.len();
        }
    }
    0
}

fn cmd_songs(link: &Link, a: &[String]) -> i32 {
    let snap = live().snap.clone();
    let ps = match pick(&snap, a) {
        Ok(p) if p.len() == 1 => p,
        Ok(_) => {
            eprintln!("usage: {} songs NAME", exe_name());
            return 2;
        }
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let st = Sty::stdout();
    let v = match link.post("/api/tracks", json!({"id": ps[0].id})) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    for x in sources::arr(&v["pending"]) {
        outln!("{} {}", st.c(GREEN, "+"), sources::s(x));
    }
    for x in sources::arr(&v["gone"]) {
        outln!("{} {}", st.c(YELLOW, "−"), sources::s(x));
    }
    for x in sources::arr(&v["failed"]) {
        outln!("{} {}", st.c(RED, "✗"), sources::s(x));
    }
    for (i, x) in sources::arr(&v["tracks"]).iter().enumerate() {
        outln!(
            "{} {} - {}  {}",
            st.d(&format!("{:>3}", i + 1)),
            sources::s(&x["artist"]),
            sources::s(&x["title"]),
            st.d(&crate::sync::mmss(sources::n(&x["dur"])))
        );
    }
    0
}

/// Shows which YouTube version each song would get, without downloading.
fn preview(a: &[String]) -> i32 {
    let Some(url) = a.first() else {
        eprintln!("usage: {} preview LINK", exe_name());
        return 2;
    };
    let service = sources::detect_service(url);
    if service.is_empty() {
        eprintln!("not an Apple Music, Spotify or YouTube (Music) playlist link");
        return 2;
    }
    crate::setup_dirs(APP_NAME);
    load_config(); // only read: for "explicit versions"
    if service == "youtube" {
        std::thread::spawn(crate::tools::setup); // reading YouTube playlists needs yt-dlp
    }
    let st = Sty::stdout();
    eprintln!("Reading the playlist…");
    let f = match sources::fetch_playlist(service, url) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    outln!("{} · {} · {}", st.b(&f.name), sources::svc_name(service), songs_word(f.tracks.len() as i64));
    let mut ts = f.tracks;
    if service == "apple" {
        sources::enrich_apple(&mut ts, &sources::apple_storefront(url));
    }
    let n = ts.len();
    let queue = Arc::new(Mutex::new((0..n).collect::<std::collections::VecDeque<usize>>()));
    let ts = Arc::new(Mutex::new(ts.into_iter().map(Some).collect::<Vec<_>>()));
    let results: Arc<Mutex<Vec<Option<(Track, Result<sources::YtResult, String>)>>>> = Arc::new(Mutex::new(vec![None; n]));
    let mut hs = Vec::new();
    for _ in 0..8 {
        let (queue, ts, results, service) = (queue.clone(), ts.clone(), results.clone(), service.to_string());
        hs.push(std::thread::spawn(move || loop {
            let Some(i) = queue.lock().unwrap().pop_front() else { return };
            let Some(mut t) = ts.lock().unwrap()[i].take() else { continue };
            if service != "apple" {
                let yt = service == "youtube";
                if !sources::enrich_deezer(&mut t, yt) {
                    sources::enrich_search(&mut t, yt);
                }
            }
            let r = if t.ytid.is_empty() {
                sources::match_youtube(&t)
            } else {
                Ok(sources::YtResult { id: t.ytid.clone(), title: t.title.clone(), artist: t.artist.clone(), dur: t.dur_ms / 1000, ..Default::default() })
            };
            results.lock().unwrap()[i] = Some((t, r));
        }));
    }
    // print in playlist order as results come in
    let mut next = 0;
    let mut bad = 0;
    while next < n {
        let item = results.lock().unwrap()[next].take();
        let Some((t, r)) = item else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        let head = format!("{:>3} {} - {} {}", next + 1, t.artist, t.title, st.d(&format!("({})", crate::sync::mmss(t.dur_ms / 1000))));
        match r {
            Ok(m) => {
                let d = m.dur - t.dur_ms / 1000;
                let mut info = vec![format!("\"{}\" by {}", m.title, m.artist)];
                if !m.album.is_empty() {
                    info.push(m.album.clone());
                }
                info.push(format!("{} ({:+}s)", crate::sync::mmss(m.dur), d));
                info.push(if m.video { "video".into() } else { "song".into() });
                if m.explicit {
                    info.push("explicit".into());
                }
                let col = if d.abs() > 15 || m.video { YELLOW } else { "" };
                outln!("{head}\n    {} {}  {}", st.d("→"), st.c(col, &info.join(" · ")), st.d(&format!("youtu.be/{}", m.id)));
            }
            Err(e) => {
                bad += 1;
                outln!("{head}\n    {} {}", st.c(RED, "✗"), st.c(RED, &e));
            }
        }
        next += 1;
    }
    for h in hs {
        let _ = h.join();
    }
    if bad > 0 {
        outln!("{}", st.c(RED, &format!("{bad} song(s) not found")));
    }
    0
}

// ---------------------------------------------------------------- colours

const DIM: &str = "2";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const RED: &str = "31";
const CYAN: &str = "36";
const ACCENT: &str = "1;36";
const REV: &str = "7";
/// Lines of boxes.
const BORDER: &str = "90";
/// The empty part of a progress bar.
const TRACK: &str = "2;90";
/// The chosen tab.
const SEL: &str = "1;7;36";

/// How many colours the terminal shows: 0 the basic 16, 1 256, 2 any.
static COLORS: LazyLock<u8> = LazyLock::new(|| {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    // a light background: the basic colours read well on any
    if let Some(bg) = env("COLORFGBG").rsplit(';').next() {
        if matches!(bg, "7" | "15") {
            return 0;
        }
    }
    let ct = env("COLORTERM").to_lowercase();
    let prog = env("TERM_PROGRAM");
    if ct == "truecolor" || ct == "24bit" || std::env::var_os("WT_SESSION").is_some() || cfg!(windows)
        || matches!(prog.as_str(), "iTerm.app" | "WezTerm" | "vscode" | "ghostty" | "Hyper" | "Tabby")
    {
        2
    } else if env("TERM").contains("256") || prog == "Apple_Terminal" {
        1
    } else {
        0
    }
});

/// The colours of a style, as the terminal shows them best.
fn style(code: &str) -> &str {
    match *COLORS {
        2 => match code {
            DIM => "38;2;128;132;142",
            BORDER => "38;2;66;70;82",
            TRACK => "38;2;50;53;62",
            CYAN => "38;2;86;198;235",
            ACCENT => "1;38;2;86;198;235",
            GREEN => "38;2;74;212;122",
            YELLOW => "38;2;242;184;64",
            RED => "38;2;250;104;104",
            REV => "38;2;226;228;234;48;2;52;56;68",
            SEL => "1;38;2;12;14;18;48;2;86;198;235",
            c => c,
        },
        1 => match code {
            DIM => "38;5;245",
            BORDER => "38;5;239",
            TRACK => "38;5;237",
            CYAN => "38;5;81",
            ACCENT => "1;38;5;81",
            GREEN => "38;5;78",
            YELLOW => "38;5;214",
            RED => "38;5;203",
            REV => "38;5;254;48;5;238",
            SEL => "1;38;5;16;48;5;81",
            c => c,
        },
        _ => match code {
            TRACK => "2",
            c => c,
        },
    }
}


// ---------------------------------------------------------------- the menu

/// The terminal's width, for the one live status line.
fn term_width() -> usize {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    std::env::var("COLUMNS").ok().and_then(|v| v.parse().ok()).unwrap_or(80)
}

/// Windows: UTF-8 text and colours in the console window.
#[cfg(windows)]
fn console_setup() {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, m: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, m: u32) -> i32;
        fn SetConsoleOutputCP(cp: u32) -> i32;
        fn SetConsoleCP(cp: u32) -> i32;
    }
    unsafe {
        SetConsoleOutputCP(65001);
        SetConsoleCP(65001);
        for n in [-11i32 as u32, -12i32 as u32] {
            let h = GetStdHandle(n);
            let mut m = 0u32;
            if GetConsoleMode(h, &mut m) != 0 {
                SetConsoleMode(h, m | 0x4); // ENABLE_VIRTUAL_TERMINAL_PROCESSING
            }
        }
    }
}
#[cfg(not(windows))]
fn console_setup() {}

/// Asks a question; None when the input has ended (Ctrl+D).
fn ask(q: &str) -> Option<String> {
    outp!("{q}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    match std::io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(s.trim().trim_matches('"').trim_matches('\'').to_string()),
    }
}

fn yes(q: &str, default: bool) -> bool {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    match ask(&format!("{q} {} ", Sty::stdout().d(hint))) {
        Some(a) if a.is_empty() => default,
        Some(a) => matches!(a.to_lowercase().as_str(), "y" | "yes" | "j" | "ja" | "1"),
        None => false,
    }
}

fn is_link(s: &str) -> bool {
    !sources::detect_service(s).is_empty()
}

fn playlists_now(link: &Link) -> Vec<Playlist> {
    snap_playlists(&link.state().unwrap_or_else(|_| live().snap.clone()))
}

/// One line per playlist: name, status, where from.
fn overview(st: &Sty, ps: &[Playlist]) {
    let nw = ps.iter().map(|p| width(&p.name)).max().unwrap_or(4).min(32);
    let sw = ps.iter().map(|p| width(&status(p, "…").0)).max().unwrap_or(0);
    for p in ps {
        let (s, col) = status(p, "…");
        let name = fit(&p.name, nw);
        outln!(
            "  {}{}  {}{}  {}",
            st.b(&name),
            " ".repeat(nw - width(&name)),
            st.c(col, &s),
            " ".repeat(sw - width(&s)),
            st.d(&format!("{} · {}", svc(p), songs_word(p.total)))
        );
        if !p.error.is_empty() {
            outln!("  {}", st.c(RED, &fit(&p.error, term_width().saturating_sub(4))));
        }
    }
}

/// Lets the user pick one playlist (no question when there is only one).
fn choose(st: &Sty, ps: &[Playlist], what: &str) -> Option<Playlist> {
    if ps.len() == 1 {
        return Some(ps[0].clone());
    }
    outln!();
    for (i, p) in ps.iter().enumerate() {
        outln!("  {}  {}", st.c(ACCENT, &format!("{}", i + 1)), p.name);
    }
    let a = ask(&format!("\n{} ", st.b(&format!("Which playlist do you want to {what}? (Enter: back)"))))?;
    let p = a.parse::<usize>().ok().and_then(|i| i.checked_sub(1)).and_then(|i| ps.get(i)).cloned();
    if p.is_none() && !a.is_empty() {
        outln!("{}", st.c(YELLOW, "There is no playlist with that number."));
    }
    p
}

/// Adds a playlist and waits until it has been read.
fn add_playlist(link: &Link, url: &str, root: &str, flat: bool) -> Result<Playlist, String> {
    let root = abs(Path::new(root)).to_string_lossy().into_owned();
    let id = sources::s(&link.post("/api/add", json!({"url": url, "root": root, "flat": flat}))?["id"]);
    std::thread::sleep(Duration::from_millis(300));
    let ps = follow(link, std::slice::from_ref(&id), false);
    let p = ps.into_iter().next().ok_or("mp3mkr has stopped")?;
    if !p.error.is_empty() {
        let _ = link.post("/api/remove", json!({"id": p.id, "deleteFiles": false}));
        return Err(format!("Could not read it: {}", p.error));
    }
    Ok(p)
}

fn default_root() -> String {
    let snap = live().snap.clone();
    let r = sources::s(&snap["lastRoot"]);
    if r.is_empty() {
        sources::s(&snap["defaultRoot"])
    } else {
        r
    }
}

fn menu_add(link: &Link, st: &Sty, url: Option<String>) {
    let url = match url {
        Some(u) => u,
        None => match ask(&format!("{} ", st.b("Paste the playlist link:"))) {
            Some(u) if !u.is_empty() => u,
            _ => return,
        },
    };
    if !is_link(&url) {
        outln!("{}", st.c(YELLOW, "That is not an Apple Music, Spotify or YouTube Music playlist link."));
        return;
    }
    let def = default_root();
    let Some(f) = ask(&format!("{} {} ", st.b("Folder for its songs:"), st.d(&format!("(Enter: {})", tilde(&def))))) else { return };
    let root = if f.is_empty() { def } else { untilde(&f) };
    outln!("{}", st.d("Reading the playlist…"));
    match add_playlist(link, &url, &root, false) {
        Err(e) => outln!("{}", st.c(RED, &e)),
        Ok(p) => {
            let dir = tilde(&p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default());
            outln!("{} {} ({}, {}) → {}", st.c(GREEN, "✓ Added"), st.b(&p.name), svc(&p), songs_word(p.total), dir);
            if yes(&format!("Download its {} now?", songs_word(p.total)), true) {
                run_sync(link, vec![p]);
            }
        }
    }
}

fn menu_remove(link: &Link, st: &Sty, ps: &[Playlist]) {
    let Some(p) = choose(st, ps, "remove") else { return };
    if !yes(&format!("Stop syncing {}?", st.b(&p.name)), false) {
        return;
    }
    let del = yes(&format!("Also delete its {} from the folder?", songs_word(p.synced.max(p.total))), false);
    match link.post("/api/remove", json!({"id": p.id, "deleteFiles": del})) {
        Ok(_) => outln!("Removed {}{}", p.name, if del { " and its songs" } else { " (the songs stay)" }),
        Err(e) => outln!("{}", st.c(RED, &e)),
    }
}

const NAMINGS: [&str; 3] = ["t", "ar - t", "n t"];

fn menu_settings(link: &Link, st: &Sty) {
    loop {
        let s = snap_settings(&link.state().unwrap_or_default());
        let on = |b: bool| if b { "on" } else { "off" };
        let naming = if s.naming.is_empty() { "t".to_string() } else { s.naming.clone() };
        let rows = [
            ("Sound quality", if s.quality.is_empty() { "best".to_string() } else { format!("{} kbps", s.quality) }),
            ("Explicit versions", on(!s.clean).to_string()),
            ("Delete songs that leave a playlist", on(!s.keep_removed).to_string()),
            ("File names", format!("{}.mp3", example_name(&naming))),
        ];
        outln!("\n  {}", st.b("Settings"));
        for (i, (k, v)) in rows.iter().enumerate() {
            outln!("  {}  {:<36}{}", st.c(ACCENT, &format!("{}", i + 1)), k, st.c(CYAN, v));
        }
        outln!("  {}  Back", st.c(ACCENT, "0"));
        let Some(a) = ask(&format!("\n{} ", st.b("Change which one? (Enter: back)"))) else { return };
        let change = match a.as_str() {
            "1" => {
                let q = ["", "320", "192", "128"];
                let i = q.iter().position(|x| *x == s.quality).unwrap_or(0);
                json!({"quality": q[(i + 1) % q.len()]})
            }
            "2" => json!({"clean": !s.clean}),
            "3" => json!({"keepRemoved": !s.keep_removed}),
            "4" => {
                let i = NAMINGS.iter().position(|x| *x == naming).map(|i| i + 1).unwrap_or(0);
                json!({"naming": NAMINGS[i % NAMINGS.len()]})
            }
            _ => return,
        };
        if let Err(e) = link.post("/api/settings", change) {
            outln!("{}", st.c(RED, &e));
        }
    }
}

fn example_name(tpl: &str) -> String {
    let i = NameInfo {
        title: "Blinding Lights".into(),
        artist: "The Weeknd".into(),
        album: "After Hours".into(),
        album_artist: "The Weeknd".into(),
        year: "2020".into(),
        genre: "R&B/Soul".into(),
        playlist: "Top Songs".into(),
        track_no: 9,
        disc_no: 1,
        pos: 3,
        total: 79,
    };
    let n = expand_name(tpl, &i);
    if n.is_empty() {
        "Blinding Lights".into()
    } else {
        n
    }
}

/// The terminal version: a numbered menu, type a number and it does that.
fn menu(link: &Link) -> i32 {
    let st = Sty::stdout();
    outln!("\n{} {}", st.c(ACCENT, "mp3mkr"), st.d(&format!("{VERSION} · keeps your playlists as MP3 files")));
    let ps = playlists_now(link);
    if !ps.is_empty() {
        // fresh states: a quick look for changes, nothing is downloaded
        let _ = link.post("/api/check", json!({}));
        std::thread::sleep(Duration::from_millis(300));
        let ids: Vec<String> = ps.iter().map(|p| p.id.clone()).collect();
        follow(link, &ids, false);
    }
    loop {
        let ps = playlists_now(link);
        outln!();
        if ps.is_empty() {
            outln!("  No playlists yet. Copy the link of a playlist from Apple Music,");
            outln!("  Spotify or YouTube Music (Share → Copy link) and paste it here.\n");
            let Some(a) = ask(&format!("{} ", st.b("Playlist link (Enter: quit):"))) else { break };
            if a.is_empty() || a == "0" || a == "q" {
                break;
            }
            menu_add(link, &st, Some(a));
            continue;
        }
        overview(&st, &ps);
        outln!();
        let mut items = vec![(if ps.len() == 1 { "Sync" } else { "Sync all" }, 's'), ("Add a playlist", 'a')];
        if ps.len() > 1 {
            items.push(("Sync one playlist", 'o'));
        }
        items.extend([("Show songs", 'l'), ("Remove a playlist", 'r'), ("Settings", 'e')]);
        for (i, (t, _)) in items.iter().enumerate() {
            outln!("  {}  {t}", st.c(ACCENT, &format!("{}", i + 1)));
        }
        outln!("  {}  Quit", st.c(ACCENT, "0"));
        let Some(a) = ask(&format!("\n{} ", st.b("Type a number:"))) else { break };
        if is_link(&a) {
            menu_add(link, &st, Some(a));
            continue;
        }
        let a = a.to_lowercase();
        if matches!(a.as_str(), "0" | "q" | "quit" | "exit") {
            break;
        }
        let act = a.parse::<usize>().ok().and_then(|i| i.checked_sub(1)).and_then(|i| items.get(i)).map(|x| x.1);
        match act {
            Some('s') => {
                run_sync(link, ps);
            }
            Some('a') => menu_add(link, &st, None),
            Some('o') => {
                if let Some(p) = choose(&st, &ps, "sync") {
                    run_sync(link, vec![p]);
                }
            }
            Some('l') => {
                if let Some(p) = choose(&st, &ps, "see") {
                    outln!();
                    cmd_songs(link, std::slice::from_ref(&p.id));
                }
            }
            Some('r') => menu_remove(link, &st, &ps),
            Some('e') => menu_settings(link, &st),
            _ if a.is_empty() => {}
            _ => outln!("{}", st.c(YELLOW, "Type one of the numbers, or paste a playlist link.")),
        }
    }
    0
}

/// The short form of a log line while syncing: only songs added, removed or failed.
fn short_log(m: &str) -> Option<String> {
    if let Some(x) = m.strip_prefix("  + ") {
        return Some(format!("+ {}", x.split(" → ").next().unwrap_or(x)));
    }
    if let Some(x) = m.strip_prefix("  ↻ ") {
        return Some(format!("↻ {} (a better version)", x.split(": a better").next().unwrap_or(x)));
    }
    if m.starts_with("  − ") || m.starts_with("  ✗ ") {
        return Some(m.trim_start().to_string());
    }
    if !m.starts_with(' ') && (m.contains("failed:") || m.contains("could not") || m.contains("error")) && !m.starts_with("Finished") {
        return Some(m.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting() {
        assert_eq!(fit("hello", 10), "hello");
        assert_eq!(fit("hello world", 6), "hello…");
        assert_eq!(width(&fit("日本語のタイトル", 7)), 7);
    }

    #[test]
    fn short_logs() {
        assert_eq!(short_log("  + Queen - Bohemian Rhapsody → Bohemian Rhapsody.mp3 (cover, 8 MB)").as_deref(), Some("+ Queen - Bohemian Rhapsody"));
        assert_eq!(short_log("  found a - b (3:00) → YouTube song"), None);
        assert_eq!(short_log("  − Old Song").as_deref(), Some("− Old Song"));
    }

    #[test]
    fn events_parse() {
        read_events(std::io::Cursor::new(b"event: log\ndata: {\"t\":\"10:00:00\",\"msg\":\"hi\"}\n\n: ping\n\n".to_vec()));
        assert!(live().logs.iter().any(|(t, m)| t == "10:00:00" && m == "hi"));
    }
}
