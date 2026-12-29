//! The helper programs: yt-dlp (finds and downloads), ffmpeg (converts) and
//! deno (a JavaScript runtime yt-dlp needs for YouTube). Built in and
//! unpacked once, or downloaded (lite versions), or shipped by the Android app.

use crate::state::*;
use crate::{app_mode, lite_mode, platform};
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

#[derive(Default, Clone, Serialize)]
pub struct ToolState {
    #[serde(skip)]
    pub ytdlp: String,
    #[serde(skip)]
    pub ffmpeg: String,
    pub status: String,
    pub ready: bool,
    pub error: String,
    #[serde(skip)]
    pub dirs: Vec<PathBuf>, // put first on PATH for yt-dlp (deno lives here)
    #[serde(skip)]
    pub pre: Vec<String>, // arguments before yt-dlp's own (Android: the script for Python)
    #[serde(skip)]
    pub env: Vec<(String, String)>,
    #[serde(skip)]
    pub settled: bool,
}

pub static TOOLS: LazyLock<(Mutex<ToolState>, Condvar)> = LazyLock::new(|| (Mutex::new(ToolState::default()), Condvar::new()));

pub fn state() -> ToolState {
    TOOLS.0.lock().unwrap().clone()
}
pub fn ytdlp() -> String {
    TOOLS.0.lock().unwrap().ytdlp.clone()
}
pub fn ffmpeg() -> String {
    TOOLS.0.lock().unwrap().ffmpeg.clone()
}
pub fn ytdlp_pre() -> Vec<String> {
    TOOLS.0.lock().unwrap().pre.clone()
}

pub fn set_status(s: &str) {
    TOOLS.0.lock().unwrap().status = s.to_string();
    push_state();
}

/// Waits until the tools are ready (or failed).
pub fn wait() -> Result<(), String> {
    let (m, c) = &*TOOLS;
    let mut g = m.lock().unwrap();
    while !g.settled {
        g = c.wait(g).unwrap();
    }
    if g.error.is_empty() {
        Ok(())
    } else {
        Err(g.error.clone())
    }
}

fn settle(f: impl FnOnce(&mut ToolState)) {
    let (m, c) = &*TOOLS;
    {
        let mut g = m.lock().unwrap();
        f(&mut g);
        g.settled = true;
    }
    c.notify_all();
    push_state();
}

pub fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// The environment helper programs run with.
pub fn tool_env(cmd: &mut Command) {
    let t = TOOLS.0.lock().unwrap();
    let mut dirs: Vec<PathBuf> = t.dirs.clone();
    dirs.push(paths().bin_dir.clone());
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    if let Ok(p) = std::env::join_paths(dirs) {
        cmd.env("PATH", p);
    }
    for (k, v) in &t.env {
        cmd.env(k, v);
    }
}

/// Runs a helper program; the error is its last line of output.
pub fn run_tool(bin: &str, args: &[String]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    tool_env(&mut cmd);
    platform::hide_window(&mut cmd);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let mut msg = msg.rsplit('\n').next().unwrap_or("").to_string();
    if msg.is_empty() {
        msg = format!("{}", out.status);
    }
    Err(crate::net::html_unescape(msg.trim_start_matches("ERROR: ")))
}

pub fn setup() {
    let _j = crate::doze::job();
    let res = setup_inner();
    if let Err(e) = res {
        logf!("setup failed: {e}");
        settle(|t| {
            t.error = e;
            t.status.clear();
        });
    }
}

fn setup_inner() -> Result<(), String> {
    // testing hook: use the given programs instead of the built-in ones
    if let (Ok(y), Ok(f)) = (std::env::var("MP3MKR_YTDLP"), std::env::var("MP3MKR_FFMPEG")) {
        if !y.is_empty() && !f.is_empty() {
            let dir = Path::new(&y).parent().map(|p| p.to_path_buf()).unwrap_or_default();
            settle(|t| {
                t.ytdlp = y;
                t.ffmpeg = f;
                t.ready = true;
                t.dirs = vec![dir];
            });
            return Ok(());
        }
    }
    if app_mode() {
        return setup_app();
    }
    if let Some(b) = bundle::TOOLS_XZ {
        return setup_bundle(b, bundle::YTDLP_TAG).map_err(|e| format!("could not unpack built-in tools: {e}"));
    }
    setup_download()
}

// ---------------------------------------------------------------- built in

#[cfg(feature = "bundle")]
mod bundle {
    pub static TOOLS_XZ: Option<&[u8]> = Some(include_bytes!(env!("MP3MKR_TOOLS")));
    pub const YTDLP_TAG: &str = include_str!(env!("MP3MKR_TOOLS_TAG"));
}
#[cfg(not(feature = "bundle"))]
mod bundle {
    pub static TOOLS_XZ: Option<&[u8]> = None;
    pub const YTDLP_TAG: &str = "";
}

fn setup_bundle(data: &'static [u8], tag: &str) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let tag = tag.trim();
    // a new build unpacks again
    let h = Sha256::digest(format!("tools.tar.xz:{};{}", data.len(), tag).as_bytes());
    let ver: String = h[..6].iter().map(|b| format!("{b:02x}")).collect();
    let bin = paths().bin_dir.clone();
    let dir = bin.join(format!("bundle-{ver}"));
    if !dir.join(".complete").exists() {
        set_status("First start: unpacking built-in tools…");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let t0 = std::time::Instant::now();
        extract_tar_xz(data, &dir)?;
        logf!("unpacked the built-in tools in {:.1}s", t0.elapsed().as_secs_f64());
        platform::release_pages(data); // the packed tools are not needed in memory any more
        let _ = std::fs::write(dir.join(".complete"), tag);
        // older unpacked copies and tools downloaded by earlier versions
        if let Ok(rd) = std::fs::read_dir(&bin) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("bundle-") && e.path() != dir {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        for n in ["yt-dlp", "ffmpeg", "deno"] {
            let _ = std::fs::remove_file(bin.join(exe(n)));
        }
    }
    let mut yt = find_ytdlp_exe(&dir.join("yt-dlp")).ok_or("yt-dlp missing from bundle")?;
    if let Some(newer) = newer_ytdlp(tag) {
        yt = newer;
    }
    let ff = dir.join(exe("ffmpeg"));
    settle(|t| {
        t.ytdlp = yt.to_string_lossy().into_owned();
        t.ffmpeg = ff.to_string_lossy().into_owned();
        t.ready = true;
        t.status.clear();
        t.dirs = vec![dir.clone()];
    });
    Ok(())
}

/// Unpacks a .tar.xz into dest (files, folders and links that stay inside dest).
pub fn extract_tar_xz(r: impl Read, dest: &Path) -> Result<(), String> {
    let xr = xz2::read::XzDecoder::new(std::io::BufReader::with_capacity(1 << 20, r));
    let mut ar = tar::Archive::new(xr);
    let root = abs(dest);
    for e in ar.entries().map_err(|e| e.to_string())? {
        let mut e = e.map_err(|e| e.to_string())?;
        let name = e.path().map_err(|e| e.to_string())?.into_owned();
        let p = clean(&root.join(&name));
        if p != root && !p.starts_with(&root) {
            return Err(format!("bad path in archive: {}", name.display()));
        }
        let kind = e.header().entry_type();
        if kind.is_dir() {
            let _ = std::fs::create_dir_all(&p);
        } else if kind.is_symlink() {
            let target = e.link_name().map_err(|e| e.to_string())?.unwrap_or_default().into_owned();
            let t = clean(&p.parent().unwrap_or(&root).join(&target));
            if !t.starts_with(&root) || t == root {
                return Err(format!("bad link in archive: {}", name.display()));
            }
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::remove_file(&p);
            platform::symlink(&target, &p);
        } else if kind.is_file() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let mode = e.header().mode().unwrap_or(0o644);
            let mut out = std::fs::File::create(&p).map_err(|e| e.to_string())?;
            std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
            drop(out);
            platform::set_mode(&p, (mode & 0o777) | 0o600);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- downloaded (lite versions)

/// yt-dlp is used as its "onedir" build: it starts much faster than the
/// single-file build, which unpacks itself on every start.
fn ytdlp_dir() -> PathBuf {
    paths().bin_dir.join("yt-dlp-app")
}

fn find_ytdlp_exe(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let n = e.file_name().to_string_lossy().into_owned();
        (n.starts_with("yt-dlp") && e.file_type().map(|t| !t.is_dir()).unwrap_or(false)).then(|| e.path())
    })
}

fn is_musl() -> bool {
    std::fs::read_dir("/lib").map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with("ld-musl-"))).unwrap_or(false)
}

fn ytdlp_asset() -> &'static str {
    let musl = cfg!(target_os = "linux") && is_musl();
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => {
            if musl {
                "yt-dlp_musllinux.zip"
            } else {
                "yt-dlp_linux.zip"
            }
        }
        ("linux", "aarch64") => {
            if musl {
                "yt-dlp_musllinux_aarch64.zip"
            } else {
                "yt-dlp_linux_aarch64.zip"
            }
        }
        ("linux", "arm") => "yt-dlp_linux_armv7l.zip",
        ("windows", "x86_64") => "yt-dlp_win.zip",
        ("windows", "aarch64") => "yt-dlp_win_arm64.zip",
        ("windows", "x86") => "yt-dlp_win_x86.zip",
        ("macos", _) => "yt-dlp_macos.zip",
        _ => "",
    }
}

pub fn latest_ytdlp_tag() -> String {
    crate::net::get("https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest", &[("Accept", "application/vnd.github+json")])
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()).map(String::from))
        .unwrap_or_default()
}

fn download(u: &str, dest: &Path, label: &str) -> Result<(), String> {
    crate::net::download(u, dest, |n, total| {
        if total > 0 {
            set_status(&format!("First start: downloading {label}… {}%", n * 100 / total));
        } else {
            set_status(&format!("First start: downloading {label}… {} MB", n >> 20));
        }
    })
}

fn install_ytdlp(tag: &str) -> Result<(), String> {
    let asset = ytdlp_asset();
    if asset.is_empty() {
        return Err("unsupported system; install yt-dlp yourself".into());
    }
    let archive = paths().bin_dir.join("yt-dlp.zip");
    let r = (|| {
        download(&format!("https://github.com/yt-dlp/yt-dlp/releases/latest/download/{asset}"), &archive, "yt-dlp")?;
        set_status("Unpacking yt-dlp…");
        let dir = ytdlp_dir();
        let new = dir.with_extension("new");
        let _ = std::fs::remove_dir_all(&new);
        unzip_all(&archive, &new)?;
        if find_ytdlp_exe(&new).is_none() {
            return Err("yt-dlp not found in archive".to_string());
        }
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::rename(&new, &dir).map_err(|e| e.to_string())?;
        let mut c = cfg();
        c.ytdlp_ver = tag.to_string();
        c.ytdlp_upd = T::now();
        save_config(&c);
        Ok(())
    })();
    let _ = std::fs::remove_file(&archive);
    r
}

fn ensure_ytdlp() -> Result<PathBuf, String> {
    if find_ytdlp_exe(&ytdlp_dir()).is_some() {
        let (stale, cur) = {
            let c = cfg();
            (c.ytdlp_upd.since() > Duration::from_secs(24 * 3600), c.ytdlp_ver.clone())
        };
        if stale {
            let tag = latest_ytdlp_tag();
            if !tag.is_empty() && tag != cur {
                set_status(&format!("Updating yt-dlp to {tag}…"));
                if let Err(e) = install_ytdlp(&tag) {
                    logf!("yt-dlp update failed: {e}");
                }
            }
            let mut c = cfg();
            c.ytdlp_upd = T::now();
            save_config(&c);
        }
        return find_ytdlp_exe(&ytdlp_dir()).ok_or_else(|| "yt-dlp missing".into());
    }
    if let Some(p) = platform::look_path("yt-dlp") {
        return Ok(p);
    }
    install_ytdlp(&latest_ytdlp_tag())?;
    find_ytdlp_exe(&ytdlp_dir()).ok_or_else(|| "yt-dlp missing".into())
}

fn setup_download() -> Result<(), String> {
    let yt = ensure_ytdlp().map_err(|e| format!("could not download yt-dlp: {e}"))?;
    let bin = paths().bin_dir.clone();
    let mut ff = bin.join(exe("ffmpeg"));
    if !ff.exists() {
        if let Some(p) = platform::look_path("ffmpeg") {
            ff = p;
        } else {
            fetch_ffmpeg(&ff).map_err(|e| format!("could not download ffmpeg: {e}"))?;
        }
    }
    // the JavaScript runtime yt-dlp needs for YouTube
    if platform::look_path("deno").is_none() && !bin.join(exe("deno")).exists() {
        if let Err(e) = fetch_deno(&bin.join(exe("deno"))) {
            logf!("could not download deno (YouTube downloads may fail): {e}");
        }
    }
    settle(|t| {
        t.ytdlp = yt.to_string_lossy().into_owned();
        t.ffmpeg = ff.to_string_lossy().into_owned();
        t.ready = true;
        t.status.clear();
    });
    let _ = lite_mode();
    Ok(())
}

fn fetch_ffmpeg(dest: &Path) -> Result<(), String> {
    let tmp = std::env::temp_dir().join(format!("mp3mkr-ff-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&tmp);
    let r = (|| match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", a @ ("x86_64" | "aarch64")) => {
            let n = if a == "x86_64" { "linux64" } else { "linuxarm64" };
            let archive = tmp.join("ff.tar.xz");
            download(
                &format!("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-{n}-lgpl.tar.xz"),
                &archive,
                "ffmpeg",
            )?;
            set_status("Unpacking ffmpeg…");
            let f = std::fs::File::open(&archive).map_err(|e| e.to_string())?;
            let xr = xz2::read::XzDecoder::new(std::io::BufReader::new(f));
            let mut ar = tar::Archive::new(xr);
            for e in ar.entries().map_err(|e| e.to_string())? {
                let mut e = e.map_err(|e| e.to_string())?;
                let p = e.path().map_err(|e| e.to_string())?.into_owned();
                if p.file_name().map(|n| n == "ffmpeg").unwrap_or(false) && e.header().entry_type().is_file() {
                    let mut out = std::fs::File::create(dest).map_err(|e| e.to_string())?;
                    std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
                    platform::set_mode(dest, 0o755);
                    return Ok(());
                }
            }
            Err("ffmpeg not found in archive".into())
        }
        ("windows", _) => {
            let archive = tmp.join("ff.zip");
            download(
                "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip",
                &archive,
                "ffmpeg",
            )?;
            set_status("Unpacking ffmpeg…");
            unzip_one(&archive, "ffmpeg.exe", dest)
        }
        ("macos", a) => {
            let archive = tmp.join("ff.zip");
            let a = if a == "aarch64" { "arm64" } else { "amd64" };
            if download(&format!("https://ffmpeg.martin-riedl.de/redirect/latest/macos/{a}/release/ffmpeg.zip"), &archive, "ffmpeg").is_err() {
                download("https://evermeet.cx/ffmpeg/getrelease/zip", &archive, "ffmpeg")?;
            }
            set_status("Unpacking ffmpeg…");
            unzip_one(&archive, "ffmpeg", dest)
        }
        _ => Err("unsupported system; install ffmpeg yourself".into()),
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    r
}

fn fetch_deno(dest: &Path) -> Result<(), String> {
    let triple = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("linux", "aarch64") => "aarch64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => return Err("unsupported system".into()),
    };
    let archive = dest.with_extension("zip");
    let r = download(&format!("https://github.com/denoland/deno/releases/latest/download/deno-{triple}.zip"), &archive, "JavaScript runtime (deno)")
        .and_then(|_| unzip_one(&archive, &exe("deno"), dest));
    let _ = std::fs::remove_file(&archive);
    r
}

pub fn unzip_all(archive: &Path, dest: &Path) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    let root = abs(dest);
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = e.enclosed_name() else { return Err(format!("bad path in archive: {}", e.name())) };
        let p = root.join(rel);
        if e.is_dir() {
            let _ = std::fs::create_dir_all(&p);
            continue;
        }
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let mode = e.unix_mode().unwrap_or(0o644);
        if mode & 0o170000 == 0o120000 {
            let mut target = String::new();
            let _ = e.read_to_string(&mut target);
            let _ = std::fs::remove_file(&p);
            platform::symlink(Path::new(&target), &p);
            continue;
        }
        let mut out = std::fs::File::create(&p).map_err(|e| e.to_string())?;
        std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
        drop(out);
        let mut perm = (mode & 0o777) | 0o600;
        if e.name().ends_with(".exe") || mode & 0o111 != 0 {
            perm |= 0o755;
        }
        platform::set_mode(&p, perm);
    }
    Ok(())
}

fn unzip_one(archive: &Path, name: &str, dest: &Path) -> Result<(), String> {
    let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        if !e.is_dir() && e.name().rsplit('/').next() == Some(name) {
            let tmp = dest.with_extension("tmp");
            let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
            std::io::copy(&mut e, &mut out).map_err(|e| e.to_string())?;
            drop(out);
            std::fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
            platform::set_mode(dest, 0o755);
            return Ok(());
        }
    }
    Err(format!("{name} not found in archive"))
}

/// Once a day: a yt-dlp newer than the built-in one is downloaded next to the
/// app and used. Returns its path, or None to use the built-in copy.
fn newer_ytdlp(bundled: &str) -> Option<PathBuf> {
    let (stale, mut cur) = {
        let c = cfg();
        (c.ytdlp_upd.since() > Duration::from_secs(24 * 3600), c.ytdlp_ver.clone())
    };
    let mut app = find_ytdlp_exe(&ytdlp_dir());
    if stale {
        let tag = latest_ytdlp_tag();
        if !tag.is_empty() && tag.as_str() > bundled && (app.is_none() || tag != cur) {
            set_status(&format!("Updating yt-dlp to {tag}…"));
            match install_ytdlp(&tag) {
                Err(e) => logf!("yt-dlp update failed: {e}"),
                Ok(()) => {
                    app = find_ytdlp_exe(&ytdlp_dir());
                    cur = tag;
                }
            }
        }
        let mut c = cfg();
        c.ytdlp_upd = T::now();
        save_config(&c);
    }
    if app.is_some() && cur.as_str() > bundled {
        return app;
    }
    if app.is_some() {
        let _ = std::fs::remove_dir_all(ytdlp_dir()); // older than the built-in copy
    }
    None
}

// ---------------------------------------------------------------- Android

/// The Android app ships Python, yt-dlp, QuickJS and ffmpeg as native
/// libraries; Python and ffmpeg come packed and are unpacked once.
fn setup_app() -> Result<(), String> {
    let native = PathBuf::from(std::env::var("MP3MKR_NATIVE").unwrap_or_default());
    let data = PathBuf::from(std::env::var("MP3MKR_DATA").unwrap_or_default());
    if native.as_os_str().is_empty() || data.as_os_str().is_empty() {
        return Err("started without the Android app".into());
    }
    for pk in ["python", "ffmpeg"] {
        let (src, xz) = {
            let x = native.join(format!("lib{pk}.txz.so"));
            if x.exists() {
                (x, true)
            } else {
                (native.join(format!("lib{pk}.zip.so")), false)
            }
        };
        let st = std::fs::metadata(&src).map_err(|_| format!("{pk} is missing from the app"))?;
        let dir = data.join(pk);
        let mark = dir.join(".version");
        let mtime = st.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        let want = format!("{} {}", st.len(), mtime);
        if std::fs::read_to_string(&mark).ok().as_deref() != Some(want.as_str()) {
            set_status(&format!("First start: unpacking {pk}…"));
            let _ = std::fs::remove_dir_all(&dir);
            let r = if xz {
                std::fs::File::open(&src).map_err(|e| e.to_string()).and_then(|f| extract_tar_xz(f, &dir))
            } else {
                unzip_all(&src, &dir)
            };
            r.map_err(|e| format!("unpack {pk}: {e}"))?;
            let _ = std::fs::write(&mark, want);
        }
    }
    let py = data.join("python").join("usr");
    let env = vec![
        ("LD_LIBRARY_PATH".to_string(), format!("{}:{}", py.join("lib").display(), data.join("ffmpeg/usr/lib").display())),
        ("SSL_CERT_FILE".to_string(), py.join("etc/tls/cert.pem").to_string_lossy().into_owned()),
        ("PYTHONHOME".to_string(), py.to_string_lossy().into_owned()),
        ("XDG_CACHE_HOME".to_string(), data.join("cache").to_string_lossy().into_owned()),
    ];
    let mut ytdlp = native.join("libytdlp.so");
    if let Some(n) = newer_app_ytdlp(&data) {
        ytdlp = n;
    }
    let pre = vec![
        ytdlp.to_string_lossy().into_owned(),
        "--js-runtimes".into(),
        format!("quickjs:{}", native.join("libqjs.so").display()),
        "--ffmpeg-location".into(),
        native.join("libffmpeg.so").to_string_lossy().into_owned(),
    ];
    settle(|t| {
        t.ytdlp = native.join("libpython.so").to_string_lossy().into_owned();
        t.ffmpeg = native.join("libffmpeg.so").to_string_lossy().into_owned();
        t.ready = true;
        t.status.clear();
        t.pre = pre;
        t.env = env;
    });
    Ok(())
}

/// The yt-dlp inside the app (set by the Android build).
const ANDROID_YTDLP_TAG: &str = match option_env!("MP3MKR_ANDROID_YTDLP_TAG") {
    Some(v) => v,
    None => "",
};

/// Once a day, a newer yt-dlp (one Python file) is downloaded next to the app's own.
fn newer_app_ytdlp(data: &Path) -> Option<PathBuf> {
    let dir = data.join("yt-dlp");
    let (stale, mut cur) = {
        let c = cfg();
        (c.ytdlp_upd.since() > Duration::from_secs(24 * 3600), c.ytdlp_ver.clone())
    };
    if stale {
        let tag = latest_ytdlp_tag();
        if !tag.is_empty() && tag.as_str() > ANDROID_YTDLP_TAG && tag != cur {
            set_status(&format!("Updating yt-dlp to {tag}…"));
            let _ = std::fs::create_dir_all(&dir);
            let tmp = dir.join("yt-dlp.new");
            match download(&format!("https://github.com/yt-dlp/yt-dlp/releases/download/{tag}/yt-dlp"), &tmp, "yt-dlp") {
                Ok(()) => {
                    let _ = std::fs::rename(&tmp, dir.join("yt-dlp"));
                    cur = tag;
                }
                Err(e) => logf!("yt-dlp update failed: {e}"),
            }
        }
        let mut c = cfg();
        c.ytdlp_ver = cur.clone();
        c.ytdlp_upd = T::now();
        save_config(&c);
    }
    let p = dir.join("yt-dlp");
    (cur.as_str() > ANDROID_YTDLP_TAG && p.exists()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tar_xz(build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        build(&mut b);
        let raw = b.into_inner().unwrap();
        let mut enc = xz2::write::XzEncoder::new(Vec::new(), 6);
        enc.write_all(&raw).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn extract_safely() {
        let ok = tar_xz(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            b.append_data(&mut h, "yt-dlp/", std::io::empty()).unwrap();
            let body = b"#!/bin/sh\n";
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o755);
            h.set_size(body.len() as u64);
            b.append_data(&mut h, "yt-dlp/yt-dlp_linux", &body[..]).unwrap();
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, "lib/libx.so", "libx.so.1").unwrap();
        });
        let dir = std::env::temp_dir().join(format!("mp3mkr-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        extract_tar_xz(&ok[..], &dir).unwrap();
        assert!(dir.join("yt-dlp/yt-dlp_linux").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(std::fs::metadata(dir.join("yt-dlp/yt-dlp_linux")).unwrap().permissions().mode() & 0o100 != 0);
            assert_eq!(std::fs::read_link(dir.join("lib/libx.so")).unwrap(), Path::new("libx.so.1"));
        }
        // a link pointing outside the folder is refused
        let bad = tar_xz(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            b.append_link(&mut h, "lib/l", "../../etc/passwd").unwrap();
        });
        let d2 = dir.with_extension("2");
        assert!(extract_tar_xz(&bad[..], &d2).is_err());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&d2);
    }
}
