//! mp3mkr: keeps playlists of Apple Music, Spotify, YouTube Music, Deezer, SoundCloud and TIDAL as tagged
//! MP3 files in a folder. One program with its page built in.
// the terminal build is a console program on Windows, the others open no console window
#![cfg_attr(all(windows, not(feature = "terminal")), windows_subsystem = "windows")]

#[macro_use]
pub mod state;
pub mod api;
pub mod copy;
pub mod covers;
pub mod doze;
pub mod extras;
pub mod http;
pub mod icon;
mod lost;
pub mod moves;
pub mod names;
pub mod net;
pub mod platform;
pub mod qr;
pub mod sched;
pub mod sources;
pub mod sync;
pub mod text;
pub mod tools;
pub mod tui;
pub mod update;
#[cfg(test)]
mod tests;

use state::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

pub const APP_NAME: &str = "mp3mkr";
pub const VERSION: &str = match option_env!("MP3MKR_VERSION") {
    Some(v) => v,
    None => "dev",
};
pub const DEFAULT_PORT: u16 = 47823;
/// The server runs next to the normal app, so it has its own port and data.
pub const SERVER_PORT: u16 = 47824;
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";

pub static NO_BROWSER: AtomicBool = AtomicBool::new(false);
pub static SERVER_MODE: AtomicBool = AtomicBool::new(cfg!(feature = "server"));
pub static PORT: OnceLock<u16> = OnceLock::new();
/// The terminal version runs mp3mkr itself (not only showing another one).
pub static TERMINAL: AtomicBool = AtomicBool::new(false);

pub fn terminal_host() -> bool {
    TERMINAL.load(Ordering::SeqCst)
}

pub fn server_mode() -> bool {
    SERVER_MODE.load(Ordering::SeqCst)
}
pub fn no_browser() -> bool {
    NO_BROWSER.load(Ordering::SeqCst)
}
pub fn lite_mode() -> bool {
    cfg!(feature = "lite")
}
/// Started by the Android app.
pub fn app_mode() -> bool {
    std::env::var("MP3MKR_APP").map(|v| v == "android").unwrap_or(false)
}
pub fn is_android() -> bool {
    app_mode() || cfg!(target_os = "android")
}
pub fn os_name() -> &'static str {
    if is_android() {
        return "android";
    }
    match std::env::consts::OS {
        "macos" => "darwin",
        o => o,
    }
}
pub fn port() -> u16 {
    *PORT.get().unwrap_or(&DEFAULT_PORT)
}
pub fn ui_url() -> String {
    format!("http://127.0.0.1:{}/", port())
}

struct Args {
    port: Option<u16>,
    background: bool,
    serve: bool,
    new_key: bool,
    stop: bool,
}

fn usage() -> ! {
    println!(
        "mp3mkr {VERSION}: keeps playlists as MP3 files.\n\n\
         Options:\n  -port N       port of the page (normal: {DEFAULT_PORT}, server: {SERVER_PORT})\n  \
         -no-browser   do not open the browser\n  -background   start without a window (start at login)\n  \
         -serve        share mp3mkr with every device in the local network\n  \
         -new-key      server: make a new key, so old links stop working\n  \
         -stop         server: stop the server running on this computer\n  \
         -terminal     use mp3mkr in the terminal (-terminal help shows its commands)"
    );
    std::process::exit(0)
}

fn parse_args() -> Args {
    let mut a = Args { port: None, background: false, serve: cfg!(feature = "server"), new_key: false, stop: false };
    let mut it = std::env::args().skip(1).filter(|s| !s.starts_with("-psn_")); // macOS Finder may add "-psn_…"
    while let Some(s) = it.next() {
        let s = s.trim_start_matches('-').to_string();
        let (k, v) = match s.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (s.clone(), None),
        };
        match k.as_str() {
            "port" => {
                let v = v.or_else(|| it.next()).unwrap_or_default();
                a.port = Some(v.parse().unwrap_or_else(|_| {
                    eprintln!("-port needs a number");
                    std::process::exit(2)
                }));
            }
            "no-browser" => NO_BROWSER.store(true, Ordering::SeqCst),
            "background" => a.background = true,
            "serve" => a.serve = v.map(|v| v != "false").unwrap_or(true),
            "new-key" => a.new_key = true,
            "stop" => a.stop = true,
            "h" | "help" => usage(),
            other => {
                eprintln!("unknown option -{other} (try -help)");
                std::process::exit(2)
            }
        }
    }
    a
}

fn config_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.unwrap_or_else(std::env::temp_dir)
}

fn cache_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Caches"))
    } else {
        std::env::var_os("XDG_CACHE_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
    }
}

/// Sets up the settings, song list and tool folders. Returns the settings folder.
pub fn setup_dirs(name: &str) -> PathBuf {
    let cdir = config_dir().join(name);
    let _ = std::fs::create_dir_all(&cdir);
    let man_dir = cdir.join("folders");
    let _ = std::fs::create_dir_all(&man_dir);
    let mut bin_dir = cache_dir().unwrap_or_else(|| cdir.clone()).join(APP_NAME).join("bin");
    if lite_mode() {
        bin_dir = std::env::temp_dir().join(format!("{APP_NAME}-tools-{}", platform::uid()));
    }
    let _ = std::fs::create_dir_all(&bin_dir);
    let _ = PATHS.set(Paths { cfg: cdir.join("config.json"), man_dir, bin_dir, cdir: cdir.clone() });
    cdir
}

pub fn open_log(cdir: &std::path::Path) {
    // after waiting with little memory, the log goes on
    let f = if doze::resumed().is_some() {
        std::fs::OpenOptions::new().append(true).create(true).open(cdir.join("mp3mkr.log"))
    } else {
        std::fs::File::create(cdir.join("mp3mkr.log"))
    };
    if let Ok(f) = f {
        let _ = LOG_FILE.set(std::sync::Mutex::new(f));
    }
}

fn main() {
    doze::waiter();
    doze::init();
    let raw: Vec<String> = std::env::args().skip(1).filter(|s| !s.starts_with("-psn_")).collect();
    let term = raw.first().map(|a| a.trim_start_matches('-') == "terminal").unwrap_or(false);
    // "-background" (start at login, set up by an older build) runs without a view
    let bg = raw.iter().any(|a| a.trim_start_matches('-') == "background");
    if (cfg!(feature = "terminal") && !bg) || term {
        let rest = if term { raw[1..].to_vec() } else { raw };
        let code = tui::main(rest);
        update::restart_if_asked();
        std::process::exit(code);
    }
    let args = parse_args();
    SERVER_MODE.store(args.serve, Ordering::SeqCst);
    if args.background || args.serve {
        NO_BROWSER.store(true, Ordering::SeqCst);
    }
    let port = args.port.unwrap_or(if args.serve { SERVER_PORT } else { DEFAULT_PORT });
    let _ = PORT.set(port);

    if args.stop {
        std::process::exit(match http::ask_to_quit(port) {
            Ok(()) => {
                println!("mp3mkr on port {port} is stopping.");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        });
    }

    // the server keeps its own playlists and settings, so it can run next to the app
    let cdir = setup_dirs(if args.serve { "mp3mkr-server" } else { APP_NAME });

    let resumed = doze::resumed();
    let listener = match doze::listener().or_else(|| http::listen(port, args.serve)) {
        Some(l) => l,
        None => return, // another copy is running and was opened
    };
    open_log(&cdir); // only now: the other copy may still be writing its log

    load_config();
    if args.new_key {
        cfg().server_key.clear();
    }
    platform::init();
    match resumed {
        Some(r) => logf!("Going on ({})", r.why),
        None => logf!(
            "mp3mkr {} ({}) started on {}/{}, {}, settings in {}",
            VERSION,
            http::build_tag(),
            os_name(),
            platform::arch_name(),
            local_now().strftime("%-d %b %Y"),
            cdir.display()
        ),
    }
    start_pusher();
    std::thread::spawn(tools::setup);
    std::thread::spawn(sched::scheduler);
    std::thread::spawn(sched::idle_quit);
    update::watch();
    copy::watch();
    if !app_mode() && !server_mode() && resumed.is_none() {
        std::thread::spawn(platform::install_app);
    }
    if resumed.is_some() {
        // it was all said before
    } else if server_mode() {
        http::announce(port);
    } else {
        println!("mp3mkr running at {} (Ctrl+C to quit)", ui_url());
    }
    if !no_browser() && resumed.is_none() {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(300));
            platform::open_browser(&ui_url());
        });
    }
    http::serve(listener);
    sync::kill_all();
    update::restart_if_asked();
}
