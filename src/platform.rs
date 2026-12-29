//! What differs per system: Android messages, processes, notifications,
//! start at login, folder pickers, the Windows Start menu entry, Wi-Fi.

use crate::state::*;
use crate::{app_mode, is_android, APP_NAME};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

pub const PHONE_STORAGE: &str = "/storage/emulated/0";

pub fn init() {}

pub fn uid() -> u32 {
    #[cfg(unix)]
    unsafe {
        libc::getuid()
    }
    #[cfg(not(unix))]
    0
}

/// The computer's memory in MB, when it can be told.
pub fn total_memory_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let m = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = m.lines().find(|l| l.starts_with("MemTotal:"))?.split_whitespace().nth(1)?.parse().ok()?;
        return Some(kb / 1024);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        let mut v: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let name = b"hw.memsize\0";
        if libc::sysctlbyname(name.as_ptr() as *const _, &mut v as *mut u64 as *mut _, &mut len, std::ptr::null_mut(), 0) == 0 {
            return Some(v / (1 << 20));
        }
        return None;
    }
    #[allow(unreachable_code)]
    None
}

pub fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        a => a,
    }
}

// ---------------------------------------------------------------- Android app

static APP_OUT: Mutex<()> = Mutex::new(());

/// A request to the Android app (notification, media scan, wake lock, alarm),
/// as a line on standard output.
pub fn app_msg(kind: &str, args: &[&str]) {
    if !app_mode() {
        return;
    }
    let args: Vec<String> = args.iter().map(|a| a.replace('\t', " ").replace('\n', " · ").replace('\r', "")).collect();
    let _g = APP_OUT.lock().unwrap();
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "@mp3mkr\t{kind}\t{}", args.join("\t"));
    let _ = o.flush();
}

static HELD: AtomicBool = AtomicBool::new(false);

/// Asks the app to keep the phone awake while something runs.
pub fn hold_awake(busy: bool) {
    if HELD.swap(busy, Ordering::SeqCst) != busy {
        app_msg("HOLD", &[if busy { "1" } else { "0" }]);
    }
}

/// New songs show up in the phone's music apps right away.
pub fn media_scan(dir: &Path) {
    if app_mode() {
        app_msg("SCAN", &[&dir.to_string_lossy()]);
    }
}

pub fn default_root() -> String {
    if is_android() {
        return format!("{PHONE_STORAGE}/Music");
    }
    home().join("Music").to_string_lossy().into_owned()
}

pub fn home() -> PathBuf {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default()
}

/// The home folder for "~/…" in paths shown on the page ("" = show paths in full).
pub fn home_dir() -> String {
    if cfg!(windows) || app_mode() {
        String::new()
    } else {
        home().to_string_lossy().into_owned()
    }
}

// ---------------------------------------------------------------- processes

pub fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let _ = cmd;
}

/// Its own process group, so a pause can stop it with everything it started.
pub fn own_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = cmd;
}

pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]).stdout(Stdio::null()).stderr(Stdio::null());
        hide_window(&mut c);
        let _ = c.status();
    }
}

/// Lets the system drop pages of built-in data that were read once (they come
/// back from the program file if ever needed again).
pub fn release_pages(data: &'static [u8]) {
    #[cfg(unix)]
    unsafe {
        let page = libc::sysconf(libc::_SC_PAGESIZE).max(4096) as usize;
        let start = (data.as_ptr() as usize).div_ceil(page) * page;
        let end = (data.as_ptr() as usize + data.len()) / page * page;
        if end > start {
            libc::madvise(start as *mut libc::c_void, end - start, libc::MADV_DONTNEED);
        }
    }
    let _ = data;
}

pub fn symlink(target: &Path, link: &Path) {
    #[cfg(unix)]
    let _ = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let _ = std::os::windows::fs::symlink_file(target, link);
}

pub fn set_mode(p: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode));
    }
    let _ = (p, mode);
}

/// A program on PATH.
pub fn look_path(name: &str) -> Option<PathBuf> {
    let exe = crate::tools::exe(name);
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(&exe)).find(|p| p.is_file())
}

/// Runs a program, giving up after `limit`.
pub fn run_quiet(limit: Duration, bin: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut c = Command::new(bin);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    hide_window(&mut c);
    let mut child = c.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let t = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = std::io::Read::read_to_end(&mut out, &mut b);
        b
    });
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                let b = t.join().ok()?;
                return st.success().then_some(b);
            }
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
}

fn spawn_quiet(mut c: Command) {
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut c);
    if let Ok(mut ch) = c.spawn() {
        std::thread::spawn(move || {
            let _ = ch.wait(); // no zombie processes
        });
    }
}

// ---------------------------------------------------------------- windows of the system

pub fn open_browser(u: &str) {
    if app_mode() {
        return; // the app shows the page itself
    }
    let mut c = if cfg!(windows) {
        let mut c = Command::new("rundll32");
        c.args(["url.dll,FileProtocolHandler", u]);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.arg(u);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(u);
        c
    };
    let _ = &mut c;
    spawn_quiet(c);
}

pub fn open_path(p: &Path) {
    let mut c = Command::new(if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    c.arg(p);
    spawn_quiet(c);
}

/// The system's folder picker. Ok(None): there is one, but it was cancelled.
/// Err: there is none here (the page shows its own).
pub fn native_pick_dir(start: &str) -> Result<Option<String>, ()> {
    let mut c: Command;
    if cfg!(target_os = "macos") {
        c = Command::new("osascript");
        c.args(["-e", r#"POSIX path of (choose folder with prompt "Choose music folder")"#]);
    } else if cfg!(windows) {
        let ps = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.FolderBrowserDialog; $f.Description = 'Choose music folder'; $f.ShowNewFolderButton = $true; if ($f.ShowDialog((New-Object System.Windows.Forms.Form -Property @{TopMost = $true})) -eq 'OK') { [Console]::OutputEncoding = [Text.Encoding]::UTF8; Write-Output $f.SelectedPath }";
        c = Command::new("powershell");
        c.args(["-NoProfile", "-STA", "-Command", ps]);
    } else if is_android() {
        return Err(());
    } else if let Some(p) = look_path("zenity") {
        c = Command::new(p);
        c.args(["--file-selection", "--directory", "--title=Choose music folder"]);
        if !start.is_empty() {
            c.arg(format!("--filename={}/", start.trim_end_matches('/')));
        }
    } else if let Some(p) = look_path("kdialog") {
        let s = if start.is_empty() { home().to_string_lossy().into_owned() } else { start.to_string() };
        c = Command::new(p);
        c.args(["--getexistingdirectory", &s, "--title", "Choose music folder"]);
    } else if let Some(p) = look_path("yad") {
        c = Command::new(p);
        c.args(["--file", "--directory", "--title=Choose music folder"]);
    } else {
        return Err(());
    }
    c.stdin(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut c);
    match c.output() {
        Ok(o) if o.status.success() => {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            Ok((!p.is_empty()).then(|| clean(Path::new(&p)).to_string_lossy().into_owned()))
        }
        Ok(_) => Ok(None),
        Err(_) => Err(()),
    }
}

pub fn notify(title: &str, body: &str) {
    log_plain(&format!("notify: {title}: {body}"));
    if cur().quiet {
        return;
    }
    if app_mode() {
        app_msg("NOTIFY", &[title, body]);
        return;
    }
    if cfg!(windows) {
        let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
        let ps = format!(
            "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; \
             $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; \
             $n.ShowBalloonTip(8000, {}, {}, 'Info'); Start-Sleep 9; $n.Dispose()",
            q(&format!("mp3mkr: {title}")),
            q(body)
        );
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", &ps]);
        spawn_quiet(c);
    } else if cfg!(target_os = "macos") {
        let mut c = Command::new("osascript");
        c.args(["-e", &format!("display notification {} with title {}", applescript_str(body), applescript_str(&format!("mp3mkr: {title}")))]);
        spawn_quiet(c);
    } else if let Some(p) = look_path("notify-send") {
        let mut c = Command::new(p);
        c.args(["-a", APP_NAME, "-i", "audio-x-generic", &format!("mp3mkr: {title}"), body]);
        spawn_quiet(c);
    }
}

fn applescript_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Only to the log file and terminal (not the page).
fn log_plain(s: &str) {
    let line = format!("{} {}\n", local_now().strftime("%Y/%m/%d %H:%M:%S"), s);
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(f) = LOG_FILE.get() {
        let _ = f.lock().unwrap().write_all(line.as_bytes());
    }
}

// ---------------------------------------------------------------- installing (Windows), start at login

/// Where the app copy lives (Windows: the user's programs folder).
fn install_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join(APP_NAME))
    } else if cfg!(target_os = "linux") {
        let d = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".local/share"));
        Some(d.join(APP_NAME))
    } else {
        None
    }
}

fn self_exe() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok()).unwrap_or_default()
}

/// The copy the Start menu starts (or this file).
pub fn installed_exe() -> PathBuf {
    if cfg!(windows) {
        if let Some(d) = install_dir() {
            let p = d.join(crate::tools::exe(APP_NAME));
            if p.exists() {
                return p;
            }
        }
    }
    self_exe()
}

/// Windows: copies this program to the programs folder and adds it to the
/// Start menu. Linux: removes the app menu entry of mp3mkr 1.x (it is a file
/// you double-click now). Safe on every start.
pub fn install_app() {
    let _j = crate::doze::job();
    if cfg!(target_os = "linux") {
        uninstall_linux();
    } else if cfg!(windows) {
        install_windows();
    }
    if cur().start_at_login {
        let _ = set_autostart(true); // point it at this copy
    }
}

fn uninstall_linux() {
    let Some(dir) = install_dir() else { return };
    let data = dir.parent().unwrap().to_path_buf();
    let entry = data.join("applications/mp3mkr.desktop");
    if let Ok(b) = std::fs::read_to_string(&entry) {
        if b.contains(&*dir.to_string_lossy()) {
            let _ = std::fs::remove_file(&entry);
            let _ = std::fs::remove_file(data.join("icons/hicolor/256x256/apps/mp3mkr.png"));
            logf!("removed the app menu entry of an older version");
        }
    }
    let copy = dir.join(APP_NAME);
    if self_exe() != copy && std::fs::remove_file(&copy).is_ok() {
        let _ = std::fs::remove_dir(&dir);
    }
}

fn install_windows() {
    let Some(dir) = install_dir() else { return };
    let me = self_exe();
    let dest = dir.join(crate::tools::exe(APP_NAME));
    if !me.as_os_str().eq_ignore_ascii_case(dest.as_os_str()) {
        let (src, dst) = (std::fs::metadata(&me), std::fs::metadata(&dest));
        let differs = match (&src, &dst) {
            (Ok(s), Ok(d)) => s.len() != d.len() || s.modified().ok() != d.modified().ok(),
            (Ok(_), Err(_)) => true,
            _ => false,
        };
        if differs {
            let _ = std::fs::create_dir_all(&dir);
            let tmp = dest.with_extension("new");
            if let Err(e) = std::fs::copy(&me, &tmp) {
                let _ = std::fs::remove_file(&tmp);
                logf!("could not add mp3mkr to your apps: {e}");
                return;
            }
            if let (Ok(s), Ok(f)) = (src.as_ref().map(|s| s.modified()), std::fs::File::options().write(true).open(&tmp)) {
                if let Ok(t) = s {
                    let _ = f.set_modified(t); // same build = same version tag
                }
            }
            if std::fs::rename(&tmp, &dest).is_err() {
                let _ = std::fs::remove_file(&tmp); // the installed copy is running; next time
            } else if dst.is_err() {
                logf!("added mp3mkr to your apps");
            }
        }
    }
    let ico = dir.join("mp3mkr.ico");
    write_if_changed(&ico, &icon::ico());
    let Some(appdata) = std::env::var_os("APPDATA") else { return };
    let lnk = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\mp3mkr.lnk");
    if lnk.exists() {
        return;
    }
    let q = |s: &Path| format!("'{}'", s.to_string_lossy().replace('\'', "''"));
    let ps = format!(
        "$s = (New-Object -ComObject WScript.Shell).CreateShortcut({}); $s.TargetPath = {}; $s.IconLocation = {}; $s.Description = 'Keep playlists as MP3s'; $s.Save()",
        q(&lnk),
        q(&dest),
        q(&ico)
    );
    let mut c = Command::new("powershell");
    c.args(["-NoProfile", "-Command", &ps]).stdout(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut c);
    let _ = c.status();
}

fn write_if_changed(p: &Path, b: &[u8]) {
    if std::fs::read(p).map(|old| old == b).unwrap_or(false) {
        return;
    }
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(p, b);
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    if app_mode() {
        return Ok(()); // the Android app reads the setting when the phone starts
    }
    let me = installed_exe();
    let me_s = me.to_string_lossy().into_owned();
    if cfg!(windows) {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let mut c = Command::new("reg");
        if on {
            c.args(["add", key, "/v", APP_NAME, "/t", "REG_SZ", "/d", &format!("\"{me_s}\" -background"), "/f"]);
        } else {
            c.args(["delete", key, "/v", APP_NAME, "/f"]);
        }
        c.stdin(Stdio::null());
        hide_window(&mut c);
        let out = c.output().map_err(|e| e.to_string())?;
        if !out.status.success() && on {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        return Ok(());
    }
    if cfg!(target_os = "macos") {
        let f = home().join("Library/LaunchAgents/app.mp3mkr.plist");
        if !on {
            let _ = std::fs::remove_file(&f);
            return Ok(());
        }
        let esc = me_s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        return std::fs::write(
            &f,
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key><string>app.mp3mkr</string>\n\t<key>ProgramArguments</key><array><string>{esc}</string><string>-background</string></array>\n\t<key>RunAtLoad</key><true/>\n</dict>\n</plist>\n"
            ),
        )
        .map_err(|e| e.to_string());
    }
    if cfg!(target_os = "linux") {
        let dir = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
        let f = dir.join("autostart/mp3mkr.desktop");
        if !on {
            let _ = std::fs::remove_file(&f);
            return Ok(());
        }
        let _ = std::fs::create_dir_all(f.parent().unwrap());
        return std::fs::write(
            &f,
            format!(
                "[Desktop Entry]\nType=Application\nName=mp3mkr\nComment=Keeps your playlists synced\nExec=\"{me_s}\" -background\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
            ),
        )
        .map_err(|e| e.to_string());
    }
    Err(format!("not supported on {}", std::env::consts::OS))
}

// ---------------------------------------------------------------- Wi-Fi

/// Whether we are on Wi-Fi or cable rather than mobile data. When it cannot
/// tell, it says yes (checks are small).
pub fn on_wifi() -> (bool, String) {
    if app_mode() {
        return app_on_wifi();
    }
    if cfg!(target_os = "linux") {
        if let Some(p) = look_path("nmcli") {
            if let Some(out) = run_quiet(Duration::from_secs(5), &p, &["-t", "-f", "TYPE,STATE", "device"]) {
                let mut any = false;
                for l in String::from_utf8_lossy(&out).lines() {
                    let (typ, st) = l.trim().split_once(':').unwrap_or((l.trim(), ""));
                    if !st.starts_with("connected") || ["loopback", "bridge", "tun", "wireguard"].contains(&typ) {
                        continue;
                    }
                    any = true;
                    if typ == "wifi" || typ == "ethernet" {
                        return (true, typ.to_string());
                    }
                }
                if any {
                    return (false, String::new());
                }
            }
        }
        return (true, "network".into());
    }
    if cfg!(windows) {
        // ask Windows for the connected adapters' names
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-Command", "Get-NetAdapter | Where-Object Status -eq 'Up' | ForEach-Object { $_.InterfaceDescription + '|' + $_.Name }"]);
        if let Some(out) = run_quiet_cmd(c) {
            let s = String::from_utf8_lossy(&out).to_lowercase();
            let good = s.lines().any(|l| !l.contains("cellular") && !l.contains("mobile") && !l.contains("wwan") && !l.contains("loopback") && !l.trim().is_empty());
            return (good, "Wi-Fi or cable".into());
        }
    }
    (true, "network".into())
}

fn run_quiet_cmd(mut c: Command) -> Option<Vec<u8>> {
    c.stdin(Stdio::null()).stderr(Stdio::null());
    hide_window(&mut c);
    let o = c.output().ok()?;
    o.status.success().then_some(o.stdout)
}

/// The network type the Android app writes whenever it changes.
fn app_on_wifi() -> (bool, String) {
    let t = std::env::var("MP3MKR_NET").ok().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
    match t.lines().next().unwrap_or("").trim() {
        "wifi" | "ethernet" => (true, "Wi-Fi".into()),
        "" => (true, "network".into()),
        o => (false, o.to_string()),
    }
}

pub use crate::icon;
