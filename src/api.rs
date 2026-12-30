//! What the page asks for: its state, and the actions behind its buttons.

use crate::names::{check_template, NAME_CODES};
use crate::platform;
use crate::sched;
use crate::sources::{self, detect_service, svc_name};
use crate::state::*;
use crate::sync;
use crate::{os_name, server_mode, VERSION};
use regex::Regex;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::LazyLock;
use std::time::Duration;

pub fn snapshot() -> Value {
    let t = crate::tools::state();
    let mut c = cfg();
    let settings = c.settings().clone();
    json!({
        "tools": {"ready": t.ready, "status": t.status, "error": t.error},
        "playlists": c.playlists,
        "lastRoot": c.last_root,
        "lastFlat": c.last_flat,
        "update": crate::update::available(),
        "defaultRoot": platform::default_root(),
        "os": os_name(),
        "settings": settings,
        "paused": PAUSED_ALL.load(Ordering::SeqCst),
        "codes": NAME_CODES,
        "home": platform::home_dir(),
        "version": VERSION,
        "server": server_mode(),
        "terminal": crate::terminal_host(),
        "autoWorkers": crate::state::auto_workers(),
        "lost": crate::lost::count(),
        "covers": crate::covers::CHANGED.load(Ordering::SeqCst),
        "copy": crate::copy::status(),
    })
}

/// Runs a POST action. Ok(None) answers {"ok": true}.
pub fn post(path: &str, b: &Body) -> Result<Option<Value>, String> {
    match path {
        "/api/add" => add(b),
        "/api/settings" => settings(b).map(|_| None),
        "/api/tracks" => tracks(b).map(Some),
        "/api/remove" => remove(b).map(|_| None),
        "/api/check" => {
            let (id, force) = (bstr(b, "id"), bbool(b, "force"));
            let list: Vec<String> = cfg()
                .playlists
                .iter()
                .filter(|p| (id.is_empty() || p.id == id) && (force || p.checked.since() > Duration::from_secs(60) || !sync::LISTS.lock().unwrap().contains_key(&p.id)))
                .map(|p| p.id.clone())
                .collect();
            let j = crate::doze::job();
            std::thread::spawn(move || {
                let _j = j;
                for id in list {
                    sync::check_playlist(&id);
                    if force {
                        tell_downloads(&id);
                    }
                }
            });
            Ok(None)
        }
        "/api/sync" => {
            let id = bstr(b, "id");
            let list: Vec<String> = {
                let mut c = cfg();
                c.playlists
                    .iter_mut()
                    .filter(|p| (id.is_empty() || p.id == id) && p.state.is_empty())
                    .map(|p| {
                        p.state = "syncing".into();
                        p.progress = "Waiting…".into();
                        p.id.clone()
                    })
                    .collect()
            };
            push_state();
            let j = crate::doze::job();
            std::thread::spawn(move || {
                let _j = j;
                for id in list {
                    sync::sync_playlist(&id);
                }
            });
            Ok(None)
        }
        "/api/renew" => {
            let id = bstr(b, "id");
            {
                let mut c = cfg();
                let p = c.find(&id).ok_or("unknown playlist")?;
                if !p.state.is_empty() {
                    return Err("wait until the playlist is ready".into());
                }
                p.state = "syncing".into();
            }
            sync::RENEW.lock().unwrap().insert(id.clone());
            push_state();
            let j = crate::doze::job();
            std::thread::spawn(move || {
                let _j = j;
                sync::sync_playlist(&id)
            });
            Ok(None)
        }
        "/api/pickdir" => {
            if server_mode() {
                return Ok(Some(json!({"ok": false}))); // no window on the server: the page's own folder browser
            }
            Ok(Some(match platform::native_pick_dir(&bstr(b, "start")) {
                Ok(p) => json!({"ok": true, "path": p.unwrap_or_default()}),
                Err(()) => json!({"ok": false}),
            }))
        }
        "/api/ls" => list_dir(&bstr(b, "path")).map(Some),
        "/api/open" => {
            let id = bstr(b, "id");
            let dir = cfg().playlists.iter().find(|p| p.id == id).and_then(|p| p.folder()).ok_or("unknown playlist")?;
            if server_mode() {
                return Err("the folder is on the computer mp3mkr runs on".into());
            }
            let _ = std::fs::create_dir_all(&dir);
            platform::open_path(&dir);
            Ok(None)
        }
        "/api/pause" => {
            sync::pause_all(bbool(b, "pause"));
            Ok(None)
        }
        "/api/move" => crate::moves::api_move(b).map(|_| None),
        "/api/where" => {
            // where new playlists go, kept for the next start
            let mut c = cfg();
            if let Some(f) = b.get("flat").and_then(|v| v.as_bool()) {
                c.last_flat = f;
            }
            let root = bstr(b, "root");
            if Path::new(&root).is_absolute() {
                c.last_root = root; // made when a playlist goes there
            }
            save_config(&c);
            drop(c);
            push_state();
            Ok(None)
        }
        "/api/update" if bbool(b, "check") => crate::update::check().map(Some),
        "/api/update" => crate::update::start().map(Some),
        "/api/term" => crate::tui::web_input(b).map(|_| None),
        "/api/quit" => {
            sched::NO_WAKE.store(true, Ordering::SeqCst); // quit means quit: no checks until opened again
            platform::app_msg("NEXT", &["0"]);
            if server_mode() {
                logf!("Stopping the server (asked from the page)");
            }
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                stop_app();
            });
            Ok(None)
        }
        _ => Err("not found".into()),
    }
}

fn add(b: &Body) -> Result<Option<Value>, String> {
    let raw = bstr(b, "url").trim().to_string();
    let svc = detect_service(&raw);
    if svc.is_empty() {
        return Err("not a playlist link of Apple Music, Spotify, YouTube (Music), Deezer, SoundCloud or TIDAL".into());
    }
    let root = crate::moves::clean_root(&bstr(b, "root"))?;
    let flat = bbool(b, "flat"); // songs straight into root, no folder of their own
    let id = {
        let mut c = cfg();
        for p in &c.playlists {
            if p.url == raw && p.root == root {
                return Err("this playlist is already synced to that folder".into());
            }
            if flat && p.folder().map(|f| f == Path::new(&root)).unwrap_or(false) {
                return Err(format!("{} already uses that folder. Pick another one or turn on Own folder", p.name));
            }
        }
        let id = radix36(jiff::Timestamp::now().as_nanosecond() as u128);
        c.playlists.push(Playlist {
            id: id.clone(),
            url: raw.clone(),
            service: svc.into(),
            root: root.clone(),
            name: "Loading…".into(),
            dir: if flat { ".".into() } else { String::new() },
            ..Default::default()
        });
        c.last_root = root.clone();
        c.last_flat = flat;
        save_config(&c);
        id
    };
    logf!("Added {} playlist {} → {}", svc_name(svc), raw, root);
    push_state();
    let i2 = id.clone();
    let j = crate::doze::job();
    std::thread::spawn(move || {
        let _j = j;
        sync::check_playlist(&i2)
    });
    Ok(Some(json!({"id": id})))
}

fn radix36(mut n: u128) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut s = Vec::new();
    while n > 0 {
        s.push(D[(n % 36) as usize]);
        n /= 36;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

fn remove(b: &Body) -> Result<(), String> {
    let id = bstr(b, "id");
    let del = bbool(b, "deleteFiles");
    let p = {
        let mut c = cfg();
        let p = c.playlists.iter().find(|p| p.id == id).cloned().ok_or("unknown playlist")?;
        if p.state == "syncing" || p.state == "moving" {
            return Err("wait until the sync has finished".into());
        }
        c.playlists.retain(|q| q.id != id);
        save_config(&c);
        crate::copy::changed();
        p
    };
    if let (true, Some(dir)) = (del, p.folder()) {
        // only files mp3mkr made
        let man = sync::load_manifest(&dir);
        for e in man.tracks.values() {
            let _ = std::fs::remove_file(dir.join(&e.file));
        }
        sync::delete_manifest(&dir);
        if p.dir != "." {
            let _ = std::fs::remove_file(dir.join(format!("{}.m3u8", crate::names::sanitize(&p.dir)))); // left by older versions
            let _ = std::fs::remove_dir(&dir); // only if empty
        }
        logf!("Removed {} and its files", p.name);
    }
    push_state();
    Ok(())
}

static RE_HHMM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([01]\d|2[0-3]):[0-5]\d$").unwrap());

fn settings(b: &Body) -> Result<(), String> {
    let old = cur();
    let mut v = serde_json::to_value(&old).unwrap();
    for (k, x) in b {
        if v.get(k).is_some() {
            v[k] = x.clone();
        }
    }
    let mut s: Settings = serde_json::from_value(v).map_err(|e| e.to_string())?;
    if s.theme != "light" && s.theme != "dark" {
        s.theme.clear();
    }
    if s.every_min < 0 || s.every_min > 24 * 60 {
        return Err("pick between 1 and 1440 minutes".into());
    }
    if !s.daily_at.is_empty() && !RE_HHMM.is_match(&s.daily_at) {
        return Err("time of day must look like 07:30".into());
    }
    if !["", "320", "192", "128"].contains(&s.quality.as_str()) {
        return Err("unknown quality".into());
    }
    if ![0, 500, 600, 1000].contains(&s.cover_px) {
        return Err("unknown cover size".into());
    }
    if s.workers < 0 || s.workers > 8 {
        return Err("pick 1 to 8 downloads at once".into());
    }
    s.naming = s.naming.trim().to_string();
    check_template(&s.naming)?;
    let hex = |c: &str| c.len() == 7 && c.starts_with('#') && c[1..].chars().all(|x| x.is_ascii_hexdigit());
    if s.palettes.len() > 30 {
        return Err("at most 30 own palettes".into());
    }
    for p in &mut s.palettes {
        p.name = p.name.trim().chars().take(30).collect();
        if p.id.is_empty() || p.id.len() > 40 || !hex(&p.a) || !hex(&p.b) {
            return Err("a palette needs two colours like #5b4ff5".into());
        }
    }
    if s.palette.len() > 40 {
        return Err("unknown palette".into());
    }
    s.copy_to = s.copy_to.trim().to_string();
    if !s.copy_to.is_empty() && !Path::new(&s.copy_to).is_absolute() {
        return Err("type the whole path of the folder to copy to".into());
    }
    if s.start_at_login != old.start_at_login {
        if let Err(e) = platform::set_autostart(s.start_at_login) {
            logf!("could not change start at login: {e}");
            s.start_at_login = false;
            toast("Could not turn on start at login here");
        }
    }
    {
        let mut c = cfg();
        *c.settings() = s.clone();
        if s.daily_at != old.daily_at {
            c.last_daily.clear(); // a new time today still counts
            if !s.daily_at.is_empty() && hhmm_now() >= s.daily_at {
                c.last_daily = today(); // already past: from tomorrow
            }
        }
        save_config(&c);
    }
    if s.plain != old.plain {
        // the names first, then the titles in the files
        std::thread::spawn(|| {
            sync::rename_all();
            crate::extras::repair_all();
        });
    } else {
        if s.naming != old.naming {
            std::thread::spawn(sync::rename_all);
        }
        if (s.lyrics && !old.lyrics) || s.level != old.level {
            std::thread::spawn(crate::extras::repair_all);
        }
    }
    log_settings_change(&old, &s);
    push_state();
    Ok(())
}

fn log_settings_change(old: &Settings, new: &Settings) {
    let (a, b) = (serde_json::to_value(old).unwrap(), serde_json::to_value(new).unwrap());
    let show = |v: Option<&Value>| match v {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    };
    let mut parts: Vec<String> = Vec::new();
    if let Value::Object(m) = &b {
        for (k, v) in m {
            if a.get(k) != Some(v) {
                parts.push(format!("{k} {} → {}", show(a.get(k)), show(Some(v))));
            }
        }
    }
    parts.sort();
    if !parts.is_empty() {
        logf!("Settings changed: {}", parts.join(", "));
    }
}

/// Says how many of a playlist's songs are there, after a check that was asked for.
fn tell_downloads(id: &str) {
    let Some(p) = cfg().playlists.iter().find(|p| p.id == id).cloned() else { return };
    if p.error.is_empty() && p.state.is_empty() {
        let rows = all_songs(&p, p.folder().as_deref());
        let here = rows.iter().filter(|r| r.get("file").is_some()).count();
        let lost = rows.iter().filter(|r| r["lost"] == true).count();
        let mut s = match rows.len() - here - lost {
            0 => format!("{}: all {} songs are downloaded", p.name, here),
            n => format!("{}: {here} of {} songs are downloaded, {n} not", p.name, rows.len() - lost),
        };
        if lost > 0 {
            s += &format!(". {lost} {} taken off {}", if lost == 1 { "was" } else { "were" }, svc_name(&p.service));
        }
        toast(&s);
    }
}

/// Every song of a playlist in its order: "file" when it is downloaded, "why" when it
/// failed, "lost" when the service took it away (those come last).
fn all_songs(p: &Playlist, dir: Option<&Path>) -> Vec<Value> {
    let man = dir.map(sync::load_manifest).unwrap_or_default();
    let here = |e: &MEntry| dir.map(|d| sync::on_disk(&d.join(&e.file))).unwrap_or(false);
    let failed = p.failed.clone().unwrap_or_default();
    let why = |artist: &str, title: &str| {
        let label = format!("{artist} - {title}: ");
        let f = failed.iter().find_map(|f| f.strip_prefix(&label)).or_else(|| failed.iter().find(|f| f.contains(title)).and_then(|f| f.split_once(": ")).map(|x| x.1));
        f.unwrap_or("").trim_start_matches("download: ").to_string()
    };
    let saved = |e: &MEntry| json!({"title": e.title, "artist": e.artist, "dur": e.dur, "file": e.file});
    let missing = |title: &str, artist: &str, dur: i64| json!({"title": title, "artist": artist, "dur": dur, "why": why(artist, title)});
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let list = sync::LISTS.lock().unwrap().get(&p.id).cloned();
    if let Some(l) = &list {
        for (id, title, artist, dur) in &l.songs {
            seen.insert(id.clone());
            out.push(match man.tracks.get(id).filter(|e| here(e)) {
                Some(e) => saved(e),
                None => missing(title, artist, *dur),
            });
        }
    }
    // not read since the start: what was saved, then what was missing the last time.
    // Also songs the service took away: their files stay
    for id in man.order.iter().chain(man.tracks.keys()) {
        if let Some(e) = man.tracks.get(id).filter(|e| seen.insert(id.clone()) && here(e)) {
            let mut x = saved(e);
            if list.as_ref().is_some_and(|l| !l.lost.contains(id)) {
                x["why"] = json!("left the playlist");
            }
            out.push(x);
        }
    }
    if let Some(l) = &list {
        for id in l.lost.iter().filter(|i| !seen.contains(*i)) {
            let id = sources::base_id(id);
            let x = crate::lost::get(id).unwrap_or_default();
            let title = if x.title.is_empty() { format!("youtu.be/{id}") } else { x.title };
            let why = if x.why.is_empty() { format!("taken off {}", svc_name(&p.service)) } else { x.why };
            out.push(json!({"title": title, "artist": x.artist, "dur": 0, "why": why, "lost": true}));
        }
    } else {
        for x in p.pending.iter().flatten() {
            let (artist, title) = x.split_once(" - ").unwrap_or(("", x));
            out.push(missing(title, artist, 0));
        }
    }
    out
}

fn tracks(b: &Body) -> Result<Value, String> {
    let id = bstr(b, "id");
    if id.is_empty() {
        // every song of every playlist, with the playlist's name
        let ps = cfg().playlists.clone();
        let mut all = Vec::new();
        for p in &ps {
            for mut x in all_songs(p, p.folder().as_deref()) {
                x["list"] = json!(p.name);
                all.push(x);
            }
        }
        return Ok(json!({"all": all}));
    }
    let p = cfg().playlists.iter().find(|p| p.id == id).cloned().ok_or("unknown playlist")?;
    let mut rows = Vec::new();
    let mut old = 0;
    let dir = p.folder();
    if let Some(dir) = &dir {
        let man = sync::load_manifest(dir);
        let on_disk = |f: &str| dir.join(f).exists(); // only files really there
        old = man.tracks.values().filter(|e| sync::old_sound(dir, e)).count();
        let mut seen = std::collections::HashSet::new();
        for tid in &man.order {
            if let Some(e) = man.tracks.get(tid) {
                if on_disk(&e.file) && seen.insert(e.file.clone()) {
                    rows.push(json!({"title": e.title, "artist": e.artist, "file": e.file, "dur": e.dur}));
                }
            }
        }
        for e in man.tracks.values() {
            if !seen.contains(&e.file) && on_disk(&e.file) {
                seen.insert(e.file.clone());
                rows.push(json!({"title": e.title, "artist": e.artist, "file": e.file, "dur": e.dur}));
            }
        }
    }
    Ok(json!({
        "all": all_songs(&p, dir.as_deref()),
        "tracks": if rows.is_empty() { Value::Null } else { Value::Array(rows) },
        "pending": p.pending, "gone": p.gone, "failed": p.failed, "oldSound": old,
        "path": dir.map(|d| d.to_string_lossy().into_owned()).unwrap_or_default(),
    }))
}

fn list_dir(p: &str) -> Result<Value, String> {
    let p = if p.is_empty() {
        if crate::is_android() {
            platform::PHONE_STORAGE.to_string()
        } else {
            platform::home().to_string_lossy().into_owned()
        }
    } else {
        p.to_string()
    };
    let p = clean(Path::new(&p));
    let mut dirs: Vec<String> = std::fs::read_dir(&p)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir() || (t.is_symlink() && e.path().is_dir())).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    dirs.sort_by_key(|d| d.to_lowercase());
    let parent = p.parent().map(|x| x.to_path_buf()).unwrap_or_else(|| p.clone());
    Ok(json!({
        "path": p.to_string_lossy(),
        "parent": parent.to_string_lossy(),
        "dirs": dirs,
        "sep": std::path::MAIN_SEPARATOR.to_string(),
    }))
}

/// The cover inside one of a playlist's songs, for the song list.
pub fn art(id: &str, file: &str) -> Option<(String, Vec<u8>)> {
    let dir = cfg().playlists.iter().find(|p| p.id == id).and_then(|p| p.folder())?;
    // only files mp3mkr made for this playlist
    if !sync::load_manifest(&dir).tracks.values().any(|e| e.file == file) {
        return None;
    }
    embedded_cover(&dir.join(file))
}

/// Reads the picture (APIC frame) of an MP3 file's ID3v2 tag.
pub fn embedded_cover(path: &Path) -> Option<(String, Vec<u8>)> {
    use std::io::Read;
    let syncsafe = |b: &[u8]| b.iter().fold(0usize, |a, &x| (a << 7) | (x & 0x7f) as usize);
    let mut f = std::fs::File::open(path).ok()?;
    let mut h = [0u8; 10];
    f.read_exact(&mut h).ok()?;
    if &h[..3] != b"ID3" || !(2..=4).contains(&h[3]) || h[3] == 2 {
        return None;
    }
    let ver = h[3];
    let size = syncsafe(&h[6..10]);
    if size > 32 << 20 {
        return None;
    }
    let mut tag = vec![0; size];
    f.read_exact(&mut tag).ok()?;
    let mut i = 0;
    while i + 10 <= tag.len() && tag[i] != 0 {
        let sz = if ver == 4 { syncsafe(&tag[i + 4..i + 8]) } else { u32::from_be_bytes(tag[i + 4..i + 8].try_into().ok()?) as usize };
        let (start, end) = (i + 10, i + 10 + sz);
        if end > tag.len() {
            return None;
        }
        if &tag[i..i + 4] == b"APIC" {
            let b = &tag[start..end];
            let enc = *b.first()?;
            let mime_end = 1 + b[1..].iter().position(|&c| c == 0)?;
            let mime = String::from_utf8_lossy(&b[1..mime_end]).to_string();
            let mut j = mime_end + 2; // the end of the type, then the picture kind
            if enc == 1 || enc == 2 {
                while j + 1 < b.len() && (b[j] != 0 || b[j + 1] != 0) {
                    j += 2;
                }
                j += 2;
            } else {
                while j < b.len() && b[j] != 0 {
                    j += 1;
                }
                j += 1;
            }
            let mime = if mime.contains('/') { mime } else { "image/jpeg".into() };
            return (j < b.len()).then(|| (mime, b[j..].to_vec()));
        }
        i = end;
    }
    None
}

/// The songs saved last (newest first), each with a cover no other one has, for the
/// pictures on the page. "i" counts all songs, also the ones left out.
pub fn recent(n: usize) -> Value {
    let ps: Vec<(String, std::path::PathBuf)> = cfg().playlists.iter().filter_map(|p| p.folder().map(|f| (p.id.clone(), f))).collect();
    let mut all = Vec::new();
    for (id, dir) in ps {
        for e in sync::load_manifest(&dir).tracks.into_values() {
            let path = dir.join(&e.file);
            if let Ok(t) = std::fs::metadata(&path).and_then(|m| m.modified()) {
                all.push((t, id.clone(), path, e));
            }
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let (mut songs, mut pics) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let mut out = Vec::new();
    for (_, id, path, e) in all {
        if out.len() >= n {
            break;
        }
        if !songs.insert(format!("{}|{}", e.artist, e.title)) {
            continue; // the same song in another playlist
        }
        let i = songs.len() - 1;
        if let Some(h) = crate::covers::picture_hash(&path) {
            if pics.insert(h) {
                out.push(json!({"id": id, "file": e.file, "title": e.title, "artist": e.artist, "i": i, "h": format!("{h:x}")}));
            }
        }
    }
    Value::Array(out)
}
