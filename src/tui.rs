//! The terminal version: one screen used with the keyboard, and commands for
//! scripts (`list`, `add`, `sync`, …). It runs mp3mkr itself, or drives the
//! copy that is already running on this computer.

use crate::sources;
use crate::state::*;
use crate::{APP_NAME, DEFAULT_PORT, VERSION};
use serde_json::{json, Value};
use std::io::{BufRead, IsTerminal, Read, Write};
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
    term::setup();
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
            screen(&link)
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
         {}\n  {e}                       the screen: link, playlists and settings\n  \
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
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn b(&self, s: &str) -> String {
        self.c(BOLD, s)
    }
    fn d(&self, s: &str) -> String {
        self.c(DIM, s)
    }
}

/// A playlist's status: text and colour.
fn status(p: &Playlist, spin: &str) -> (String, &'static str) {
    match p.state.as_str() {
        "syncing" => {
            let ph = if p.phase.is_empty() { "Syncing".to_string() } else { p.phase.clone() };
            return (format!("{spin} {ph}"), DIM);
        }
        "checking" => return (format!("{spin} Checking"), DIM),
        "moving" => return (format!("{spin} Moving"), DIM),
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
            outp!("\r\x1b[K{}", st.c(DIM, &fit(&s, w - 1)));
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
            sources::enrich(&mut t, &service);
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

const BOLD: &str = "1";
const DIM: &str = "2";
const REV: &str = "7";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";

// ---------------------------------------------------------------- the terminal itself

/// Raw keyboard input and the window's size, per system.
#[cfg(unix)]
mod term {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// Asked to end from outside (kill, the window closed).
    pub static ENDED: AtomicBool = AtomicBool::new(false);

    pub struct Raw(libc::termios);

    extern "C" fn on_end(_: libc::c_int) {
        ENDED.store(true, Ordering::SeqCst);
    }

    pub fn raw() -> Option<Raw> {
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let old = t;
            libc::cfmakeraw(&mut t);
            if libc::tcsetattr(0, libc::TCSANOW, &t) != 0 {
                return None;
            }
            for s in [libc::SIGTERM, libc::SIGHUP] {
                libc::signal(s, on_end as extern "C" fn(libc::c_int) as libc::sighandler_t);
            }
            Some(Raw(old))
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
        }
    }

    pub fn size() -> Option<(usize, usize)> {
        unsafe {
            let mut ws: libc::winsize = std::mem::zeroed();
            (libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0).then(|| (ws.ws_col as usize, ws.ws_row as usize))
        }
    }

    pub fn setup() {}
}

#[cfg(windows)]
mod term {
    use std::ffi::c_void;
    use std::sync::atomic::AtomicBool;
    pub static ENDED: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n: u32) -> *mut c_void;
        fn GetConsoleMode(h: *mut c_void, m: *mut u32) -> i32;
        fn SetConsoleMode(h: *mut c_void, m: u32) -> i32;
        fn SetConsoleOutputCP(cp: u32) -> i32;
        fn SetConsoleCP(cp: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: *mut c_void, i: *mut [i16; 11]) -> i32;
    }
    const IN: u32 = -10i32 as u32;
    const OUT: u32 = -11i32 as u32;
    const ERR: u32 = -12i32 as u32;

    pub struct Raw(u32);

    pub fn raw() -> Option<Raw> {
        unsafe {
            let h = GetStdHandle(IN);
            let mut m = 0u32;
            if GetConsoleMode(h, &mut m) == 0 {
                return None;
            }
            // no line input, echo or Ctrl+C handling; arrow keys as escape codes
            (SetConsoleMode(h, m & !0x7 | 0x200) != 0).then_some(Raw(m))
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            unsafe { SetConsoleMode(GetStdHandle(IN), self.0) };
        }
    }

    pub fn size() -> Option<(usize, usize)> {
        // CONSOLE_SCREEN_BUFFER_INFO: size, cursor, colours, window (left, top, right, bottom), largest
        let mut i = [0i16; 11];
        let ok = unsafe { GetConsoleScreenBufferInfo(GetStdHandle(OUT), &mut i) } != 0;
        ok.then(|| ((i[7] - i[5] + 1).max(1) as usize, (i[8] - i[6] + 1).max(1) as usize))
    }

    /// UTF-8 text and colours in the console window.
    pub fn setup() {
        unsafe {
            SetConsoleOutputCP(65001);
            SetConsoleCP(65001);
            for n in [OUT, ERR] {
                let h = GetStdHandle(n);
                let mut m = 0u32;
                if GetConsoleMode(h, &mut m) != 0 {
                    SetConsoleMode(h, m | 0x4); // ENABLE_VIRTUAL_TERMINAL_PROCESSING
                }
            }
        }
    }
}

/// The terminal's width, for the one live status line.
fn term_width() -> usize {
    term::size().map(|s| s.0).unwrap_or(80)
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

// ---------------------------------------------------------------- the screen

/// What the keyboard acts on.
#[derive(Clone, PartialEq, Debug)]
enum Focus {
    Link,
    /// a playlist, by id
    List(String),
    /// a setting, by its place in `options`
    Set(usize),
    Path,
}

/// A setting: its choices and what each one saves.
struct Choice {
    label: &'static str,
    hint: &'static str,
    key: &'static str,
    opts: Vec<(&'static str, Value)>,
    cur: usize,
}

fn options(s: &Settings) -> Vec<Choice> {
    let naming = if s.naming.is_empty() { "t" } else { &s.naming };
    let row = |label, hint, key, mut opts: Vec<(&'static str, Value)>, now: Value| {
        let cur = opts.iter().position(|o| o.1 == now).unwrap_or_else(|| {
            opts.push(("custom", now)); // made in the app's settings
            opts.len() - 1
        });
        Choice { label, hint, key, opts, cur }
    };
    vec![
        row("quality", "sound of new songs", "quality", vec![("best", json!("")), ("192k", json!("192")), ("128k", json!("128"))], json!(s.quality)),
        row("explicit", "explicit versions, when a song has one", "clean", vec![("yes", json!(false)), ("no", json!(true))], json!(s.clean)),
        row("removed", "songs you take off a playlist", "keepRemoved", vec![("delete", json!(false)), ("keep", json!(true))], json!(s.keep_removed)),
        row("file names", "", "naming", vec![("title", json!("t")), ("artist - title", json!("ar - t")), ("01 title", json!("n t"))], json!(naming)),
    ]
}

struct Screen {
    link: Link,
    ps: Vec<Playlist>,
    set: Settings,
    input: String,
    path: String,
    focus: Focus,
    /// letters typed on a setting, to pick a choice
    typed: String,
    /// the last message and its colour, until the next key
    said: (String, &'static str),
    /// the playlist that del was pressed on once
    confirm: Option<String>,
    /// the playlist being added, until it has been read
    adding: Option<String>,
    syncing: bool,
    pasting: bool,
    quit: bool,
}

impl Screen {
    fn new(link: Link) -> Screen {
        Screen {
            link,
            ps: Vec::new(),
            set: Settings::default(),
            input: String::new(),
            path: tilde(&default_root()),
            focus: Focus::Link,
            typed: String::new(),
            said: (String::new(), DIM),
            confirm: None,
            adding: None,
            syncing: false,
            pasting: false,
            quit: false,
        }
    }

    fn say(&mut self, s: &str, col: &'static str) {
        self.said = (s.to_string(), col);
    }

    /// Everything Tab stops at, from top to bottom.
    fn stops(&self) -> Vec<Focus> {
        let mut v = vec![Focus::Link];
        v.extend(self.ps.iter().map(|p| Focus::List(p.id.clone())));
        v.extend((0..options(&self.set).len()).map(Focus::Set));
        v.push(Focus::Path);
        v
    }

    fn go(&mut self, by: isize) {
        let v = self.stops();
        let i = v.iter().position(|f| *f == self.focus).unwrap_or(0) as isize;
        self.focus = v[(i + by).rem_euclid(v.len() as isize) as usize].clone();
        self.typed.clear();
    }

    /// Sends something to mp3mkr; what went wrong ends up in the status line.
    fn post(&mut self, path: &str, body: Value) -> Option<Value> {
        let r = self.link.post(path, body);
        if let Ok(s) = self.link.state() {
            live().snap = s;
        }
        self.update();
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.say(&e, RED);
                None
            }
        }
    }

    /// Takes over the newest state.
    fn update(&mut self) {
        let snap = live().snap.clone();
        self.ps = snap_playlists(&snap);
        self.set = snap_settings(&snap);
        if !self.stops().contains(&self.focus) {
            self.focus = Focus::Link;
        }
        if let Some(id) = self.adding.clone() {
            match self.ps.iter().find(|p| p.id == id).cloned() {
                None => self.adding = None,
                Some(p) if !p.error.is_empty() => {
                    self.adding = None;
                    self.post("/api/remove", json!({"id": id, "deleteFiles": false}));
                    self.say(&p.error, RED);
                }
                Some(p) if p.state.is_empty() && p.name != "Loading…" => {
                    self.adding = None;
                    self.input.clear();
                    self.post("/api/sync", json!({"id": id}));
                }
                _ => {}
            }
        }
        let syncing = self.ps.iter().any(|p| p.state == "syncing");
        if self.syncing && !syncing {
            let failed: usize = self.ps.iter().map(|p| p.failed.as_ref().map_or(0, |f| f.len())).sum();
            if let Some(p) = self.ps.iter().find(|p| !p.error.is_empty()) {
                let e = format!("{}: {}", p.name, p.error);
                self.say(&e, RED);
            } else if failed > 0 {
                self.say(&format!("{} failed, enter tries again", songs_word(failed as i64)), RED);
            } else {
                self.say("all songs are up to date", GREEN);
            }
        }
        self.syncing = syncing;
    }

    /// The line under the settings.
    fn status(&self) -> (String, &'static str) {
        if !self.said.0.is_empty() {
            return self.said.clone();
        }
        if self.adding.is_some() {
            return ("reading the playlist".into(), DIM);
        }
        if let Some(p) = self.ps.iter().find(|p| p.state == "syncing" && p.todo > 0).or_else(|| self.ps.iter().find(|p| p.state == "syncing")) {
            let mut s = if p.phase.is_empty() { "syncing".to_string() } else { p.phase.to_lowercase() };
            if p.todo > 0 {
                s += &format!(" {}/{}", p.done, p.todo);
            }
            if p.speed > 0.0 {
                s += &format!(" · {}", fmt_speed(p.speed));
            }
            if p.eta > 0 {
                s += &format!(" · {} left", fmt_left(p.eta));
            }
            return (s, DIM);
        }
        match &self.focus {
            Focus::Link if self.ps.is_empty() => ("apple music, spotify or youtube music".into(), DIM),
            Focus::Link => (String::new(), DIM),
            Focus::Set(i) => (options(&self.set)[*i].hint.into(), DIM),
            Focus::Path => ("where new playlists are saved".into(), DIM),
            Focus::List(id) => match self.ps.iter().find(|p| p.id == *id) {
                Some(p) if !p.error.is_empty() => (p.error.clone(), RED),
                Some(p) => match p.failed.as_ref().and_then(|f| f.first()) {
                    Some(f) => (f.clone(), RED),
                    None => (tilde(&p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()), DIM),
                },
                None => (String::new(), DIM),
            },
        }
    }

    fn help(&self) -> String {
        let what = match self.focus {
            Focus::Link if self.input.is_empty() && !self.ps.is_empty() => "enter syncs all",
            Focus::Link => "enter downloads",
            Focus::List(_) => "enter syncs · del removes",
            Focus::Set(_) => "← → changes",
            Focus::Path => "type a folder",
        };
        format!("{what} · tab moves · ctrl-c quits")
    }

    /// The whole screen as text with its colours, for a window of this size.
    fn draw(&self, cols: usize, rows: usize) -> String {
        let c = |code: &str, s: &str| format!("\x1b[{code}m{s}\x1b[0m");
        let center = |s: &str, code: &str| {
            let s = fit(s, cols.saturating_sub(2));
            format!("{}{}", " ".repeat((cols - width(&s).min(cols)) / 2), c(code, &s))
        };
        let w = cols.saturating_sub(4).clamp(24, 60);
        let ind = " ".repeat(cols.saturating_sub(w) / 2);
        let inner = w - 4;
        let mut lines = vec![center("mp3mkr", BOLD), String::new()];

        // the link
        let text = tail(&self.input, inner - 1);
        let shown = if text.is_empty() { fit("paste a playlist link", inner) } else { text.clone() };
        let pad = " ".repeat(inner - width(&shown));
        lines.push(format!("{ind}╭{}╮", "─".repeat(w - 2)));
        let link_line = lines.len();
        lines.push(format!("{ind}│ {}{pad} │", if text.is_empty() { c(DIM, &shown) } else { shown }));
        lines.push(format!("{ind}╰{}╯", "─".repeat(w - 2)));
        lines.push(String::new());

        // the playlists: as many as fit, around the chosen one
        let opts = options(&self.set);
        let room = rows.saturating_sub(lines.len() + opts.len() + 8).max(1);
        let at = self.ps.iter().position(|p| self.focus == Focus::List(p.id.clone())).unwrap_or(0);
        let nw = (w / 2 - 2).min(28);
        for p in self.ps.iter().skip((at + 1).saturating_sub(room)).take(room) {
            let name = fit(if p.name == "Loading…" { "new playlist" } else { &p.name }, nw);
            let gap = " ".repeat(nw - width(&name));
            let (s, col) = status(p, "…");
            let s = s.split_once(' ').map(|x| x.1.to_lowercase()).unwrap_or(s);
            let count = if p.total > 0 { songs_word(p.total) } else { String::new() };
            let on = self.focus == Focus::List(p.id.clone());
            lines.push(format!(
                "{ind} {}{gap} {} {}",
                c(if on { REV } else { "" }, &format!(" {name} ")),
                c(DIM, &format!("{count:<10}")),
                c(if col == RED { RED } else { DIM }, &fit(&s, (w + 1).saturating_sub(nw + 15)))
            ));
        }
        if !self.ps.is_empty() {
            lines.push(String::new());
        }

        // the settings
        let label = |l: &str, on: bool| c(if on { BOLD } else { DIM }, &format!("{l:<12}"));
        for (i, o) in opts.iter().enumerate() {
            let mut line = format!("{ind}  {}", label(o.label, self.focus == Focus::Set(i)));
            let mut x = ind.len() + 14;
            for (j, (name, _)) in o.opts.iter().enumerate() {
                if x + name.len() + 2 > cols {
                    break;
                }
                line += &c(if j == o.cur { REV } else { DIM }, &format!(" {name} "));
                line.push(' ');
                x += name.len() + 3;
            }
            lines.push(line);
        }
        lines.push(String::new());
        let path = tail(&self.path, cols.saturating_sub(ind.len() + 17));
        let path_line = lines.len();
        lines.push(format!("{ind}  {} {path}", label("path", self.focus == Focus::Path)));
        lines.push(String::new());

        let (s, col) = self.status();
        lines.push(center(&s, col));
        lines.push(String::new());
        lines.push(center(&self.help(), DIM));

        let top = rows.saturating_sub(lines.len()) / 2;
        let mut out = String::from("\x1b[?25l");
        for y in 0..rows {
            let line = y.checked_sub(top).and_then(|i| lines.get(i)).map(|s| s.as_str()).unwrap_or("");
            out += &format!("\x1b[{};1H\x1b[2K{line}", y + 1);
        }
        let cursor = match self.focus {
            Focus::Link => Some((link_line, ind.len() + 3 + width(&text))),
            Focus::Path => Some((path_line, ind.len() + 16 + width(&path))),
            _ => None,
        };
        if let Some((y, x)) = cursor {
            out += &format!("\x1b[{};{x}H\x1b[?25h", y + top + 1);
        }
        out
    }

    /// The text the keyboard edits right now, if any.
    fn field(&mut self) -> Option<&mut String> {
        match self.focus {
            Focus::Link => Some(&mut self.input),
            Focus::Path => Some(&mut self.path),
            _ => None,
        }
    }

    fn set_choice(&mut self, i: usize, j: usize) {
        let o = options(&self.set).remove(i);
        if j != o.cur {
            self.post("/api/settings", json!({o.key: o.opts[j].1}));
        }
    }

    fn step(&mut self, by: isize) {
        if let Focus::Set(i) = self.focus {
            let o = &options(&self.set)[i];
            self.set_choice(i, (o.cur as isize + by).rem_euclid(o.opts.len() as isize) as usize);
        }
    }

    fn type_char(&mut self, ch: char) {
        if self.pasting {
            self.focus = Focus::Link;
        }
        if let Some(f) = self.field() {
            f.push(ch);
        } else if let Focus::Set(i) = self.focus {
            // "192" or "keep" picks that choice
            let opts = options(&self.set).remove(i).opts;
            let ch = ch.to_lowercase().to_string();
            for t in [format!("{}{ch}", self.typed), ch] {
                if let Some(j) = opts.iter().position(|o| o.0.starts_with(&t)) {
                    self.typed = t;
                    self.set_choice(i, j);
                    return;
                }
            }
        }
    }

    fn enter(&mut self) {
        match self.focus.clone() {
            Focus::List(id) => {
                self.post("/api/sync", json!({"id": id}));
            }
            Focus::Set(_) => {}
            Focus::Path => self.focus = Focus::Link,
            Focus::Link if self.adding.is_some() => {}
            Focus::Link if self.input.trim().is_empty() => {
                if self.ps.is_empty() {
                    self.say("paste a link first", DIM);
                } else {
                    self.post("/api/sync", json!({}));
                }
            }
            Focus::Link => {
                let url = self.input.trim().to_string();
                if sources::detect_service(&url).is_empty() {
                    self.say("that is not an apple music, spotify or youtube music playlist", RED);
                } else if self.path.trim().is_empty() {
                    self.say("type a folder first", RED);
                    self.focus = Focus::Path;
                } else {
                    let root = abs(Path::new(&untilde(&self.path))).to_string_lossy().into_owned();
                    if let Some(v) = self.post("/api/add", json!({"url": url, "root": root, "flat": false})) {
                        self.adding = Some(sources::s(&v["id"]));
                    }
                }
            }
        }
    }

    /// Del on a playlist: the first time asks, the second time removes it.
    fn remove(&mut self, confirmed: Option<String>) {
        let Focus::List(id) = self.focus.clone() else { return };
        if confirmed.as_ref() != Some(&id) {
            self.say("press del again to remove it, its songs stay", "");
            self.confirm = Some(id);
        } else {
            let at = self.ps.iter().position(|p| p.id == id).unwrap_or(0);
            if self.post("/api/remove", json!({"id": id, "deleteFiles": false})).is_some() {
                self.say("removed, its songs are still in the folder", DIM);
                if let Some(p) = self.ps.get(at.min(self.ps.len().saturating_sub(1))) {
                    self.focus = Focus::List(p.id.clone());
                }
            }
        }
    }

    /// Handles what was typed. Returns the bytes of a character that is not complete yet.
    fn keys(&mut self, b: &[u8]) -> Vec<u8> {
        self.said.0.clear();
        let mut confirmed = self.confirm.take();
        let mut i = 0;
        while i < b.len() && !self.quit {
            match b[i] {
                0x1b if b.get(i + 1) == Some(&b'[') => {
                    let Some(n) = b[i + 2..].iter().position(|c| (0x40..=0x7e).contains(c)) else { return b[i..].to_vec() };
                    let (params, end) = (&b[i + 2..i + 2 + n], b[i + 2 + n]);
                    match (params, end) {
                        (b"200", b'~') => self.pasting = true,
                        (b"201", b'~') => self.pasting = false,
                        (b"3", b'~') => self.remove(confirmed.take()),
                        (_, b'A' | b'Z') => self.go(-1),
                        (_, b'B') => self.go(1),
                        (_, b'C') => self.step(1),
                        (_, b'D') => self.step(-1),
                        _ => {}
                    }
                    i += n + 3;
                    continue;
                }
                0x1b if i + 1 == b.len() => {
                    if self.input.is_empty() {
                        self.quit = true;
                    } else {
                        self.input.clear();
                    }
                }
                0x1b => i += 1, // Alt and a key
                0x03 => self.quit = true,
                b'\t' if !self.pasting => self.go(1),
                b'\r' | b'\n' if !self.pasting => self.enter(),
                0x15 => {
                    if let Some(f) = self.field() {
                        f.clear();
                    }
                }
                0x17 => {
                    if let Some(f) = self.field() {
                        let t = f.trim_end_matches([' ', '/', '\\']);
                        f.truncate(t.rfind([' ', '/', '\\']).map_or(0, |i| i + 1));
                    }
                }
                0x7f | 0x08 => match self.field() {
                    Some(f) => {
                        f.pop();
                    }
                    None => self.remove(confirmed.take()),
                },
                c if c < 0x20 => {}
                c => {
                    let n = match c {
                        0xf0.. => 4,
                        0xe0.. => 3,
                        0xc0.. => 2,
                        _ => 1,
                    };
                    let Some(ch) = b.get(i..i + n) else { return b[i..].to_vec() };
                    if let Some(ch) = std::str::from_utf8(ch).ok().and_then(|s| s.chars().next()) {
                        self.type_char(ch);
                        i += n - 1;
                    }
                }
            }
            i += 1;
        }
        Vec::new()
    }
}

/// The end of a text that fits into a width.
fn tail(s: &str, w: usize) -> String {
    let mut n = 0;
    let keep = s.chars().rev().take_while(|c| {
        n += c.width().unwrap_or(0);
        n <= w
    });
    let keep: Vec<char> = keep.collect();
    keep.into_iter().rev().collect()
}

/// The terminal version: one screen for the link, the playlists and the settings.
fn screen(link: &Link) -> i32 {
    let Some(raw) = term::raw() else {
        eprintln!("This terminal cannot show the screen: use a command, see {} help", exe_name());
        return 2;
    };
    outp!("\x1b[?1049h\x1b[?2004h");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = std::io::stdin().read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });
    let mut s = Screen::new(link.clone());
    // fresh states: a quick look for changes, nothing is downloaded
    s.post("/api/check", json!({}));
    let (mut gen, mut last, mut rest) = (0, String::new(), Vec::new());
    let mut alive = true;
    while !s.quit && alive && !quitting() && !term::ENDED.load(Ordering::SeqCst) {
        let now = {
            let l = live();
            alive = l.alive;
            l.gen
        };
        if now != gen {
            gen = now;
            s.update();
        }
        let (cols, rows) = term::size().unwrap_or((80, 24));
        let frame = s.draw(cols, rows);
        if frame != last {
            outp!("{frame}");
            let _ = std::io::stdout().flush();
            last = frame;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(b) => {
                rest.extend(b);
                rest = s.keys(&rest);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
    }
    outp!("\x1b[?2004l\x1b[?25h\x1b[?1049l");
    let _ = std::io::stdout().flush();
    drop(raw);
    if !alive {
        eprintln!("mp3mkr has stopped");
        return 1;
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
    fn screen_keys() {
        let mut s = Screen::new(Link { remote: None });
        // a pasted link does not start by itself, even with a line end
        assert!(s.keys(b"\x1b[200~https://x.y/a b\n\x1b[201~").is_empty());
        assert_eq!((s.input.as_str(), s.pasting), ("https://x.y/a b", false));
        s.keys(b"\x17");
        assert_eq!(s.input, "https://x.y/a ");
        // a character that arrives in two parts
        let rest = s.keys(b"\x15\xc3");
        assert_eq!(rest, [0xc3]);
        s.keys(&[rest, vec![0xa9]].concat());
        assert_eq!(s.input, "é");
        s.keys(b"\x1b[Z");
        assert_eq!(s.focus, Focus::Path);
        s.keys(b"\t\t");
        assert_eq!(s.focus, Focus::Set(0));
        s.keys(b"\x1b");
        assert!(s.input.is_empty() && !s.quit);
        s.keys(b"\x1b");
        assert!(s.quit);
    }

    #[test]
    fn screen_fits_any_window() {
        let mut s = Screen::new(Link { remote: None });
        s.input = "日本語".repeat(40);
        s.ps = vec![Playlist { name: "A very long playlist name that goes on and on".into(), total: 12345, ..Default::default() }; 50];
        for (cols, rows) in [(1, 1), (20, 5), (46, 16), (80, 24), (200, 60)] {
            assert_eq!(s.draw(cols, rows).matches("\x1b[2K").count(), rows);
        }
    }

    #[test]
    fn events_parse() {
        read_events(std::io::Cursor::new(b"event: log\ndata: {\"t\":\"10:00:00\",\"msg\":\"hi\"}\n\n: ping\n\n".to_vec()));
        assert!(live().logs.iter().any(|(t, m)| t == "10:00:00" && m == "hi"));
    }
}
