//! The terminal version: a full-screen view to use mp3mkr with the keyboard, and
//! commands for scripts (`list`, `add`, `sync`, …). It runs mp3mkr itself, or
//! drives the copy that is already running on this computer.

use crate::names::{check_template, expand_name, NameInfo, NAME_CODES};
use crate::sources;
use crate::state::*;
use crate::{APP_NAME, DEFAULT_PORT, VERSION};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::{cursor, execute, terminal};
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
            run_tui(link.clone())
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
         {}\n  {e}                       the full-screen view (keys are shown at the bottom)\n  \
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

/// Cuts the middle of a path: "/home/me/…/Top Songs".
fn fit_path(s: &str, w: usize) -> String {
    if width(s) <= w || w < 12 {
        return fit(s, w);
    }
    let take = |it: &mut dyn Iterator<Item = char>, max: usize| -> (Vec<char>, usize) {
        let (mut v, mut n) = (Vec::new(), 0);
        for c in it {
            let cw = c.width().unwrap_or(0);
            if n + cw > max {
                break;
            }
            v.push(c);
            n += cw;
        }
        (v, n)
    };
    let (mut tail, tn) = take(&mut s.chars().rev(), w * 2 / 3);
    tail.reverse();
    let (head, _) = take(&mut s.chars(), w - tn - 1);
    format!("{}…{}", head.into_iter().collect::<String>(), tail.into_iter().collect::<String>())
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

fn ago(t: &T) -> String {
    if t.is_zero() {
        return String::new();
    }
    let s = t.since().as_secs();
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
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
            st.d(&format!("{:<12} {:>9}", svc(p), songs_word(p.total))),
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
            for (t, m) in &lines {
                outln!("{} {}", st.d(t), st.c(log_color(m), m));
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
            let w = terminal::size().map(|s| s.0 as usize).unwrap_or(80).max(20);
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
    let snap = live().snap.clone();
    let root = pos.get(1).map(|f| untilde(f)).unwrap_or_else(|| {
        let r = sources::s(&snap["lastRoot"]);
        if r.is_empty() {
            sources::s(&snap["defaultRoot"])
        } else {
            r
        }
    });
    let root = abs(Path::new(&root)).to_string_lossy().into_owned();
    let id = match link.post("/api/add", json!({"url": pos[0], "root": root, "flat": flat})) {
        Ok(v) => sources::s(&v["id"]),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let st = Sty::stdout();
    outln!("Reading the playlist…");
    std::thread::sleep(Duration::from_millis(300));
    let ps = follow(link, std::slice::from_ref(&id), false);
    let Some(p) = ps.first() else { return 1 };
    if !p.error.is_empty() {
        eprintln!("{}", st.c(RED, &format!("Could not read it: {}", p.error)));
        return 1;
    }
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

// ---------------------------------------------------------------- the full-screen view

/// A span that is already drawn (with its own colours).
const RAW: &str = "raw";
const DIM: &str = "2";
const BOLD: &str = "1";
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

#[derive(Clone)]
struct Span {
    t: String,
    s: &'static str,
}
fn sp(t: impl Into<String>, s: &'static str) -> Span {
    Span { t: t.into(), s }
}

#[derive(Default, Clone)]
struct Line {
    spans: Vec<Span>,
    right: Vec<Span>,
}
impl Line {
    fn new() -> Line {
        Line::default()
    }
    fn add(mut self, t: impl Into<String>, s: &'static str) -> Line {
        self.spans.push(sp(t, s));
        self
    }
    fn r(mut self, t: impl Into<String>, s: &'static str) -> Line {
        self.right.push(sp(t, s));
        self
    }
}

/// Draws lines, cut to the width; the right part is aligned to the right edge.
fn render_line(out: &mut String, l: &Line, w: usize) {
    let rw: usize = l.right.iter().map(span_width).sum();
    let room = if rw > 0 && rw + 2 < w { w - rw - 1 } else { w };
    let mut used = 0;
    for s in &l.spans {
        if used >= room {
            break;
        }
        if s.s == RAW {
            // already drawn to its width (a line inside a box)
            used += visible_width(&s.t);
            out.push_str(&s.t);
            continue;
        }
        let t = fit(&s.t, room - used);
        used += width(&t);
        push_styled(out, &t, s.s);
    }
    if rw > 0 && rw + 2 < w && used + rw <= w {
        out.push_str(&" ".repeat(w - rw - used));
        for s in &l.right {
            if s.s == RAW {
                out.push_str(&s.t);
            } else {
                push_styled(out, &s.t, s.s);
            }
        }
    } else if used < w {
        out.push_str(&" ".repeat(w - used)); // every line is as wide as its place
    }
}

fn span_width(s: &Span) -> usize {
    if s.s == RAW {
        visible_width(&s.t)
    } else {
        width(&s.t)
    }
}

fn push_styled(out: &mut String, t: &str, s: &str) {
    if s.is_empty() {
        out.push_str(t);
    } else {
        out.push_str("\x1b[");
        out.push_str(style(s));
        out.push('m');
        out.push_str(t);
        out.push_str("\x1b[0m");
    }
}

/// A rounded box around lines, with a title in its top edge.
fn boxed(title: &str, right: &str, body: Vec<Line>, w: usize, h: usize) -> Vec<Line> {
    let mut out = Vec::new();
    let iw = w.saturating_sub(4);
    let t = if title.is_empty() { String::new() } else { format!(" {title} ") };
    let rt = if right.is_empty() { String::new() } else { format!(" {right} ") };
    let dash = w.saturating_sub(3 + width(&t) + width(&rt));
    out.push(Line::new().add("╭─", BORDER).add(t, BOLD).add("─".repeat(dash), BORDER).add(rt, DIM).add("╮", BORDER));
    for i in 0..h.saturating_sub(2) {
        let l = body.get(i).cloned().unwrap_or_default();
        let mut s = String::new();
        render_line(&mut s, &l, iw);
        out.push(Line { spans: vec![sp("│ ", BORDER), Span { t: s, s: RAW }, sp(" │", BORDER)], right: vec![] });
    }
    out.push(Line::new().add(format!("╰{}╯", "─".repeat(w.saturating_sub(2))), BORDER));
    out
}

/// Pre-rendered text (with its own colours) inside a box: its width is known.
fn raw_width(l: &Line) -> usize {
    l.spans.iter().map(span_width).sum()
}
fn visible_width(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c == 'm' {
                esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            esc = true;
            continue;
        }
        n += c.width().unwrap_or(0);
    }
    n
}

#[derive(Default, Clone)]
struct Input {
    s: Vec<char>,
    cur: usize,
}
impl Input {
    fn with(s: &str) -> Input {
        let s: Vec<char> = s.chars().collect();
        Input { cur: s.len(), s }
    }
    fn text(&self) -> String {
        self.s.iter().collect()
    }
    fn set(&mut self, t: &str) {
        *self = Input::with(t);
    }
    fn insert(&mut self, t: &str) {
        for c in t.chars().filter(|c| !c.is_control()) {
            self.s.insert(self.cur, c);
            self.cur += 1;
        }
    }
    /// Returns true when the key was for the text.
    fn key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Char('a') if ctrl => self.cur = 0,
            KeyCode::Char('e') if ctrl => self.cur = self.s.len(),
            KeyCode::Char('u') if ctrl => {
                self.s.drain(..self.cur);
                self.cur = 0;
            }
            KeyCode::Char('k') if ctrl => self.s.truncate(self.cur),
            KeyCode::Char('w') if ctrl => {
                let mut i = self.cur;
                while i > 0 && self.s[i - 1] == ' ' {
                    i -= 1;
                }
                while i > 0 && self.s[i - 1] != ' ' && self.s[i - 1] != '/' {
                    i -= 1;
                }
                self.s.drain(i..self.cur);
                self.cur = i;
            }
            KeyCode::Char(c) if !ctrl => self.insert(&c.to_string()),
            KeyCode::Backspace if self.cur > 0 => {
                self.cur -= 1;
                self.s.remove(self.cur);
            }
            KeyCode::Delete if self.cur < self.s.len() => {
                self.s.remove(self.cur);
            }
            KeyCode::Left => self.cur = self.cur.saturating_sub(1),
            KeyCode::Right => self.cur = (self.cur + 1).min(self.s.len()),
            KeyCode::Home => self.cur = 0,
            KeyCode::End => self.cur = self.s.len(),
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        true
    }
    /// The text as one line of a given width, scrolled so the cursor shows.
    /// Returns the line and the cursor's column.
    fn view(&self, w: usize) -> (String, usize) {
        let w = w.max(4);
        let before: String = self.s[..self.cur].iter().collect();
        let mut start = 0;
        while width(&self.s[start..self.cur].iter().collect::<String>()) >= w {
            start += 1;
        }
        let mut out = String::new();
        let mut n = 0;
        for c in &self.s[start..] {
            let cw = c.width().unwrap_or(0);
            if n + cw > w {
                break;
            }
            out.push(*c);
            n += cw;
        }
        let _ = before;
        (out, width(&self.s[start..self.cur].iter().collect::<String>()))
    }
    /// Completes a folder name (Tab in a folder field).
    fn complete_dir(&mut self) -> bool {
        let t = untilde(&self.text());
        let p = Path::new(&t);
        let (dir, part) = if t.ends_with('/') || t.ends_with(std::path::MAIN_SEPARATOR) {
            (p.to_path_buf(), String::new())
        } else {
            (p.parent().map(|x| x.to_path_buf()).unwrap_or_default(), p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default())
        };
        let Ok(rd) = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { &dir }) else { return false };
        let mut names: Vec<String> = rd
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&part) && (!n.starts_with('.') || part.starts_with('.')))
            .collect();
        names.sort();
        if names.is_empty() {
            return false;
        }
        // the longest common start
        let mut common = names[0].clone();
        for n in &names[1..] {
            while !n.starts_with(&common) {
                common.pop();
            }
        }
        let sep = std::path::MAIN_SEPARATOR;
        let mut full = dir.join(&common).to_string_lossy().into_owned();
        if names.len() == 1 {
            full.push(sep);
        }
        self.set(&tilde(&full));
        true
    }
}

#[derive(PartialEq, Clone, Copy)]
enum View {
    Main,
    Songs,
    Logs,
    Settings,
    About,
}

enum Dialog {
    /// Adding (id empty) or moving a playlist.
    Folder { id: String, name: String, link: Input, folder: Input, own: bool, field: usize, err: String },
    Remove { id: String, name: String },
    Quit,
    /// A setting typed in: minutes, time of day, file name pattern.
    Edit { key: String, label: String, input: Input, err: String },
}

#[derive(Default)]
struct Songs {
    id: String,
    rows: Vec<(char, String, String)>, // kind (+ − ✗ or space), text, length
    path: String,
    at: Option<Instant>,
}

struct App {
    link: Link,
    local: bool,
    view: View,
    sel: usize,
    dialog: Option<Dialog>,
    msg: Option<(String, Instant, bool)>,
    tab: usize,
    row: usize,
    songs: Songs,
    scroll: usize,
    log_back: usize,
    filter: Option<Input>,
    frame: usize,
    snap: Value,
    gen: u64,
    done: bool,
    last_busy: bool,
    shown_title: String,
}

struct TermGuard;
impl TermGuard {
    fn on() -> std::io::Result<TermGuard> {
        terminal::enable_raw_mode()?;
        let mut o = std::io::stdout();
        execute!(o, terminal::EnterAlternateScreen, cursor::Hide)?;
        let _ = execute!(o, event::EnableBracketedPaste); // not in old Windows consoles: links are typed in then
        let _ = execute!(o, terminal::SetTitle("mp3mkr"));
        Ok(TermGuard)
    }
}
fn restore_terminal() {
    let mut o = std::io::stdout();
    let _ = execute!(o, event::DisableBracketedPaste);
    let _ = execute!(o, cursor::Show, terminal::LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
}
impl Drop for TermGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn run_tui(link: Link) -> i32 {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        restore_terminal();
        prev(i);
    }));
    let _g = match TermGuard::on() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("cannot use this terminal: {e}");
            return 1;
        }
    };
    let mut app = App {
        local: link.remote.is_none(),
        link,
        view: View::Main,
        sel: 0,
        dialog: None,
        msg: None,
        tab: 0,
        row: 0,
        songs: Songs::default(),
        scroll: 0,
        log_back: 0,
        filter: None,
        frame: 0,
        snap: Value::Null,
        gen: u64::MAX,
        done: false,
        last_busy: false,
        shown_title: "mp3mkr".into(),
    };
    if !app.local {
        app.say("Connected to the mp3mkr that is already running", false);
    }
    let mut last_draw = Instant::now() - Duration::from_secs(1);
    let mut dirty = true;
    let mut stopped = false;
    while !app.done {
        {
            let l = live();
            if l.gen != app.gen {
                app.gen = l.gen;
                app.snap = l.snap.clone();
                if let Some((t, at)) = &l.toast {
                    if at.elapsed() < Duration::from_secs(1) && app.msg.as_ref().map(|m| &m.0 != t).unwrap_or(true) {
                        app.msg = Some((t.clone(), *at, false));
                    }
                }
                if !l.alive {
                    stopped = true;
                }
                dirty = true;
            }
        }
        if stopped || (app.local && quitting()) {
            break;
        }
        let busy = app.busy() || !app.tools_ready();
        if busy != app.last_busy {
            app.last_busy = busy;
            dirty = true;
        }
        // animations only while something happens
        if dirty || (busy && last_draw.elapsed() >= Duration::from_millis(100)) {
            app.frame += 1;
            app.draw();
            last_draw = Instant::now();
            dirty = false;
        }
        if event::poll(Duration::from_millis(if busy { 60 } else { 250 })).unwrap_or(false) {
            match event::read() {
                Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => app.key(k),
                Ok(Event::Paste(s)) => app.paste(&s),
                Ok(Event::Resize(..)) => {}
                _ => continue,
            }
            dirty = true;
        }
        if let Some((_, at, _)) = &app.msg {
            if at.elapsed() > Duration::from_secs(6) {
                app.msg = None;
                dirty = true;
            }
        }
    }
    drop(_g);
    if stopped {
        outln!("The mp3mkr this terminal was showing has stopped.");
        return 1;
    }
    0
}

impl App {
    fn playlists(&self) -> Vec<Playlist> {
        snap_playlists(&self.snap)
    }
    fn settings(&self) -> Settings {
        snap_settings(&self.snap)
    }
    fn busy(&self) -> bool {
        self.playlists().iter().any(|p| !p.state.is_empty())
    }
    fn tools_ready(&self) -> bool {
        self.snap["tools"]["ready"].as_bool().unwrap_or(true)
    }
    fn current(&self) -> Option<Playlist> {
        let ps = self.playlists();
        ps.get(self.sel.min(ps.len().saturating_sub(1))).cloned()
    }
    fn say(&mut self, m: &str, err: bool) {
        self.msg = Some((m.to_string(), Instant::now(), err));
    }
    fn act(&mut self, path: &str, body: Value, ok: &str) -> Option<Value> {
        match self.link.post(path, body) {
            Ok(v) => {
                if !ok.is_empty() {
                    self.say(ok, false);
                }
                Some(v)
            }
            Err(e) => {
                self.say(&e, true);
                None
            }
        }
    }

    // ------------------------------------------------------------ keys

    fn paste(&mut self, s: &str) {
        let s = s.trim();
        match &mut self.dialog {
            Some(Dialog::Folder { link, folder, field, err, .. }) => {
                err.clear();
                if *field == 0 {
                    link.insert(s);
                    if !sources::detect_service(&link.text()).is_empty() {
                        *field = 1; // a whole link: on to the folder
                    }
                } else if *field == 1 {
                    folder.insert(s);
                }
            }
            Some(Dialog::Edit { input, .. }) => input.insert(s),
            None if self.view == View::Main && !sources::detect_service(s).is_empty() => {
                // pasting a link on the main view starts adding it
                self.open_add();
                if let Some(Dialog::Folder { link, field, .. }) = &mut self.dialog {
                    link.set(s);
                    *field = 1;
                }
            }
            _ => {
                if let Some(f) = &mut self.filter {
                    f.insert(s);
                }
            }
        }
    }

    fn key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            if self.dialog.is_some() && !matches!(self.dialog, Some(Dialog::Quit)) {
                self.dialog = None;
                return;
            }
            self.ask_quit();
            return;
        }
        if self.dialog.is_some() {
            self.dialog_key(k);
            return;
        }
        if let Some(f) = &mut self.filter {
            match k.code {
                KeyCode::Esc => self.filter = None,
                KeyCode::Enter => {
                    if f.s.is_empty() {
                        self.filter = None;
                    } else {
                        self.filter = Some(f.clone()); // keep it, stop typing
                        self.filter.as_mut().unwrap().cur = usize::MAX; // marker: done typing
                    }
                }
                _ if f.cur != usize::MAX => {
                    f.key(&k);
                    self.scroll = 0;
                }
                _ => {}
            }
            if self.filter.as_ref().map(|f| f.cur != usize::MAX).unwrap_or(false) {
                return;
            }
        }
        match self.view {
            View::Main => self.main_key(k),
            View::Songs => self.list_key(k, true),
            View::Logs => self.list_key(k, false),
            View::Settings => self.settings_key(k),
            View::About => {
                if matches!(k.code, KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter | KeyCode::Backspace) {
                    self.view = View::Main;
                }
            }
        }
    }

    fn ask_quit(&mut self) {
        if self.local && self.busy() {
            self.dialog = Some(Dialog::Quit);
        } else {
            self.done = true;
        }
    }

    fn open_add(&mut self) {
        let root = {
            let r = sources::s(&self.snap["lastRoot"]);
            if r.is_empty() {
                sources::s(&self.snap["defaultRoot"])
            } else {
                r
            }
        };
        self.dialog = Some(Dialog::Folder { id: String::new(), name: String::new(), link: Input::default(), folder: Input::with(&tilde(&root)), own: true, field: 0, err: String::new() });
    }

    fn open_move(&mut self, p: &Playlist) {
        self.dialog = Some(Dialog::Folder {
            id: p.id.clone(),
            name: p.name.clone(),
            link: Input::default(),
            folder: Input::with(&tilde(&p.root)),
            own: p.dir != ".",
            field: 1,
            err: String::new(),
        });
    }

    fn main_key(&mut self, k: KeyEvent) {
        let ps = self.playlists();
        let n = ps.len();
        let cur = self.current();
        match k.code {
            KeyCode::Char('q') => self.ask_quit(),
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.sel = (self.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Home => self.sel = 0,
            KeyCode::End => self.sel = n.saturating_sub(1),
            KeyCode::Char('a') | KeyCode::Char('+') | KeyCode::Insert => self.open_add(),
            KeyCode::Char('s') => {
                if let Some(p) = cur {
                    if p.state.is_empty() {
                        self.act("/api/sync", json!({"id": p.id}), "");
                    } else {
                        self.say(&format!("{} is busy", p.name), false);
                    }
                }
            }
            KeyCode::Char('S') => {
                if n > 0 {
                    self.act("/api/sync", json!({"id": ""}), "Syncing every playlist");
                }
            }
            KeyCode::Char('c') => {
                if let Some(p) = cur {
                    self.act("/api/check", json!({"id": p.id, "force": true}), "");
                }
            }
            KeyCode::Char('C') => {
                self.act("/api/check", json!({"id": "", "force": true}), "Checking every playlist");
            }
            KeyCode::Char('p') | KeyCode::Char(' ') => {
                if self.busy() {
                    let paused = self.snap["paused"].as_bool().unwrap_or(false);
                    self.act("/api/pause", json!({"pause": !paused}), if paused { "Resumed" } else { "Paused: nothing downloads until you press p again" });
                } else {
                    self.say("Nothing is downloading", false);
                }
            }
            KeyCode::Char('o') => {
                if let Some(p) = cur {
                    let path = p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                    if self.act("/api/open", json!({"id": p.id}), "").is_some() {
                        self.say(&format!("Opened {}", tilde(&path)), false);
                    }
                }
            }
            KeyCode::Char('m') => {
                if let Some(p) = cur {
                    self.open_move(&p);
                }
            }
            KeyCode::Char('x') | KeyCode::Char('d') | KeyCode::Delete => {
                if let Some(p) = cur {
                    self.dialog = Some(Dialog::Remove { id: p.id.clone(), name: p.name.clone() });
                }
            }
            KeyCode::Enter | KeyCode::Right => {
                if let Some(p) = cur {
                    self.open_songs(&p.id);
                }
            }
            KeyCode::Char('l') | KeyCode::Char('L') => {
                self.view = View::Logs;
                self.log_back = 0;
                self.filter = None;
            }
            KeyCode::Char(',') | KeyCode::Char('e') | KeyCode::F(2) => {
                self.view = View::Settings;
                self.row = 0;
            }
            KeyCode::Char('?') | KeyCode::Char('h') | KeyCode::Char('i') | KeyCode::F(1) => self.view = View::About,
            _ => {}
        }
    }

    fn open_songs(&mut self, id: &str) {
        self.songs = Songs { id: id.to_string(), ..Default::default() };
        self.load_songs();
        self.view = View::Songs;
        self.scroll = 0;
        self.filter = None;
    }

    fn load_songs(&mut self) {
        let Ok(v) = self.link.post("/api/tracks", json!({"id": self.songs.id})) else { return };
        let mut rows = Vec::new();
        for x in sources::arr(&v["failed"]) {
            rows.push(('✗', sources::s(x), String::new()));
        }
        for x in sources::arr(&v["pending"]) {
            rows.push(('+', sources::s(x), String::new()));
        }
        for x in sources::arr(&v["gone"]) {
            rows.push(('−', sources::s(x), String::new()));
        }
        for x in sources::arr(&v["tracks"]) {
            rows.push((' ', format!("{} - {}", sources::s(&x["artist"]), sources::s(&x["title"])), crate::sync::mmss(sources::n(&x["dur"]))));
        }
        self.songs.rows = rows;
        self.songs.path = sources::s(&v["path"]);
        self.songs.at = Some(Instant::now());
    }

    fn list_key(&mut self, k: KeyEvent, songs: bool) {
        let page = terminal::size().map(|s| s.1 as usize).unwrap_or(24).saturating_sub(8).max(1);
        if songs {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Left | KeyCode::Backspace => {
                    self.view = View::Main;
                    self.filter = None;
                }
                KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.scroll += 1,
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(page),
                KeyCode::PageDown => self.scroll += page,
                KeyCode::Home | KeyCode::Char('g') => self.scroll = 0,
                KeyCode::End | KeyCode::Char('G') => self.scroll = usize::MAX / 2,
                KeyCode::Char('/') => self.filter = Some(Input::default()),
                KeyCode::Char('s') => {
                    let id = self.songs.id.clone();
                    self.act("/api/sync", json!({"id": id}), "");
                }
                KeyCode::Char('o') => {
                    let id = self.songs.id.clone();
                    if self.act("/api/open", json!({"id": id}), "").is_some() {
                        let p = tilde(&self.songs.path);
                        self.say(&format!("Opened {p}"), false);
                    }
                }
                _ => {}
            }
        } else {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('l') | KeyCode::Backspace => {
                    self.view = View::Main;
                    self.filter = None;
                }
                KeyCode::Up | KeyCode::Char('k') => self.log_back += 1,
                KeyCode::Down | KeyCode::Char('j') => self.log_back = self.log_back.saturating_sub(1),
                KeyCode::PageUp => self.log_back += page,
                KeyCode::PageDown => self.log_back = self.log_back.saturating_sub(page),
                KeyCode::Home | KeyCode::Char('g') => self.log_back = usize::MAX / 2,
                KeyCode::End | KeyCode::Char('G') | KeyCode::Char('f') => self.log_back = 0,
                KeyCode::Char('/') => self.filter = Some(Input::default()),
                _ => {}
            }
        }
    }

    fn dialog_key(&mut self, k: KeyEvent) {
        let Some(d) = self.dialog.as_mut() else { return };
        match d {
            Dialog::Quit => match k.code {
                KeyCode::Char('y') | KeyCode::Char('q') | KeyCode::Enter => self.done = true,
                _ => self.dialog = None,
            },
            Dialog::Remove { id, name } => {
                let (id, name) = (id.clone(), name.clone());
                match k.code {
                    KeyCode::Char('k') | KeyCode::Enter => {
                        self.dialog = None;
                        self.act("/api/remove", json!({"id": id, "deleteFiles": false}), &format!("Removed {name}; its songs stay"));
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') => {
                        self.dialog = None;
                        self.act("/api/remove", json!({"id": id, "deleteFiles": true}), &format!("Removed {name} and its songs"));
                    }
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('n') => self.dialog = None,
                    _ => {}
                }
                let n = self.playlists().len();
                self.sel = self.sel.min(n.saturating_sub(1));
            }
            Dialog::Folder { id, link, folder, own, field, err, .. } => {
                let adding = id.is_empty();
                let first = if adding { 0 } else { 1 };
                match k.code {
                    KeyCode::Esc => self.dialog = None,
                    KeyCode::Up | KeyCode::BackTab => *field = field.saturating_sub(1).max(first),
                    KeyCode::Down => *field = (*field + 1).min(2),
                    KeyCode::Tab => {
                        if !(*field == 1 && folder.complete_dir()) {
                            *field = if *field >= 2 { first } else { *field + 1 };
                        }
                    }
                    KeyCode::Char(' ') if *field == 2 => *own = !*own,
                    KeyCode::Left | KeyCode::Right if *field == 2 => *own = !*own,
                    KeyCode::Enter => {
                        if adding && *field == 0 && link.s.is_empty() {
                            *err = "Paste a playlist link first".into();
                            return;
                        }
                        let root = abs(Path::new(&untilde(&folder.text()))).to_string_lossy().into_owned();
                        let (id, url, flat) = (id.clone(), link.text(), !*own);
                        let res = if adding {
                            self.link.post("/api/add", json!({"url": url.trim(), "root": root, "flat": flat}))
                        } else {
                            self.link.post("/api/move", json!({"id": id, "root": root, "flat": flat}))
                        };
                        match res {
                            Ok(v) => {
                                self.dialog = None;
                                if adding {
                                    let nid = sources::s(&v["id"]);
                                    // the new playlist is selected as soon as it shows
                                    let ps = self.link.state().map(|s| snap_playlists(&s)).unwrap_or_default();
                                    if let Some(i) = ps.iter().position(|p| p.id == nid) {
                                        self.sel = i;
                                    }
                                    self.say("Added. Reading the playlist… then press s to download it", false);
                                } else {
                                    self.say("Moving the songs…", false);
                                }
                            }
                            Err(e) => {
                                if let Some(Dialog::Folder { err, .. }) = self.dialog.as_mut() {
                                    *err = e;
                                }
                            }
                        }
                    }
                    _ => {
                        let inp = if *field == 0 { Some(link) } else if *field == 1 { Some(folder) } else { None };
                        if let Some(i) = inp {
                            if i.key(&k) {
                                err.clear();
                            }
                        }
                    }
                }
            }
            Dialog::Edit { key, input, err, .. } => match k.code {
                KeyCode::Esc => self.dialog = None,
                KeyCode::Enter => {
                    let (key, t) = (key.clone(), input.text().trim().to_string());
                    let v = match key.as_str() {
                        "everyMin" => match t.parse::<i64>() {
                            Ok(n) if (1..=1440).contains(&n) => json!(n),
                            _ => {
                                *err = "Type a number from 1 to 1440".into();
                                return;
                            }
                        },
                        "dailyAt" => {
                            let t = if t.len() == 4 && t.as_bytes()[1] == b':' { format!("0{t}") } else { t };
                            json!(t)
                        }
                        _ => json!(t),
                    };
                    match self.link.post("/api/settings", json!({ key: v })) {
                        Ok(_) => self.dialog = None,
                        Err(e) => *err = e,
                    }
                }
                _ => {
                    if input.key(&k) {
                        err.clear();
                    }
                }
            },
        }
    }

    // ------------------------------------------------------------ settings

    fn setting_rows(&self) -> Vec<SRow> {
        let s = self.settings();
        let on = |b: bool| if b { "On" } else { "Off" }.to_string();
        let auto = self.snap["autoWorkers"].as_i64().unwrap_or(4);
        match self.tab {
            0 => vec![
                SRow::new("Check regularly", "Looks for changes, no downloads", if s.every_min > 0 { format!("every {} min", s.every_min) } else { "Off".into() }, R::Every),
                SRow::new("Check daily", "Once a day at a set time", if s.daily_at.is_empty() { "Off".into() } else { format!("at {}", s.daily_at) }, R::Daily),
                SRow::new("Only on Wi-Fi", "No checks on mobile data", on(s.wifi_only), R::Toggle("wifiOnly", false)),
                SRow::new("Sync automatically", "Download changes right away", on(s.auto_sync), R::Toggle("autoSync", false)),
            ],
            1 => vec![
                SRow::new("Quality", "MP3 bitrate", if s.quality.is_empty() { "Best (V0)".into() } else { format!("{} kbps", s.quality) }, R::Cycle("quality", vec![json!(""), json!("320"), json!("192"), json!("128")])),
                SRow::new("Explicit versions", "Prefer uncensored songs", on(!s.clean), R::Toggle("clean", true)),
                SRow::new("Cover size", "Pixels, in each file", format!("{} px", s.cover_px()), R::Cycle("coverPx", vec![json!(0), json!(600), json!(1000)])),
                SRow::new("Downloads at once", "Fewer use less memory", if s.workers < 1 { format!("Auto ({auto})") } else { s.workers.to_string() }, R::Workers),
                SRow::new("Delete removed songs", "When they leave the playlist", on(!s.keep_removed), R::Toggle("keepRemoved", true)),
            ],
            2 => {
                let cur = if s.naming.is_empty() { "t".to_string() } else { s.naming.clone() };
                let presets = ["t", "ar - t", "n t", "n ar - t", "a - tn t"];
                let own = !presets.contains(&cur.as_str());
                let mut v: Vec<SRow> = presets
                    .iter()
                    .map(|p| SRow::new(&format!("{}.mp3", example_name(p)), "", if cur == *p { "●".into() } else { "○".into() }, R::Preset(p.to_string())))
                    .collect();
                v.push(SRow::new("Own pattern", "Type it with codes", if own { "●".into() } else { "○".into() }, R::Own));
                if own {
                    v.push(SRow::new(&format!("  {cur}"), &format!("→ {}.mp3", example_name(&cur)), "Edit".into(), R::Own));
                }
                v
            }
            3 => self
                .playlists()
                .iter()
                .map(|p| {
                    let f = p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| p.root.clone());
                    SRow::new(&p.name, &tilde(&f), if p.dir == "." { "no own folder".into() } else { "own folder".into() }, R::Folder(p.id.clone()))
                })
                .collect(),
            _ => {
                let mut v = Vec::new();
                // the terminal-only build has no window to keep running in the background
                if !cfg!(feature = "terminal") {
                    v.push(SRow::new("Check while closed", "Keeps running when checks are on", on(s.background), R::Toggle("background", false)));
                    v.push(SRow::new("Start at login", "Quietly, in the background", on(s.start_at_login), R::Toggle("startAtLogin", false)));
                }
                v.push(SRow::new("Notifications", "When playlists change or finish", on(!s.quiet), R::Toggle("quiet", true)));
                v
            }
        }
    }

    fn settings_key(&mut self, k: KeyEvent) {
        let rows = self.setting_rows();
        let s = self.settings();
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char(',') | KeyCode::Backspace => {
                self.view = View::Main;
                return;
            }
            KeyCode::Tab | KeyCode::Char(']') => {
                self.tab = (self.tab + 1) % 5;
                self.row = 0;
                return;
            }
            KeyCode::BackTab | KeyCode::Char('[') => {
                self.tab = (self.tab + 4) % 5;
                self.row = 0;
                return;
            }
            KeyCode::Char(c @ '1'..='5') => {
                self.tab = c as usize - '1' as usize;
                self.row = 0;
                return;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.row = self.row.saturating_sub(1);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.row = (self.row + 1).min(rows.len().saturating_sub(1));
                return;
            }
            _ => {}
        }
        let Some(r) = rows.get(self.row.min(rows.len().saturating_sub(1))) else {
            // nothing in this tab: arrows switch tabs
            match k.code {
                KeyCode::Left => self.tab = (self.tab + 4) % 5,
                KeyCode::Right => self.tab = (self.tab + 1) % 5,
                _ => {}
            }
            return;
        };
        let (left, right, enter) = (
            k.code == KeyCode::Left || k.code == KeyCode::Char('-') || k.code == KeyCode::Char('h'),
            k.code == KeyCode::Right || k.code == KeyCode::Char('+') || k.code == KeyCode::Char('l'),
            k.code == KeyCode::Enter || k.code == KeyCode::Char(' '),
        );
        if !(left || right || enter) {
            return;
        }
        let set = |app: &mut App, key: &str, v: Value| {
            app.act("/api/settings", json!({ key: v }), "");
        };
        match &r.kind {
            R::Toggle(key, inv) => {
                let cur = self.snap["settings"][*key].as_bool().unwrap_or(false);
                let want = if left { *inv } else if right { !*inv } else { !cur };
                if want != cur {
                    set(self, key, json!(want));
                }
            }
            R::Cycle(key, vals) => {
                let cur = &self.snap["settings"][*key];
                let i = vals.iter().position(|v| v == cur || (v.as_i64() == Some(0) && cur.as_i64().map(|x| x < 100).unwrap_or(false))).unwrap_or(0);
                let n = vals.len();
                let j = if left { (i + n - 1) % n } else { (i + 1) % n };
                set(self, key, vals[j].clone());
            }
            R::Workers => {
                let w = s.workers.clamp(0, 8);
                let w = if left { (w - 1).max(0) } else if right || enter { if w >= 8 { 0 } else { w + 1 } } else { w };
                set(self, "workers", json!(w));
            }
            R::Every => {
                const STEPS: [i64; 10] = [5, 10, 15, 30, 60, 120, 180, 360, 720, 1440];
                if enter && k.code == KeyCode::Enter && s.every_min > 0 {
                    self.dialog = Some(Dialog::Edit { key: "everyMin".into(), label: "Check every … minutes".into(), input: Input::with(&s.every_min.to_string()), err: String::new() });
                } else if enter {
                    set(self, "everyMin", json!(if s.every_min > 0 { 0 } else { 10 }));
                } else if right {
                    let n = STEPS.iter().copied().find(|x| *x > s.every_min).unwrap_or(1440);
                    set(self, "everyMin", json!(n));
                } else {
                    let n = STEPS.iter().rev().copied().find(|x| *x < s.every_min).unwrap_or(0);
                    set(self, "everyMin", json!(n));
                }
            }
            R::Daily => {
                if enter && k.code == KeyCode::Enter && !s.daily_at.is_empty() {
                    self.dialog = Some(Dialog::Edit { key: "dailyAt".into(), label: "Check daily at (HH:MM)".into(), input: Input::with(&s.daily_at), err: String::new() });
                } else if enter {
                    set(self, "dailyAt", json!(if s.daily_at.is_empty() { "08:00" } else { "" }));
                } else {
                    let (h, m) = s.daily_at.split_once(':').map(|(h, m)| (h.parse::<i64>().unwrap_or(8), m.parse::<i64>().unwrap_or(0))).unwrap_or((8, 0));
                    let t = (h * 60 + m + if right { 15 } else { -15 }).rem_euclid(1440);
                    let t = t - t % 15;
                    set(self, "dailyAt", json!(format!("{:02}:{:02}", t / 60, t % 60)));
                }
            }
            R::Preset(p) => {
                if enter {
                    set(self, "naming", json!(p));
                }
            }
            R::Own => {
                if enter {
                    let cur = if s.naming.is_empty() { "t".to_string() } else { s.naming.clone() };
                    self.dialog = Some(Dialog::Edit { key: "naming".into(), label: "File names".into(), input: Input::with(&cur), err: String::new() });
                }
            }
            R::Folder(id) => {
                if enter {
                    if let Some(p) = self.playlists().into_iter().find(|p| p.id == *id) {
                        self.open_move(&p);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ drawing

    fn draw(&mut self) {
        let (w, h) = terminal::size().map(|(w, h)| (w as usize, h as usize)).unwrap_or((80, 24));
        let w = w.max(20);
        let h = h.max(8);
        let mut lines: Vec<Line> = Vec::new();
        lines.push(self.header(w));
        lines.push(Line::new());
        let body_h = h - 3;
        let mut cursor_at: Option<(usize, usize)> = None;
        let body = match self.view {
            View::Main => self.main_view(w, body_h),
            View::Songs => self.songs_view(w, body_h),
            View::Logs => self.logs_view(w, body_h),
            View::Settings => self.settings_view(w, body_h),
            View::About => self.about_view(w, body_h),
        };
        lines.extend(body);
        lines.truncate(h - 1);
        while lines.len() < h - 1 {
            lines.push(Line::new());
        }
        // a dialog in the middle, on its own
        if self.dialog.is_some() {
            for l in lines.iter_mut().skip(2) {
                *l = Line::new();
            }
            let (dl, cur) = self.dialog_lines(w);
            let top = (h.saturating_sub(dl.len())) / 2;
            let dw = dl.iter().map(raw_width).max().unwrap_or(0);
            let left = (w.saturating_sub(dw)) / 2;
            for (i, l) in dl.into_iter().enumerate() {
                if top + i < lines.len() {
                    let mut pad = Line::new().add(" ".repeat(left), "");
                    pad.spans.extend(l.spans);
                    lines[top + i] = pad;
                }
            }
            if let Some((r, c)) = cur {
                cursor_at = Some((top + r, left + c));
            }
        }
        if let Some(f) = &self.filter {
            if f.cur != usize::MAX && matches!(self.view, View::Songs | View::Logs) {
                let (t, c) = f.view(w.saturating_sub(12));
                lines[h - 2] = Line::new().add(" / ", ACCENT).add(t, "").add("   Enter keep · Esc clear", DIM);
                cursor_at = Some((h - 2, 3 + c));
            }
        }
        let title = self.title();
        if title != self.shown_title {
            let _ = execute!(std::io::stdout(), terminal::SetTitle(&title));
            self.shown_title = title;
        }
        let footer = self.footer(w);
        let mut out = String::with_capacity(w * h * 2);
        out.push_str("\x1b[?2026h"); // draw at once where the terminal supports it
        for (i, l) in lines.iter().enumerate() {
            out.push_str(&format!("\x1b[{};1H", i + 1));
            render_line(&mut out, l, w);
        }
        // the last row stays one short: some consoles scroll when its last cell is written
        out.push_str(&format!("\x1b[{};1H", h));
        render_line(&mut out, &footer, w - 1);
        out.push_str("\x1b[0m");
        match cursor_at {
            Some((r, c)) => out.push_str(&format!("\x1b[{};{}H\x1b[?25h", r + 1, c + 1)),
            None => out.push_str("\x1b[?25l"),
        }
        out.push_str("\x1b[?2026l");
        let mut o = std::io::stdout().lock();
        let _ = o.write_all(out.as_bytes());
        let _ = o.flush();
    }

    /// The window's title: progress while syncing.
    fn title(&self) -> String {
        let ps = self.playlists();
        if let Some(p) = ps.iter().find(|p| p.state == "syncing" && p.todo > 0) {
            return format!("mp3mkr · {} {}/{}", p.name, p.done, p.todo);
        }
        let n: i64 = ps.iter().map(|p| p.added + p.removed).sum();
        if n > 0 {
            return format!("mp3mkr · {n} change{}", if n == 1 { "" } else { "s" });
        }
        "mp3mkr".into()
    }

    fn spin(&self) -> &'static str {
        SPIN[self.frame % SPIN.len()]
    }

    fn header(&self, _w: usize) -> Line {
        // the logo: three bars, dancing while something happens
        const BARS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
        let busy = self.last_busy;
        let mut logo = String::new();
        for i in 0..3 {
            let lvl = if busy {
                let ph = (self.frame as f64 * 0.35 + i as f64 * 2.1).sin();
                ((ph + 1.0) * 3.5) as usize
            } else {
                [3, 6, 4][i]
            };
            logo.push_str(BARS[lvl.min(7)]);
        }
        let mut l = Line::new().add(" ", "").add(logo, ACCENT).add(" mp3mkr", BOLD).add(format!(" {VERSION}"), DIM);
        let place = match self.view {
            View::Main => String::new(),
            View::Songs => self.playlists().into_iter().find(|p| p.id == self.songs.id).map(|p| p.name).unwrap_or_default(),
            View::Logs => "Logs".into(),
            View::Settings => "Settings".into(),
            View::About => "About".into(),
        };
        if !place.is_empty() {
            l = l.add("  ›  ", BORDER).add(fit(&place, 40), "");
        }
        if !self.local {
            l = l.add("  · connected", DIM);
        }
        let t = &self.snap["tools"];
        if !t["error"].as_str().unwrap_or("").is_empty() {
            l = l.r(format!("✗ {}", fit(t["error"].as_str().unwrap_or(""), 50)), RED);
        } else if !t["ready"].as_bool().unwrap_or(true) {
            let st = t["status"].as_str().unwrap_or("Getting ready");
            l = l.r(format!("{} {}", self.spin(), fit(st, 50)), DIM);
        } else if self.snap["paused"].as_bool().unwrap_or(false) {
            l = l.r("⏸ Paused", YELLOW);
        } else {
            let ps = self.playlists();
            let changed: i64 = ps.iter().filter(|p| p.state.is_empty()).map(|p| p.added + p.removed).sum();
            if changed > 0 {
                l = l.r(format!("● {changed} change{}", if changed == 1 { "" } else { "s" }), YELLOW);
            } else if !ps.is_empty() && !busy {
                l = l.r("✓ All up to date", GREEN);
            }
        }
        l.r(" ", "")
    }

    fn footer(&self, w: usize) -> Line {
        let keys: Vec<(&str, &str)> = if self.dialog.is_some() {
            vec![]
        } else {
            match self.view {
                View::Main => {
                    let mut k = vec![("a", "add"), ("s", "sync"), ("S", "sync all"), ("⏎", "songs"), (",", "settings"), ("l", "logs"), ("c", "check")];
                    if self.busy() {
                        k.insert(3, ("p", if self.snap["paused"].as_bool().unwrap_or(false) { "resume" } else { "pause" }));
                    }
                    k.extend([("m", "move"), ("o", "open"), ("x", "remove"), ("?", "help"), ("q", "quit")]);
                    k
                }
                View::Songs => vec![("↑↓", "scroll"), ("/", "search"), ("s", "sync"), ("o", "open folder"), ("esc", "back")],
                View::Logs => vec![("↑↓", "scroll"), ("/", "search"), ("G", "newest"), ("esc", "back")],
                View::Settings => vec![("tab", "next tab"), ("↑↓", "choose"), ("⏎", "change"), ("←→", "adjust"), ("esc", "back")],
                View::About => vec![("esc", "back")],
            }
        };
        let mut l = Line::new().add(" ", "");
        let mut used = 1;
        // the quit and help keys stay; others are dropped from the end when too narrow
        let must = |k: &str| k == "q" || k == "?" || k == "esc";
        let need_must: usize = keys.iter().filter(|(k, _)| must(k)).map(|(k, d)| width(k) + width(d) + 5).sum();
        let mut budget = w.saturating_sub(need_must + 2);
        for (k, d) in &keys {
            let cost = width(k) + width(d) + 5;
            if !must(k) {
                if cost > budget {
                    continue;
                }
                budget -= cost;
            }
            l = l.add(format!(" {k} "), REV).add(format!(" {d}  "), DIM);
            used += cost;
        }
        if let Some((m, _, err)) = &self.msg {
            let room = w.saturating_sub(used + 2);
            if room > 10 {
                l = l.r(fit(m, room), if *err { RED } else { GREEN }).r(" ", "");
            }
        }
        l
    }

    fn main_view(&mut self, w: usize, h: usize) -> Vec<Line> {
        let ps = self.playlists();
        if self.sel >= ps.len() {
            self.sel = ps.len().saturating_sub(1);
        }
        let iw = w.saturating_sub(4);
        let mut blocks: Vec<Vec<Line>> = Vec::new();
        for (i, p) in ps.iter().enumerate() {
            let selected = i == self.sel;
            let mut b = Vec::new();
            let (st, col) = status(p, self.spin());
            let mark = if selected { sp("▌ ", ACCENT) } else { sp("  ", "") };
            b.push(Line { spans: vec![mark.clone(), sp(p.name.clone(), if selected { ACCENT } else { BOLD })], right: vec![sp(st, col)] });
            let folder = p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| p.root.clone());
            let info = format!("{} · {}", svc(p), songs_word(p.total));
            let when = if p.state.is_empty() && !p.last_sync.is_zero() { format!("synced {}", ago(&p.last_sync)) } else { String::new() };
            let room = iw.saturating_sub(width(&info) + width(&when) + 8);
            b.push(Line {
                spans: vec![if selected { sp("▌ ", ACCENT) } else { sp("  ", "") }, sp(info, DIM), sp("  ", ""), sp(fit_path(&tilde(&folder), room), DIM)],
                right: vec![sp(when, DIM)],
            });
            if p.state == "syncing" || p.state == "moving" {
                b.push(progress_line(p, iw, selected, self.frame));
            } else if !p.error.is_empty() {
                b.push(Line::new().add(if selected { "▌ " } else { "  " }, ACCENT).add(fit(&p.error, iw.saturating_sub(2)), RED));
            } else if !p.warning.is_empty() {
                b.push(Line::new().add(if selected { "▌ " } else { "  " }, ACCENT).add(fit(&p.warning, iw.saturating_sub(2)), YELLOW));
            }
            blocks.push(b);
        }
        // the playlists get what they need, the log the rest (at least a few lines)
        let need: usize = blocks.iter().map(|b| b.len() + 1).sum::<usize>().max(2) + 1;
        let log_min = if h > 18 { 6 } else { 0 };
        let list_h = need.min(h.saturating_sub(log_min)).max(4);
        let mut body: Vec<Line> = Vec::new();
        if ps.is_empty() {
            body.push(Line::new());
            body.push(Line::new().add("  ▄▇▅  ", ACCENT).add("No playlists yet", BOLD));
            body.push(Line::new());
            body.push(Line::new().add("  Press ", DIM).add(" a ", REV).add(" and paste an Apple Music, Spotify or YouTube Music playlist link,", DIM));
            body.push(Line::new().add("  or just paste the link here.", DIM));
        } else {
            // scroll so the selected playlist shows
            let room = list_h.saturating_sub(2);
            let mut start = 0;
            loop {
                let used: usize = blocks[start..=self.sel].iter().map(|b| b.len() + 1).sum();
                if used <= room + 1 || start >= self.sel {
                    break;
                }
                start += 1;
            }
            for b in &blocks[start..] {
                body.extend(b.iter().cloned());
                body.push(Line::new());
            }
            body.pop();
        }
        let list_h = if ps.is_empty() { (body.len() + 3).min(h) } else { list_h };
        let count = if ps.len() > 1 { format!("{} of {}", self.sel + 1, ps.len()) } else { String::new() };
        let mut out = boxed("Playlists", &count, body, w, list_h);
        let log_h = h.saturating_sub(list_h);
        if log_h >= 3 {
            let logs = live().logs.clone();
            let n = log_h - 2;
            let lines: Vec<Line> = logs[logs.len().saturating_sub(n)..].iter().map(|(t, m)| log_line(t, m)).collect();
            out.extend(boxed("Logs", "l to see all", lines, w, log_h));
        }
        out
    }

    fn songs_view(&mut self, w: usize, h: usize) -> Vec<Line> {
        if self.songs.at.map(|t| t.elapsed() > Duration::from_secs(3)).unwrap_or(true) {
            self.load_songs();
        }
        let p = self.playlists().into_iter().find(|p| p.id == self.songs.id);
        let Some(p) = p else {
            self.view = View::Main;
            return Vec::new();
        };
        let iw = w.saturating_sub(4);
        let filt = self.filter.as_ref().map(|f| f.text().to_lowercase()).unwrap_or_default();
        let rows: Vec<&(char, String, String)> = self.songs.rows.iter().filter(|r| filt.is_empty() || r.1.to_lowercase().contains(&filt)).collect();
        let mut head = vec![
            Line::new().add(svc(&p).to_string(), DIM).add(" · ", DIM).add(songs_word(p.total), DIM).r(status(&p, self.spin()).0, status(&p, self.spin()).1),
            Line::new().add(fit_path(&tilde(&self.songs.path), iw), DIM),
        ];
        if p.state == "syncing" {
            head.push(progress_line(&p, iw, false, self.frame));
        }
        head.push(Line::new());
        let room = h.saturating_sub(2 + head.len());
        let max_scroll = rows.len().saturating_sub(room);
        self.scroll = self.scroll.min(max_scroll);
        let mut body = head;
        let mut num = 0;
        for (i, r) in rows.iter().enumerate() {
            if r.0 == ' ' {
                num += 1;
            }
            if i < self.scroll || body.len() >= h.saturating_sub(2) {
                continue;
            }
            let l = match r.0 {
                '+' => Line::new().add("  + ", GREEN).add(r.1.clone(), "").r("new", GREEN),
                '−' => Line::new().add("  − ", YELLOW).add(r.1.clone(), DIM).r("removed from the playlist", YELLOW),
                '✗' => Line::new().add("  ✗ ", RED).add(r.1.clone(), RED),
                _ => {
                    // title first, the artist quieter
                    let (artist, title) = r.1.split_once(" - ").unwrap_or(("", &r.1));
                    let mut l = Line::new().add(format!("{num:>3}  "), BORDER).add(title.to_string(), "");
                    if !artist.is_empty() {
                        l = l.add(format!("  {artist}"), DIM);
                    }
                    l.r(r.2.clone(), DIM)
                }
            };
            body.push(l);
        }
        if rows.is_empty() {
            body.push(Line::new().add(if filt.is_empty() { "  No songs yet: press s to sync" } else { "  Nothing found" }, DIM));
        }
        let pos = if rows.len() > room { format!("{}–{} of {}", self.scroll + 1, (self.scroll + room).min(rows.len()), rows.len()) } else { String::new() };
        let title = if filt.is_empty() { p.name.clone() } else { format!("{} · “{}”", p.name, filt) };
        boxed(&fit(&title, w.saturating_sub(24)), &pos, body, w, h)
    }

    fn logs_view(&mut self, w: usize, h: usize) -> Vec<Line> {
        let filt = self.filter.as_ref().map(|f| f.text().to_lowercase()).unwrap_or_default();
        let logs: Vec<(String, String)> = live().logs.iter().filter(|(_, m)| filt.is_empty() || m.to_lowercase().contains(&filt)).cloned().collect();
        let room = h.saturating_sub(2);
        let max_back = logs.len().saturating_sub(room);
        self.log_back = self.log_back.min(max_back);
        let end = logs.len() - self.log_back;
        let lines: Vec<Line> = logs[end.saturating_sub(room)..end].iter().map(|(t, m)| log_line(t, m)).collect();
        let right = if self.log_back > 0 { format!("{} newer below · G", self.log_back) } else { format!("{} lines", logs.len()) };
        let title = if filt.is_empty() { "Logs".to_string() } else { format!("Logs · “{filt}”") };
        boxed(&title, &right, lines, w, h)
    }

    fn settings_view(&mut self, w: usize, h: usize) -> Vec<Line> {
        let names = ["Schedule", "Downloads", "Names", "Folders", "App"];
        let mut tabs = Line::new().add(" ", "");
        for (i, n) in names.iter().enumerate() {
            if i == self.tab {
                tabs = tabs.add(format!(" {n} "), SEL);
            } else {
                tabs = tabs.add(format!(" {n} "), DIM);
            }
            tabs = tabs.add(" ", "");
        }
        let rows = self.setting_rows();
        self.row = self.row.min(rows.len().saturating_sub(1));
        let mut body = vec![tabs, Line::new()];
        if rows.is_empty() {
            body.push(Line::new().add("  No playlists yet.", DIM));
        }
        let iw = w.saturating_sub(4);
        for (i, r) in rows.iter().enumerate() {
            let sel = i == self.row;
            let val_style = match r.value.as_str() {
                "On" | "●" => GREEN,
                "Off" | "○" => DIM,
                _ => "",
            };
            let shown = if sel && matches!(r.kind, R::Cycle(..) | R::Workers | R::Every | R::Daily) && r.value != "Off" { format!("‹ {} ›", r.value) } else { r.value.clone() };
            let label_w = if r.desc.is_empty() { iw.saturating_sub(width(&shown) + 4) } else { (iw / 2).max(12) };
            let lab = fit(&r.label, label_w);
            let pad = label_w.saturating_sub(width(&lab));
            body.push(Line {
                spans: vec![if sel { sp("▌ ", ACCENT) } else { sp("  ", "") }, sp(lab, if sel { ACCENT } else { BOLD }), sp(" ".repeat(pad + 1), ""), sp(r.desc.clone(), DIM)],
                right: vec![sp(shown, if sel && val_style.is_empty() { BOLD } else { val_style })],
            });
            if self.tab != 2 && self.tab != 3 {
                body.push(Line::new());
            }
        }
        if self.tab == 2 {
            body.push(Line::new());
            body.extend(code_lines(w.saturating_sub(6), 2));
        }
        if self.tab == 3 && !rows.is_empty() {
            body.push(Line::new());
            body.push(Line::new().add("  ⏎ moves a playlist to another folder; its songs move along.", DIM));
        }
        let cfgdir = paths_text();
        if self.tab == 4 && !cfgdir.is_empty() {
            body.push(Line::new().add(format!("  Settings are kept in {}", tilde(&cfgdir)), DIM));
        }
        boxed("Settings", "", body, w, h)
    }

    fn about_view(&self, w: usize, h: usize) -> Vec<Line> {
        let mut body = vec![
            Line::new().add("mp3mkr ", BOLD).add(VERSION, DIM).add("  keeps Apple Music, Spotify and YouTube Music playlists as tagged MP3 files", DIM),
            Line::new().add(GITHUB, CYAN),
            Line::new(),
        ];
        let keys = [
            ("a / paste", "add a playlist"),
            ("s · S", "sync it · sync all"),
            ("c · C", "check for changes · check all"),
            ("⏎", "its songs (/ to search)"),
            ("p", "pause or resume downloads"),
            ("m", "move it to another folder"),
            ("o", "open its folder"),
            ("x", "remove it (keep or delete the songs)"),
            ("l", "all logs"),
            (",", "settings"),
            ("q", "quit"),
        ];
        let qr = crate::qr::terminal(GITHUB);
        let qr_lines: Vec<&str> = qr.lines().collect();
        let qw = qr_lines.first().map(|l| width(l)).unwrap_or(0);
        let show_qr = w > qw + 52 && h > qr_lines.len() + 4;
        for (i, (k, d)) in keys.iter().enumerate() {
            let mut l = Line::new().add(format!("{k:>10}  "), BOLD).add(*d, "");
            if show_qr {
                if let Some(q) = qr_lines.get(i) {
                    l = l.r(q.to_string(), "");
                }
            }
            body.push(l);
        }
        if show_qr {
            for q in qr_lines.iter().skip(keys.len()) {
                body.push(Line::new().r(q.to_string(), ""));
            }
        }
        body.push(Line::new());
        body.push(Line::new().add(format!("Commands for scripts: {} help", exe_name()), DIM));
        boxed("Help", "", body, w, h)
    }

    /// A dialog's lines, and where its text cursor is.
    fn dialog_lines(&self, w: usize) -> (Vec<Line>, Option<(usize, usize)>) {
        let dw = (w.saturating_sub(4)).clamp(30, 74);
        let iw = dw - 4;
        let mut body: Vec<Line> = Vec::new();
        let mut cur = None;
        let title;
        match self.dialog.as_ref().unwrap() {
            Dialog::Quit => {
                title = "Quit mp3mkr?".to_string();
                body.push(Line::new().add("A sync is still running; it stops when you quit.", ""));
                body.push(Line::new());
                body.push(Line::new().add(" y ", REV).add(" quit   ", DIM).add(" esc ", REV).add(" keep running", DIM));
            }
            Dialog::Remove { name, .. } => {
                title = format!("Remove {}?", fit(name, iw.saturating_sub(10)));
                body.push(Line::new().add("mp3mkr stops syncing it.", ""));
                body.push(Line::new());
                body.push(Line::new().add(" k ", REV).add(" keep the songs   ", DIM).add(" d ", REV).add(" delete the songs too   ", RED).add(" esc ", REV).add(" cancel", DIM));
            }
            Dialog::Folder { id, name, link, folder, own, field, err } => {
                let adding = id.is_empty();
                title = if adding { "Add a playlist".to_string() } else { format!("Move {}", fit(name, iw.saturating_sub(6))) };
                let fieldbox = |label: &str, inp: &Input, active: bool, ph: &str, body: &mut Vec<Line>, cur: &mut Option<(usize, usize)>| {
                    body.push(Line::new().add(label.to_string(), if active { ACCENT } else { DIM }));
                    let (t, c) = inp.view(iw.saturating_sub(2));
                    let shown = if t.is_empty() { ph.to_string() } else { t.clone() };
                    let style = if t.is_empty() { DIM } else { "" };
                    body.push(Line::new().add(if active { "› " } else { "  " }, ACCENT).add(shown, style));
                    if active {
                        *cur = Some((body.len() - 1, 2 + c));
                    }
                    body.push(Line::new());
                };
                if adding {
                    fieldbox("Playlist link", link, *field == 0, "paste an Apple Music, Spotify or YouTube Music link", &mut body, &mut cur);
                }
                fieldbox("Save in folder", folder, *field == 1, "", &mut body, &mut cur);
                let on = if *own { "● On " } else { "○ Off" };
                body.push(
                    Line::new()
                        .add(if *field == 2 { "› " } else { "  " }, ACCENT)
                        .add("Own folder ", if *field == 2 { ACCENT } else { BOLD })
                        .add(on, if *own { GREEN } else { DIM })
                        .add(if *own { "  a folder named like the playlist" } else { "  songs straight into the folder" }, DIM),
                );
                body.push(Line::new());
                if !err.is_empty() {
                    body.push(Line::new().add(fit(err, iw), RED));
                    body.push(Line::new());
                }
                body.push(Line::new().add(" ⏎ ", REV).add(if adding { " add  " } else { " move  " }, DIM).add(" ↑↓ ", REV).add(" field  ", DIM).add(" tab ", REV).add(" complete folder  ", DIM).add(" esc ", REV).add(" cancel", DIM));
            }
            Dialog::Edit { key, label, input, err } => {
                title = label.clone();
                let (t, c) = input.view(iw.saturating_sub(2));
                body.push(Line::new().add("› ", ACCENT).add(t, ""));
                cur = Some((0, 2 + c));
                body.push(Line::new());
                if key == "naming" {
                    let txt = input.text();
                    match check_template(&txt) {
                        Ok(()) => body.push(Line::new().add("→ ", DIM).add(format!("{}.mp3", example_name(&txt)), GREEN)),
                        Err(e) => body.push(Line::new().add(e, RED)),
                    }
                    body.push(Line::new());
                    body.extend(code_lines(iw, 0));
                    body.push(Line::new().add("Other text stays as typed; put it in 'quotes' if it looks like a code.", DIM));
                    body.push(Line::new());
                }
                if !err.is_empty() {
                    body.push(Line::new().add(fit(err, iw), RED));
                    body.push(Line::new());
                }
                body.push(Line::new().add(" ⏎ ", REV).add(" save  ", DIM).add(" esc ", REV).add(" cancel", DIM));
            }
        }
        let n = body.len() + 4;
        let mut padded = vec![Line::new()];
        padded.extend(body);
        padded.push(Line::new());
        let lines = boxed(&title, "", padded, dw, n);
        // the box's rows: top edge, blank, body…; the cursor is inside the border
        let cur = cur.map(|(r, c)| (r + 2, c + 2));
        (lines, cur)
    }
}

fn paths_text() -> String {
    PATHS.get().map(|p| p.cdir.to_string_lossy().into_owned()).unwrap_or_default()
}

fn log_line(t: &str, m: &str) -> Line {
    Line::new().add(format!("{t} "), DIM).add(m.to_string(), log_color(m))
}

fn progress_line(p: &Playlist, iw: usize, selected: bool, frame: usize) -> Line {
    let mark = if selected { sp("▌ ", ACCENT) } else { sp("  ", "") };
    let mut info = Vec::new();
    if p.todo > 0 {
        info.push(format!("{}/{}", p.done, p.todo));
    }
    if p.speed > 0.0 {
        info.push(fmt_speed(p.speed));
    }
    if p.eta > 0 {
        info.push(format!("{} left", fmt_left(p.eta)));
    }
    let mut info = info.join(" · ");
    let bar_w = (iw / 3).clamp(10, 40);
    let mut l = Line { spans: vec![mark], right: vec![] };
    if p.todo > 0 {
        let frac = (p.done as f64 / p.todo as f64).clamp(0.0, 1.0);
        // half steps: ━ full, ╸ half
        let halves = (frac * bar_w as f64 * 2.0).round() as usize;
        let (full, half) = (halves / 2, halves % 2);
        l = l.add("━".repeat(full), CYAN).add("╸".repeat(half), CYAN).add("━".repeat(bar_w - full - half), TRACK);
        info = format!("{:>3}%  {info}", (frac * 100.0).round() as i64);
    } else {
        // not known yet: a light runs along the bar
        let pos = frame % (bar_w + 6);
        let (a, b) = (pos.saturating_sub(4).min(bar_w), pos.min(bar_w));
        l = l.add("━".repeat(a), TRACK).add("━".repeat(b - a), CYAN).add("━".repeat(bar_w - b), TRACK);
    }
    l = l.add(format!("  {info}"), "");
    let room = iw.saturating_sub(bar_w + width(&info) + 6);
    if room > 8 && !p.progress.is_empty() {
        l = l.add(format!("  {}", fit(&p.progress, room)), DIM);
    }
    l
}

/// The file name codes, as many to a line as fit.
fn code_lines(w: usize, indent: usize) -> Vec<Line> {
    let mut out = Vec::new();
    let head = format!("{}Codes  ", " ".repeat(indent));
    let pad = width(&head);
    let mut l = Line::new().add(head, DIM);
    let mut used = pad;
    for c in NAME_CODES.iter() {
        let piece = format!("{} {}   ", c.code, c.desc);
        if used + width(&piece) > w && used > pad {
            out.push(l);
            l = Line::new().add(" ".repeat(pad), "");
            used = pad;
        }
        used += width(&piece);
        l = l.add(format!("{} ", c.code), BOLD).add(format!("{}   ", c.desc), DIM);
    }
    out.push(l);
    out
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

struct SRow {
    label: String,
    desc: String,
    value: String,
    kind: R,
}
impl SRow {
    fn new(label: &str, desc: &str, value: String, kind: R) -> SRow {
        SRow { label: label.into(), desc: desc.into(), value, kind }
    }
}
enum R {
    Toggle(&'static str, bool), // key, shown inverted
    Cycle(&'static str, Vec<Value>),
    Workers,
    Every,
    Daily,
    Preset(String),
    Own,
    Folder(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting() {
        assert_eq!(fit("hello", 10), "hello");
        assert_eq!(fit("hello world", 6), "hello…");
        assert_eq!(width(&fit("日本語のタイトル", 7)), 7);
        let p = fit_path("/home/me/Music/Top Songs", 24);
        assert!(width(&p) <= 24, "{p}");
        assert!(p.ends_with("Top Songs"), "{p}");
    }

    #[test]
    fn lines_fit_the_width() {
        let l = Line::new().add("a long playlist name that goes on", BOLD).r("✓ Up to date", GREEN);
        let mut s = String::new();
        render_line(&mut s, &l, 30);
        assert_eq!(visible_width(&s), 30);
        let b = boxed("Playlists", "1 of 2", vec![l], 40, 3);
        for x in &b {
            let mut s = String::new();
            render_line(&mut s, x, 40);
            assert_eq!(visible_width(&s), 40, "{s:?}");
        }
    }

    #[test]
    fn input_edits() {
        let mut i = Input::with("abc");
        i.key(&KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        i.key(&KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(i.text(), "abXc");
        i.key(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(i.text(), "c");
        let (v, c) = Input::with("0123456789").view(5);
        assert!(width(&v) <= 5 && c <= 5);
    }

    #[test]
    fn events_parse() {
        read_events(std::io::Cursor::new(b"event: log\ndata: {\"t\":\"10:00:00\",\"msg\":\"hi\"}\n\n: ping\n\n".to_vec()));
        assert!(live().logs.iter().any(|(t, m)| t == "10:00:00" && m == "hi"));
    }
}
