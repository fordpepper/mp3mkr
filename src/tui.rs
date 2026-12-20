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
        let s = cur();
        if cmd.is_empty() && s.background && s.has_schedule() {
            go_on_checking(o.port);
        }
    }
    code
}

/// Leaves a copy without a screen running, for "when closed: keep checking".
fn go_on_checking(port: u16) {
    std::thread::sleep(Duration::from_millis(300)); // the port is free again
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = std::process::Command::new(exe);
    c.args(["-background", "-port", &port.to_string()]);
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        // closing the terminal does not end it
        c.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    crate::platform::hide_window(&mut c);
    match c.spawn() {
        Ok(_) => outln!("mp3mkr keeps looking for changes. To end it: {} stop", exe_name()),
        Err(e) => eprintln!("could not keep looking for changes: {e}"),
    }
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
         {e} songs NAME            the songs of a playlist: [x] downloaded, [ ] not, [-] taken off YouTube\n  \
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
    for x in sources::arr(&v["gone"]) {
        outln!("{} {}", st.c(YELLOW, "−"), sources::s(x));
    }
    for (i, s) in song_list(&v).iter().enumerate() {
        let (mark, end) = match (s.file.is_empty(), s.why.is_empty()) {
            (false, _) => (st.c(GREEN, "[x]"), st.d(&crate::sync::mmss(s.dur))),
            (_, true) => ("[ ]".into(), String::new()),
            _ => (st.c(RED, if s.lost { "[-]" } else { "[!]" }), st.c(RED, &s.why)),
        };
        outln!("{} {mark} {} - {}  {end}", st.d(&format!("{:>3}", i + 1)), s.artist, s.title);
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

/// What the screen shows. Esc goes back to the main page.
#[derive(Clone, PartialEq, Debug)]
enum Page {
    Main,
    /// one playlist and its songs, by id
    List(String),
    Settings,
}

/// What the keyboard acts on.
#[derive(Clone, PartialEq, Debug)]
enum Focus {
    Link,
    /// a playlist on the main page, by id
    List(String),
    Acts,
    /// a setting, by its key
    Set(&'static str),
    Songs,
}

/// Something to run: its name, and what it does.
type Act = (&'static str, &'static str);

enum Kind {
    Link,
    List(Box<Playlist>),
    Acts(Vec<Act>),
    /// a setting with choices: what each one saves, and the one that counts now
    Pick(Vec<(String, Value)>, Option<usize>),
    /// a setting that is typed; the text behind it
    Text(&'static str),
    Songs,
}

struct Row {
    focus: Focus,
    label: &'static str,
    hint: String,
    kind: Kind,
    /// an empty line above it
    gap: bool,
}

/// A song on a playlist's page. `why`: the reason it failed. `lost`: taken off YouTube.
struct Song {
    title: String,
    artist: String,
    dur: i64,
    file: String,
    why: String,
    lost: bool,
}

/// The column the choices start in.
const LABEL: usize = 16;

fn pick_row(key: &'static str, label: &'static str, hint: &str, opts: &[(&str, Value)], now: Value) -> Row {
    let cur = opts.iter().position(|o| o.1 == now);
    Row { focus: Focus::Set(key), label, hint: hint.into(), kind: Kind::Pick(opts.iter().map(|o| (o.0.to_string(), o.1.clone())).collect(), cur), gap: false }
}

fn text_row(key: &'static str, label: &'static str, hint: &str, unit: &'static str) -> Row {
    Row { focus: Focus::Set(key), label, hint: hint.into(), kind: Kind::Text(unit), gap: false }
}

/// `first` when `on` is false, `second` when it is true.
fn yes_no(key: &'static str, label: &'static str, hint: &str, first: &str, second: &str, on: bool) -> Row {
    pick_row(key, label, hint, &[(first, json!(false)), (second, json!(true))], json!(on))
}

fn gap(mut r: Row) -> Row {
    r.gap = true;
    r
}

/// Everything the app can set, without what only its page needs.
fn setting_rows(s: &Settings, server: bool) -> Vec<Row> {
    let naming = crate::names::name_template(&s.naming);
    let quality = if s.quality == "320" { "" } else { &s.quality };
    let cover = if s.cover_px == 500 { 0 } else { s.cover_px };
    let mut at_once = vec![("auto".to_string(), json!(0))];
    at_once.extend((1..=8).map(|n| (n.to_string(), json!(n))));
    let mut v = vec![
        text_row("everyMin", "check every", "minutes between looking for changes, 0 is off", "min"),
        text_row("dailyAt", "check at", "a time of day to look for changes, like 07:30, 0 is off", ""),
        yes_no("wifiOnly", "only on wi-fi", "never looks for changes over mobile data", "no", "yes", s.wifi_only),
        yes_no("autoSync", "sync changes", "downloads by itself what a check finds", "no", "yes", s.auto_sync),
        yes_no("quiet", "notify me", "tells you when a playlist changed", "yes", "no", s.quiet),
    ];
    if !server {
        v.push(yes_no("background", "when closed", "goes on looking for changes after you quit", "stop", "keep checking", s.background));
        v.push(yes_no("startAtLogin", "start at login", "looks for changes from when you log in", "no", "yes", s.start_at_login));
    }
    v.extend([
        gap(pick_row("quality", "quality", "sound of new songs", &[("best", json!("")), ("192k", json!("192")), ("128k", json!("128"))], json!(quality))),
        yes_no("clean", "explicit", "explicit versions, when a song has one", "yes", "no", s.clean),
        yes_no("keepRemoved", "removed", "songs you take off a playlist", "delete", "keep", s.keep_removed),
        pick_row("coverPx", "cover size", "pixels of the pictures in new songs", &[("500", json!(0)), ("600", json!(600)), ("1000", json!(1000))], json!(cover)),
        Row { focus: Focus::Set("workers"), label: "at once", hint: "downloads at the same time, fewer need less memory".into(), kind: Kind::Pick(at_once, Some(s.workers.clamp(0, 8) as usize)), gap: false },
        pick_row("naming", "file names", "", &[("title", json!("t")), ("artist - title", json!("ar - t")), ("01 title", json!("n t"))], json!(naming)),
        text_row("pattern", "pattern", "t title, ar artist, a album, n number, y year, g genre", ""),
    ]);
    v
}

struct Screen {
    link: Link,
    page: Page,
    ps: Vec<Playlist>,
    set: Settings,
    server: bool,
    paused: bool,
    input: String,
    path: String,
    /// new playlists go straight into the folder, not into one of their own
    flat: bool,
    focus: Focus,
    /// the chosen one of a row of things to run
    act: usize,
    /// what is typed into a setting, until it is saved
    edit: Option<String>,
    /// letters typed on a setting, to pick a choice
    typed: String,
    /// the last message and its colour, until the next key
    said: (String, &'static str),
    toast: Option<Instant>,
    /// what was asked for once and needs a second Enter
    confirm: Option<&'static str>,
    /// the playlist being added, until it has been read
    adding: Option<String>,
    syncing: bool,
    songs: Vec<Song>,
    old_sound: i64,
    /// what the songs were loaded for
    songs_for: String,
    show: &'static str,
    find: String,
    /// the chosen song
    at: usize,
    pasting: bool,
    quit: bool,
}

impl Screen {
    fn new(link: Link) -> Screen {
        Screen {
            link,
            page: Page::Main,
            ps: Vec::new(),
            set: Settings::default(),
            server: false,
            paused: false,
            input: String::new(),
            path: tilde(&default_root()),
            flat: false,
            focus: Focus::Link,
            act: 0,
            edit: None,
            typed: String::new(),
            said: (String::new(), DIM),
            toast: live().toast.as_ref().map(|t| t.1),
            confirm: None,
            adding: None,
            syncing: false,
            songs: Vec::new(),
            old_sound: 0,
            songs_for: String::new(),
            show: "all",
            find: String::new(),
            at: 0,
            pasting: false,
            quit: false,
        }
    }

    fn say(&mut self, s: &str, col: &'static str) {
        self.said = (s.to_string(), col);
    }

    /// The playlist whose page is open.
    fn open(&self) -> Option<&Playlist> {
        match &self.page {
            Page::List(id) => self.ps.iter().find(|p| p.id == *id),
            _ => None,
        }
    }

    fn pause_word(&self) -> Act {
        if self.paused {
            ("resume", "goes on with the downloads")
        } else {
            ("pause", "stops the downloads until you go on")
        }
    }

    /// The page from top to bottom.
    fn rows(&self) -> Vec<Row> {
        let acts = |v| gap(Row { focus: Focus::Acts, label: "", hint: String::new(), kind: Kind::Acts(v), gap: false });
        match &self.page {
            Page::Settings => setting_rows(&self.set, self.server),
            Page::Main => {
                let mut v = vec![Row { focus: Focus::Link, label: "", hint: String::new(), kind: Kind::Link, gap: false }];
                for (i, p) in self.ps.iter().enumerate() {
                    v.push(Row { focus: Focus::List(p.id.clone()), label: "", hint: String::new(), kind: Kind::List(Box::new(p.clone())), gap: i == 0 });
                }
                let mut a = Vec::new();
                if !self.ps.is_empty() {
                    a.push(if self.syncing { self.pause_word() } else { ("sync all", "downloads what is new in every playlist") });
                    a.push(("check downloads", "looks which songs are there and which are not"));
                }
                a.push(("settings", "when to check, quality, file names"));
                v.push(acts(a));
                v.push(gap(text_row("path", "path", "where new playlists are saved", "")));
                v.push(yes_no("flat", "own folder", "whether a new playlist gets a folder of its own", "yes", "no", self.flat));
                v
            }
            Page::List(_) => {
                let Some(p) = self.open() else { return Vec::new() };
                let mut a = vec![
                    if p.state == "syncing" { self.pause_word() } else { ("sync", "downloads what is new, removes what is gone") },
                    ("check", "looks which songs are there and which are not"),
                ];
                if self.old_sound > 0 {
                    a.push(("redo", "downloads songs from older versions again, for the better sound"));
                }
                a.extend([("open", "opens the folder"), ("remove", "stops syncing it, its songs stay"), ("delete", "stops syncing it and deletes its songs")]);
                let here = self.songs.iter().filter(|s| !s.file.is_empty()).count();
                let n = self.songs.len();
                let show = [(format!("all {n}"), json!("all")), (format!("downloaded {here}"), json!("here")), (format!("not downloaded {}", n - here), json!("missing"))];
                let cur = show.iter().position(|o| o.1 == json!(self.show));
                vec![
                    acts(a),
                    gap(text_row("folder", "folder", "enter moves its songs there", "")),
                    yes_no("ownFolder", "own folder", "a folder with its name inside that one", "yes", "no", p.dir == "."),
                    gap(Row { focus: Focus::Set("show"), label: "songs", hint: String::new(), kind: Kind::Pick(show.to_vec(), cur), gap: false }),
                    text_row("find", "search", "words from the title or the artist", ""),
                    gap(Row { focus: Focus::Songs, label: "", hint: String::new(), kind: Kind::Songs, gap: false }),
                ]
            }
        }
    }

    fn row(&self) -> Option<Row> {
        self.rows().into_iter().find(|r| r.focus == self.focus)
    }

    /// The songs that are shown.
    fn shown(&self) -> Vec<(usize, &Song)> {
        let find = self.find.to_lowercase();
        let words: Vec<&str> = find.split_whitespace().collect();
        self.songs
            .iter()
            .enumerate()
            .filter(|(_, s)| self.show == "all" || (self.show == "here") != s.file.is_empty())
            .filter(|(_, s)| {
                let t = format!("{} {}", s.title, s.artist).to_lowercase();
                words.iter().all(|w| t.contains(w))
            })
            .collect()
    }

    fn go_to(&mut self, f: Focus) {
        // a moved folder moves files: only Enter does that
        if self.focus != Focus::Set("folder") {
            self.save_text();
        }
        self.edit = None;
        self.focus = f;
        self.act = 0;
        self.typed.clear();
    }

    fn go(&mut self, by: isize) {
        let v = self.rows();
        let i = v.iter().position(|r| r.focus == self.focus).unwrap_or(0) as isize;
        if let Some(r) = v.get((i + by).rem_euclid(v.len().max(1) as isize) as usize) {
            self.go_to(r.focus.clone());
        }
    }

    fn turn_to(&mut self, page: Page) {
        let back = match &self.page {
            Page::List(id) => Focus::List(id.clone()),
            _ => Focus::Acts,
        };
        self.page = page;
        self.songs.clear();
        self.songs_for.clear();
        self.find.clear();
        self.show = "all";
        self.at = 0;
        let first = self.rows().first().map(|r| r.focus.clone());
        self.go_to(if self.page == Page::Main { back } else { first.unwrap_or(Focus::Link) });
        self.update();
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
        let (snap, toast) = {
            let l = live();
            (l.snap.clone(), l.toast.clone())
        };
        self.ps = snap_playlists(&snap);
        self.set = snap_settings(&snap);
        self.server = snap["server"] == true;
        self.paused = snap["paused"] == true;
        if let Some((m, t)) = toast {
            if self.toast != Some(t) {
                self.toast = Some(t);
                self.say(&m, "");
            }
        }
        if matches!(self.page, Page::List(_)) && self.open().is_none() {
            self.page = Page::Main; // removed meanwhile
        }
        if !self.rows().iter().any(|r| r.focus == self.focus) {
            self.focus = self.rows()[0].focus.clone();
            self.edit = None;
        }
        self.load_songs();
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
                self.say(&format!("{} failed, sync tries again", songs_word(failed as i64)), RED);
            } else {
                self.say("all songs are up to date", GREEN);
            }
        }
        self.syncing = syncing;
    }

    /// Reads the open playlist's songs again when something about them changed.
    fn load_songs(&mut self) {
        let Some(p) = self.open() else { return };
        let done = if p.phase == "Downloading" { p.done } else { 0 };
        let key = format!("{} {} {} {} {} {} {} {done}", live().snap["lost"], p.id, p.state, p.synced, p.added, p.removed, p.failed.as_ref().map_or(0, |f| f.len()));
        if key == self.songs_for {
            return;
        }
        let Ok(v) = self.link.post("/api/tracks", json!({"id": p.id})) else { return };
        self.songs_for = key;
        self.old_sound = sources::n(&v["oldSound"]);
        self.songs = song_list(&v);
        self.at = self.at.min(self.shown().len().saturating_sub(1));
    }

    /// The line at the bottom: what happened, what is going on, or what the chosen row is for.
    fn status(&self) -> (String, &'static str) {
        if !self.said.0.is_empty() {
            return self.said.clone();
        }
        if self.adding.is_some() {
            return ("reading the playlist".into(), DIM);
        }
        let row = self.row();
        // things to run say what they do, also while something is going on
        if let Some(Row { kind: Kind::Acts(a), .. }) = &row {
            if let Some(a) = a.get(self.act).filter(|a| self.act > 0 || !self.syncing || a.0 == "settings") {
                return (a.1.into(), DIM);
            }
        }
        if let (Focus::Songs, Some((_, s))) = (&self.focus, self.shown().get(self.at)) {
            return match (s.why.is_empty(), s.file.is_empty()) {
                (false, _) => (s.why.to_lowercase(), RED),
                (_, true) => ("not downloaded yet".into(), DIM),
                _ => (s.file.clone(), DIM),
            };
        }
        let going = |p: &&Playlist| p.state == "syncing" && (self.page == Page::Main || self.open().map(|o| o.id == p.id).unwrap_or(false));
        if let Some(p) = self.ps.iter().filter(going).max_by_key(|p| p.todo > 0) {
            let mut s = if self.paused { "paused".to_string() } else if p.phase.is_empty() { "syncing".into() } else { p.phase.to_lowercase() };
            if p.todo > 0 {
                s += &format!(" {}/{}", p.done, p.todo);
            }
            if p.speed > 0.0 && !self.paused {
                s += &format!(" · {}", fmt_speed(p.speed));
            }
            if p.eta > 0 && !self.paused {
                s += &format!(" · {} left", fmt_left(p.eta));
            }
            return (s, DIM);
        }
        match &self.focus {
            Focus::Link if self.ps.is_empty() => ("apple music, spotify or youtube music".into(), DIM),
            Focus::List(id) => match self.ps.iter().find(|p| p.id == *id) {
                Some(p) if !p.error.is_empty() => (p.error.clone(), RED),
                Some(p) => (tilde(&p.folder().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()), DIM),
                None => (String::new(), DIM),
            },
            _ => (row.map(|r| r.hint).unwrap_or_default(), DIM),
        }
    }

    fn help(&self) -> String {
        let what = match self.row().map(|r| r.kind) {
            Some(Kind::Link) if self.input.is_empty() && !self.ps.is_empty() => "enter syncs all",
            Some(Kind::Link) => "enter downloads",
            Some(Kind::List(_)) => "enter opens",
            Some(Kind::Acts(_)) => "← → picks · enter runs",
            Some(Kind::Pick(..)) => "← → changes",
            Some(Kind::Text(_)) if self.focus == Focus::Set("folder") => "type a folder",
            Some(Kind::Text(_)) => "type to change",
            _ => "↑ ↓ moves",
        };
        let end = if self.page == Page::Main { "ctrl-c quits" } else { "esc goes back" };
        format!("{what} · tab moves · {end}")
    }

    /// The text of a typed setting as it is saved.
    fn saved(&self, key: &str) -> String {
        match key {
            "everyMin" if self.set.every_min == 0 => "off".into(),
            "everyMin" => self.set.every_min.to_string(),
            "dailyAt" if self.set.daily_at.is_empty() => "off".into(),
            "dailyAt" => self.set.daily_at.clone(),
            "pattern" => crate::names::name_template(&self.set.naming),
            "folder" => self.open().map(|p| tilde(&p.root)).unwrap_or_default(),
            "path" => self.path.clone(),
            "find" => self.find.clone(),
            _ => String::new(),
        }
    }

    /// The whole screen as text with its colours, for a window of this size.
    fn draw(&self, cols: usize, rows: usize) -> String {
        let c = |code: &str, s: &str| format!("\x1b[{code}m{s}\x1b[0m");
        let center = |s: &str, code: &str| {
            let s = fit(s, cols.saturating_sub(2));
            format!("{}{}", " ".repeat((cols - width(&s).min(cols)) / 2), c(code, &s))
        };
        let w = cols.saturating_sub(4).clamp(24, 60);
        let left = cols.saturating_sub(w) / 2;
        let ind = " ".repeat(left);
        let choose = |s: &str, on: bool| c(if on { REV } else { DIM }, &format!(" {s} "));
        let mut lines = match (&self.page, self.open()) {
            (Page::List(_), Some(p)) => {
                let here = self.songs.iter().filter(|s| !s.file.is_empty()).count();
                let (s, col) = status(p, "…");
                let s = if p.error.is_empty() { s.split_once(' ').map_or(String::new(), |x| x.1.to_lowercase()) } else { p.error.clone() };
                vec![center(&p.name, BOLD), center(&format!("{here} of {} downloaded · {s} · checked {}", self.songs.len(), ago(p)), if col == RED { RED } else { DIM })]
            }
            (Page::Settings, _) => vec![center("settings", BOLD), String::new()],
            _ => vec![center("mp3mkr", BOLD), String::new()],
        };
        let mut cursor = None; // line and column
        let mut now = 0; // the line of the chosen row
        for r in self.rows() {
            let on = r.focus == self.focus;
            if r.gap {
                lines.push(String::new());
            }
            if on {
                now = lines.len();
            }
            let label = c(if on { BOLD } else { DIM }, &format!("{:<LABEL$}", r.label));
            match r.kind {
                Kind::Link => {
                    let inner = w - 4;
                    let text = tail(&self.input, inner - 1);
                    let shown = if text.is_empty() { fit("paste a playlist link", inner) } else { text.clone() };
                    let pad = " ".repeat(inner - width(&shown));
                    lines.push(format!("{ind}╭{}╮", "─".repeat(w - 2)));
                    if on {
                        cursor = Some((lines.len(), left + 3 + width(&text)));
                    }
                    lines.push(format!("{ind}│ {}{pad} │", if text.is_empty() { c(DIM, &shown) } else { shown }));
                    lines.push(format!("{ind}╰{}╯", "─".repeat(w - 2)));
                }
                Kind::List(p) => {
                    let nw = (w / 2 - 2).min(28);
                    let name = fit(if p.name == "Loading…" { "new playlist" } else { &p.name }, nw);
                    let pad = " ".repeat(nw - width(&name));
                    let (s, col) = status(&p, "…");
                    let s = s.split_once(' ').map(|x| x.1.to_lowercase()).unwrap_or(s);
                    let count = if p.total > 0 { songs_word(p.total) } else { String::new() };
                    lines.push(format!(
                        "{ind} {}{pad} {} {}",
                        c(if on { REV } else { "" }, &format!(" {name} ")),
                        c(DIM, &format!("{count:<10}")),
                        c(if col == RED { RED } else { DIM }, &fit(&s, (w + 1).saturating_sub(nw + 15)))
                    ));
                }
                Kind::Acts(a) => {
                    let mut line = format!("{ind} ");
                    let mut x = left + 1;
                    for (i, (name, _)) in a.iter().enumerate() {
                        if x + name.len() + 2 > cols {
                            break;
                        }
                        line += &choose(name, on && i == self.act);
                        line.push(' ');
                        x += name.len() + 3;
                    }
                    lines.push(line);
                }
                Kind::Pick(opts, cur) => {
                    let mut line = format!("{ind}  {label}");
                    let mut x = left + 2 + LABEL;
                    for (j, (name, _)) in opts.iter().enumerate() {
                        if x + name.len() + 2 > cols {
                            break;
                        }
                        line += &choose(name, Some(j) == cur);
                        x += name.len() + 2;
                        // numbers stand closer together, so all of them fit
                        if opts.len() < 6 {
                            line.push(' ');
                            x += 1;
                        }
                    }
                    lines.push(line);
                }
                Kind::Text(unit) => {
                    let Focus::Set(key) = r.focus else { continue };
                    let text = match &self.edit {
                        Some(e) if on => e.clone(),
                        _ => self.saved(key),
                    };
                    let text = tail(&text, cols.saturating_sub(left + LABEL + 5));
                    if on {
                        cursor = Some((lines.len(), left + LABEL + 4 + width(&text)));
                    }
                    let unit = if text.parse::<i64>().is_ok() { unit } else { "" };
                    lines.push(format!("{ind}  {label} {text} {}", c(DIM, unit)));
                }
                Kind::Songs => {
                    let all = self.shown();
                    let room = rows.saturating_sub(lines.len() + 4).max(3);
                    let from = (self.at + 1).saturating_sub(room / 2 + 1).min(all.len().saturating_sub(room));
                    let tw = (w - 18) * 3 / 5;
                    let aw = w - 18 - tw;
                    if all.is_empty() {
                        lines.push(format!("{ind}  {}", c(DIM, if self.songs.is_empty() { "no songs yet" } else { "no such songs" })));
                    }
                    for (k, (i, s)) in all.iter().enumerate().skip(from).take(room) {
                        let cell = |t: &str, w: usize| {
                            let t = fit(t, w);
                            let pad = " ".repeat(w - width(&t));
                            t + &pad
                        };
                        let mark = if !s.file.is_empty() { "[x]" } else if s.lost { "[-]" } else if s.why.is_empty() { "[ ]" } else { "[!]" };
                        if on && k == self.at {
                            now = lines.len();
                        }
                        let time = if s.dur > 0 { crate::sync::mmss(s.dur) } else { String::new() };
                        lines.push(format!(
                            "{ind}{} {} {} {} {}",
                            c(DIM, &format!("{:>4}", i + 1)),
                            c(if s.why.is_empty() { "" } else { RED }, mark),
                            c(if on && k == self.at { REV } else if s.file.is_empty() { DIM } else { "" }, &cell(&s.title, tw)),
                            c(DIM, &cell(&s.artist, aw)),
                            c(DIM, &format!("{time:>5}"))
                        ));
                    }
                }
            }
        }

        let (s, col) = self.status();
        let foot = [String::new(), center(&s, col), String::new(), center(&self.help(), DIM)];
        // a page that is too long moves with the chosen row; the last lines stay
        let room = rows.saturating_sub(foot.len());
        let skip = (now + 1).saturating_sub(room / 2).min(lines.len().saturating_sub(room));
        let shown: Vec<&String> = lines.iter().skip(skip).take(room).chain(&foot).collect();
        let top = rows.saturating_sub(shown.len()) / 2;
        let mut out = String::from("\x1b[?25l");
        for y in 0..rows {
            let line = y.checked_sub(top).and_then(|i| shown.get(i)).map(|s| s.as_str()).unwrap_or("");
            out += &format!("\x1b[{};1H\x1b[2K{line}", y + 1);
        }
        if let Some((y, x)) = cursor.filter(|(y, _)| (skip..skip + room).contains(y)) {
            out += &format!("\x1b[{};{x}H\x1b[?25h", y - skip + top + 1);
        }
        out
    }

    /// The text the keyboard edits right now, if any.
    fn field(&mut self) -> Option<&mut String> {
        match self.focus {
            Focus::Link => Some(&mut self.input),
            Focus::Set("path") => Some(&mut self.path),
            Focus::Set("find") => {
                self.at = 0;
                Some(&mut self.find)
            }
            Focus::Set(key @ ("everyMin" | "dailyAt" | "pattern" | "folder")) => {
                let saved = self.saved(key);
                let e = self.edit.get_or_insert(saved);
                if e == "off" {
                    e.clear(); // typing a time replaces it
                }
                Some(e)
            }
            _ => None,
        }
    }

    /// Saves what was typed into the chosen setting.
    fn save_text(&mut self) {
        let (Focus::Set(key), Some(t)) = (self.focus.clone(), self.edit.take()) else { return };
        let t = t.trim().to_string();
        if t == self.saved(key) {
            return;
        }
        let off = matches!(t.as_str(), "" | "0" | "off");
        match key {
            "everyMin" => match t.parse::<i64>() {
                _ if off => {
                    self.post("/api/settings", json!({"everyMin": 0}));
                }
                Ok(n) => {
                    self.post("/api/settings", json!({"everyMin": n}));
                }
                Err(_) => self.say("type the minutes as a number, like 30", RED),
            },
            "dailyAt" => {
                let t = if off { String::new() } else if t.len() == 4 && t.contains(':') { format!("0{t}") } else { t };
                self.post("/api/settings", json!({"dailyAt": t}));
            }
            "pattern" => {
                self.post("/api/settings", json!({"naming": t}));
            }
            "folder" => self.move_to(&t, None),
            _ => {}
        }
    }

    /// Moves the open playlist to another folder, or in or out of a folder of its own.
    fn move_to(&mut self, root: &str, flat: Option<bool>) {
        let Some(p) = self.open().cloned() else { return };
        let root = abs(Path::new(&untilde(root))).to_string_lossy().into_owned();
        self.post("/api/move", json!({"id": p.id, "root": root, "flat": flat.unwrap_or(p.dir == ".")}));
    }

    fn set_choice(&mut self, j: usize) {
        let (Focus::Set(key), Some(Row { kind: Kind::Pick(mut opts, cur), .. })) = (self.focus.clone(), self.row()) else { return };
        if Some(j) == cur || j >= opts.len() {
            return;
        }
        let val = opts.swap_remove(j).1;
        match key {
            "flat" => self.flat = val == true,
            "show" => {
                self.show = ["all", "here", "missing"][j];
                self.at = 0;
            }
            "ownFolder" => {
                let root = self.saved("folder");
                self.move_to(&root, Some(val == true));
            }
            _ => {
                self.post("/api/settings", json!({key: val}));
            }
        }
    }

    fn step(&mut self, by: isize) {
        let next = |cur: usize, n: usize| (cur as isize + by).rem_euclid(n as isize) as usize;
        match self.row().map(|r| r.kind) {
            Some(Kind::Acts(a)) => self.act = next(self.act.min(a.len() - 1), a.len()),
            Some(Kind::Pick(o, cur)) => self.set_choice(cur.map_or(0, |c| next(c, o.len()))),
            _ => {}
        }
    }

    /// ↑ and ↓: from row to row, and inside the songs from song to song.
    fn up_down(&mut self, by: isize) {
        let at = self.at as isize + by;
        let n = self.shown().len() as isize;
        if self.focus == Focus::Songs && (by.abs() > 1 || (0..n).contains(&at)) {
            self.at = at.clamp(0, (n - 1).max(0)) as usize;
        } else if self.focus != Focus::Songs || by < 0 {
            self.go(by.signum());
        }
    }

    fn type_char(&mut self, ch: char) {
        if let Some(f) = self.field() {
            f.push(ch);
        } else if let Some(Row { kind: Kind::Pick(opts, _), .. }) = self.row() {
            // "192" or "keep" picks that choice
            let ch = ch.to_lowercase().to_string();
            for t in [format!("{}{ch}", self.typed), ch] {
                if let Some(j) = opts.iter().position(|o| o.0.starts_with(&t)) {
                    self.typed = t;
                    self.set_choice(j);
                    return;
                }
            }
        }
    }

    fn enter(&mut self, confirmed: Option<&'static str>) {
        match self.focus.clone() {
            Focus::List(id) => self.turn_to(Page::List(id)),
            Focus::Acts => {
                if let Some(Row { kind: Kind::Acts(a), .. }) = self.row() {
                    if let Some(a) = a.get(self.act) {
                        self.run(a.0, confirmed == Some(a.0));
                    }
                }
            }
            Focus::Set("path") => self.go_to(Focus::Link),
            Focus::Set("find") => self.go(1),
            Focus::Set(_) => self.save_text(),
            Focus::Songs => {}
            Focus::Link if self.adding.is_some() => {}
            Focus::Link if self.input.trim().is_empty() => {
                if self.ps.is_empty() {
                    self.say("paste a link first", DIM);
                } else {
                    self.run("sync all", false);
                }
            }
            Focus::Link => {
                let url = self.input.trim().to_string();
                if sources::detect_service(&url).is_empty() {
                    self.say("that is not an apple music, spotify or youtube music playlist", RED);
                } else if self.path.trim().is_empty() {
                    self.go_to(Focus::Set("path"));
                    self.say("type a folder first", RED);
                } else {
                    let root = abs(Path::new(&untilde(&self.path))).to_string_lossy().into_owned();
                    if let Some(v) = self.post("/api/add", json!({"url": url, "root": root, "flat": self.flat})) {
                        self.adding = Some(sources::s(&v["id"]));
                    }
                }
            }
        }
    }

    /// Runs one of the things in a row. Removing needs to be asked for twice.
    fn run(&mut self, what: &'static str, confirmed: bool) {
        let id = self.open().map(|p| p.id.clone()).unwrap_or_default();
        match what {
            "settings" => self.turn_to(Page::Settings),
            "pause" | "resume" => {
                self.post("/api/pause", json!({"pause": what == "pause"}));
            }
            "sync all" => {
                self.post("/api/sync", json!({}));
            }
            "sync" => {
                self.post("/api/sync", json!({"id": id}));
            }
            "check" | "check downloads" => {
                self.post("/api/check", json!({"id": id, "force": true}));
            }
            "redo" => {
                self.post("/api/renew", json!({"id": id}));
            }
            "open" => {
                self.post("/api/open", json!({"id": id}));
            }
            _ if !confirmed => {
                self.confirm = Some(what);
                self.say(if what == "delete" { "press enter again to delete it with its songs" } else { "press enter again to remove it, its songs stay" }, RED);
            }
            _ => {
                let del = what == "delete";
                if self.post("/api/remove", json!({"id": id, "deleteFiles": del})).is_some() {
                    self.say(if del { "deleted with its songs" } else { "removed, its songs are still in the folder" }, DIM);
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
                        (b"200", b'~') => {
                            self.pasting = true;
                            if self.field().is_none() {
                                if self.page != Page::Main {
                                    self.turn_to(Page::Main);
                                }
                                self.go_to(Focus::Link);
                            }
                        }
                        (b"201", b'~') => self.pasting = false,
                        (b"5", b'~') => self.page_keys(-10),
                        (b"6", b'~') => self.page_keys(10),
                        (_, b'H') => self.page_keys(isize::MIN / 2),
                        (_, b'F') => self.page_keys(isize::MAX / 2),
                        (_, b'Z') => self.go(-1),
                        (_, b'A') => self.up_down(-1),
                        (_, b'B') => self.up_down(1),
                        (_, b'C') => self.step(1),
                        (_, b'D') => self.step(-1),
                        _ => {}
                    }
                    i += n + 3;
                    continue;
                }
                0x1b if i + 1 == b.len() => {
                    if self.edit.take().is_some() {
                        // back to what was saved
                    } else if self.page != Page::Main {
                        self.turn_to(Page::Main);
                    } else if !self.input.is_empty() {
                        self.input.clear();
                    } else {
                        self.quit = true;
                    }
                }
                0x1b => i += 1, // Alt and a key
                0x03 => {
                    self.go_to(self.focus.clone()); // saves what was typed
                    self.quit = true;
                }
                b'\t' if !self.pasting => self.go(1),
                b'\r' | b'\n' if !self.pasting => self.enter(confirmed.take()),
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
                0x7f | 0x08 => {
                    if let Some(f) = self.field() {
                        f.pop();
                    }
                }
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

    /// Page up and down, Home and End: only for the songs.
    fn page_keys(&mut self, by: isize) {
        if self.focus == Focus::Songs {
            self.up_down(by);
        }
    }
}

/// How long ago a playlist was checked.
fn ago(p: &Playlist) -> String {
    let s = p.checked.since().as_secs();
    match s {
        _ if p.checked.is_zero() => "never".into(),
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

/// The songs in the answer of /api/tracks (an older mp3mkr that is running has no "all").
fn song_list(v: &Value) -> Vec<Song> {
    let list = if v["all"].is_array() { &v["all"] } else { &v["tracks"] };
    sources::arr(list)
        .iter()
        .map(|x| Song { title: sources::s(&x["title"]), artist: sources::s(&x["artist"]), dur: sources::n(&x["dur"]), file: sources::s(&x["file"]), why: sources::s(&x["why"]), lost: x["lost"] == true })
        .collect()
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
        assert_eq!(s.focus, Focus::Set("flat"));
        s.keys(b"\t\t");
        assert_eq!(s.focus, Focus::Acts);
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
        // the same for a playlist's page and the settings
        s.songs = (0..500).map(|i| Song { title: format!("Song {i}"), artist: "日本語".repeat(9), dur: 200, file: String::new(), why: String::new(), lost: false }).collect();
        for page in [Page::List(String::new()), Page::Settings] {
            s.page = page;
            s.focus = s.rows().last().unwrap().focus.clone();
            s.at = 499;
            for (cols, rows) in [(1, 1), (20, 5), (46, 16), (80, 24), (200, 60)] {
                assert_eq!(s.draw(cols, rows).matches("\x1b[2K").count(), rows);
            }
        }
    }

    #[test]
    fn events_parse() {
        read_events(std::io::Cursor::new(b"event: log\ndata: {\"t\":\"10:00:00\",\"msg\":\"hi\"}\n\n: ping\n\n".to_vec()));
        assert!(live().logs.iter().any(|(t, m)| t == "10:00:00" && m == "hi"));
    }
}
