//! A newer mp3mkr: looked for on GitHub once a day or when asked, and put in place
//! of this one. On the phone Android puts it in place, and the downloaded file is
//! deleted as soon as Android has read it.

use crate::state::*;
use crate::{app_mode, net, VERSION};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/fordpepper/mp3mkr/releases/latest";

/// A release that is newer than this program.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Release {
    version: String,
    /// this program's file in it
    url: String,
    /// the file with every file's SHA-256
    sums: String,
}

/// Where the phone app's new version waits for Android, in the app's cache (the app
/// deletes it there too, should it be left over).
const APK: &str = "mp3mkr-update.apk";

static FOUND: Mutex<Option<Release>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
/// The new version is in place: it is started when this one has stopped.
pub static RESTART: AtomicBool = AtomicBool::new(false);

/// This program's file in a release, and the file inside it when it is packed.
fn asset() -> Option<(&'static str, Option<&'static str>)> {
    let terminal = cfg!(feature = "terminal");
    let bundle = cfg!(feature = "bundle");
    if app_mode() {
        return Some(("mp3mkr-android.apk", None));
    }
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Some(match () {
            _ if cfg!(feature = "server") => ("mp3mkr-linux-server", None),
            _ if terminal => ("mp3mkr-linux-terminal-lite", None),
            _ if bundle => ("mp3mkr-linux-web", None),
            _ => ("mp3mkr-linux-web-lite.tar.gz", Some("mp3mkr")),
        });
    }
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Some(match () {
            _ if terminal => ("mp3mkr-macos-terminal-lite", None),
            _ if bundle => ("mp3mkr-macos-web", None),
            _ => ("mp3mkr-macos-web-lite.zip", Some("mp3mkr.app/Contents/MacOS/mp3mkr")),
        });
    }
    if cfg!(all(windows, target_arch = "x86_64")) {
        return Some(match () {
            _ if terminal => ("mp3mkr-windows-terminal-lite.exe", None),
            _ if bundle => ("mp3mkr-windows-web.exe", None),
            _ => ("mp3mkr-windows-web-lite.exe", None),
        });
    }
    None
}

/// Whether version `a` ("7.1") is newer than `b` ("7.0").
pub fn newer(a: &str, b: &str) -> bool {
    let nums = |s: &str| s.trim_start_matches('v').split('.').map(|x| x.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (a, b) = (nums(a), nums(b));
    // dates were versions once (2026.11.11); they are older than every number like 6.0
    let date = |v: &[u64]| v.first().is_some_and(|n| *n >= 2000);
    match (date(&a), date(&b)) {
        (true, false) => false,
        (false, true) => true,
        _ => a > b,
    }
}

/// What the page shows: the newer version, or nothing.
pub fn available() -> Value {
    match &*FOUND.lock().unwrap() {
        Some(r) => json!({"version": r.version}),
        None => Value::Null,
    }
}

/// Looks for a newer version now and then once a day. Builds of the code itself never ask.
pub fn watch() {
    if VERSION == "dev" || asset().is_none() {
        return;
    }
    std::thread::spawn(|| {
        const DAY: u64 = 24 * 3600;
        // after the start, when the playlists were looked at; or when a day has gone by
        // since the last look (mp3mkr starts often when it waits with little memory)
        let file = paths().cdir.join("update.json");
        let now = || T::now().unix_ms() / 1000;
        let seen: (i64, Option<Release>) = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let ago = (now() - seen.0).max(0) as u64;
        let mut wait = Duration::from_secs(20);
        if ago < DAY {
            wait = Duration::from_secs(DAY - ago);
            *FOUND.lock().unwrap() = seen.1.filter(|r| newer(&r.version, VERSION));
        }
        while sleep_or_quit(wait) {
            wait = Duration::from_secs(DAY);
            if let Err(e) = look_now() {
                logf!("could not look for a new version: {e}");
                wait = Duration::from_secs(3 * 3600);
            }
        }
    });
}

/// Asks GitHub, and keeps what it says for the page and for the next start.
fn look_now() -> Result<Option<Release>, String> {
    let found = look()?;
    let now = T::now().unix_ms() / 1000;
    let _ = write_atomic(&paths().cdir.join("update.json"), &serde_json::to_vec(&(now, &found)).unwrap_or_default());
    if let Some(r) = &found {
        if FOUND.lock().unwrap().as_ref() != Some(r) {
            logf!("mp3mkr {} is out (this is {VERSION})", r.version);
            *FOUND.lock().unwrap() = Some(r.clone());
            push_state();
        }
    }
    Ok(found)
}

/// The button in the settings: looks now, and puts a newer version in place right away.
pub fn check() -> Result<Value, String> {
    if VERSION == "dev" {
        return Err("this mp3mkr was built from the code, it does not update itself".into());
    }
    if asset().is_none() {
        return Err("there are no new versions for this system".into());
    }
    if BUSY.load(Ordering::SeqCst) {
        return Err("the new version is on its way".into());
    }
    std::thread::spawn(|| {
        let _j = crate::doze::job();
        toast("Looking for a new version…");
        match look_now() {
            Ok(Some(r)) => {
                if let Err(e) = start() {
                    toast(&format!("mp3mkr {} is out, {e}", r.version));
                }
            }
            Ok(None) => toast(&format!("mp3mkr {VERSION} is the newest version")),
            Err(e) => toast(&format!("Could not look for a new version: {e}")),
        }
    });
    Ok(json!({}))
}

fn look() -> Result<Option<Release>, String> {
    let (name, _) = asset().ok_or("no new versions for this system")?;
    let v: Value = serde_json::from_slice(&net::get(LATEST, &[("Accept", "application/vnd.github+json")])?).map_err(|e| e.to_string())?;
    let tag = crate::sources::s(&v["tag_name"]);
    let version = tag.trim_start_matches('v').to_string();
    if version.is_empty() || !newer(&version, VERSION) || v["draft"] == true || v["prerelease"] == true {
        return Ok(None);
    }
    let file = |n: &str| crate::sources::arr(&v["assets"]).iter().find(|a| a["name"] == n).map(|a| crate::sources::s(&a["browser_download_url"]));
    let (Some(url), Some(sums)) = (file(name), file("SHA256SUMS.txt")) else {
        return Ok(None); // still being uploaded
    };
    Ok(Some(Release { version, url, sums }))
}

/// Starts putting the new version in place.
pub fn start() -> Result<Value, String> {
    let r = FOUND.lock().unwrap().clone().ok_or("there is no new version")?;
    if cfg().playlists.iter().any(|p| !p.state.is_empty()) {
        return Err("wait until the sync has finished".into());
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("the new version is on its way".into());
    }
    std::thread::spawn(move || {
        let _j = crate::doze::job();
        toast(&format!("Getting mp3mkr {}…", r.version));
        match install(&r) {
            Ok(()) if app_mode() => toast(&format!("Installing mp3mkr {}…", r.version)),
            Ok(()) => {
                logf!("mp3mkr {} is in place, starting it", r.version);
                toast(&format!("mp3mkr {} is in place, starting it again", r.version));
                RESTART.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(600));
                stop_app();
            }
            Err(e) => {
                logf!("could not put mp3mkr {} in place: {e}", r.version);
                toast(&format!("Could not get mp3mkr {}: {e}", r.version));
            }
        }
        BUSY.store(false, Ordering::SeqCst);
    });
    Ok(json!({}))
}

/// Downloads the new version, checks it, and puts it where this program is. On the
/// phone it is handed to Android, which deletes it when it has read it.
fn install(r: &Release) -> Result<(), String> {
    let (name, inner) = asset().ok_or("no new versions for this system")?;
    let sums = String::from_utf8_lossy(&net::get(&r.sums, &[])?).into_owned();
    let want = sums
        .lines()
        .find_map(|l| l.split_once(char::is_whitespace).filter(|(_, n)| n.trim().trim_start_matches('*') == name).map(|(h, _)| h.to_lowercase()))
        .ok_or("the release does not list this file")?;
    let fetch = |to: &Path| -> Result<(), String> {
        net::download(&r.url, to, |_, _| {})?;
        if sha256_file(to)? != want {
            return Err("the download is damaged (its checksum is wrong)".into());
        }
        Ok(())
    };
    if app_mode() {
        let apk = std::env::temp_dir().join(APK);
        if let Err(e) = fetch(&apk) {
            let _ = std::fs::remove_file(&apk);
            return Err(e);
        }
        crate::platform::app_msg("INSTALL", &[&apk.to_string_lossy()]);
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dir = exe.parent().ok_or("no folder")?.to_path_buf();
    let got = dir.join(format!(".{name}.download"));
    let res = (|| {
        fetch(&got)?;
        let new = dir.join(".mp3mkr-new");
        match inner {
            None => std::fs::rename(&got, &new).map_err(|e| e.to_string())?,
            Some(inner) => unpack(&got, name, inner, &new)?,
        }
        put_in_place(&new, &exe)
    })();
    let _ = std::fs::remove_file(&got);
    res
}

fn sha256_file(p: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The program out of a .tar.gz or .zip.
fn unpack(archive: &Path, name: &str, inner: &str, out: &Path) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut w = std::fs::File::create(out).map_err(|e| e.to_string())?;
    if name.ends_with(".tar.gz") {
        let mut t = tar::Archive::new(flate2::read::GzDecoder::new(f));
        for e in t.entries().map_err(|e| e.to_string())? {
            let mut e = e.map_err(|e| e.to_string())?;
            if e.path().map(|p| p.to_string_lossy().trim_start_matches("./") == inner).unwrap_or(false) {
                std::io::copy(&mut e, &mut w).map_err(|e| e.to_string())?;
                return Ok(());
            }
        }
    } else {
        let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
        let found = match z.by_name(inner) {
            Ok(mut e) => std::io::copy(&mut e, &mut w).map(|_| true).map_err(|e| e.to_string()),
            Err(_) => Ok(false),
        };
        if found? {
            return Ok(());
        }
    }
    drop(w);
    let _ = std::fs::remove_file(out);
    Err(format!("{inner} is not in {name}"))
}

/// The new file takes the old one's place. A running program cannot be overwritten on
/// Windows, but it can be moved out of the way.
fn put_in_place(new: &Path, exe: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    // the new file must start here (the right system, not damaged)
    let ok = std::process::Command::new(new).arg("-help").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    if !ok.map(|s| s.success()).unwrap_or(false) {
        let _ = std::fs::remove_file(new);
        return Err("the new version does not start here".into());
    }
    if cfg!(windows) {
        let old = exe.with_extension("old.exe");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(exe, &old).map_err(|e| e.to_string())?;
        if let Err(e) = std::fs::rename(new, exe) {
            let _ = std::fs::rename(&old, exe);
            return Err(e.to_string());
        }
        return Ok(());
    }
    std::fs::rename(new, exe).map_err(|e| format!("cannot write into {}: {e}", exe.parent().unwrap_or(exe).display()))
}

/// After the update: this program starts again as the new version, with the same
/// options (the page that is open finds it by itself).
pub fn restart_if_asked() {
    if !RESTART.load(Ordering::SeqCst) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if !cfg!(feature = "terminal") && !args.iter().any(|a| a.trim_start_matches('-') == "terminal") && !args.iter().any(|a| a.trim_start_matches('-') == "no-browser") {
        args.push("-no-browser".into());
    }
    std::thread::sleep(Duration::from_millis(600)); // the port is free again
    let mut c = std::process::Command::new(exe_path(&exe));
    c.args(&args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = c.exec(); // only comes back when it failed
        eprintln!("could not start the new version: {e}");
    }
    #[cfg(not(unix))]
    {
        crate::platform::hide_window(&mut c);
        let _ = c.spawn();
    }
}

/// Linux names a replaced program "… (deleted)"; the new one is at the same place.
fn exe_path(exe: &Path) -> PathBuf {
    let s = exe.to_string_lossy();
    PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("7.0", "6.0"));
        assert!(newer("v6.1", "6.0"));
        assert!(newer("10.0", "9.9"));
        assert!(!newer("6.0", "6.0"));
        assert!(!newer("5.1", "6.0"));
        assert!(!newer("2026.11.11", "6.0"), "the old dated versions are older");
        assert!(newer("6.0", "2026.11.11"));
    }

    #[test]
    fn packed() {
        let dir = std::env::temp_dir().join(format!("mp3mkr-test-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tgz = dir.join("a.tar.gz");
        {
            let mut t = tar::Builder::new(flate2::write::GzEncoder::new(std::fs::File::create(&tgz).unwrap(), flate2::Compression::fast()));
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o755);
            h.set_cksum();
            t.append_data(&mut h, "mp3mkr", &b"hello"[..]).unwrap();
            t.into_inner().unwrap().finish().unwrap();
        }
        let out = dir.join("out");
        unpack(&tgz, "x.tar.gz", "mp3mkr", &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"hello");
        assert!(unpack(&tgz, "x.tar.gz", "other", &out).is_err());
        assert!(!out.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
