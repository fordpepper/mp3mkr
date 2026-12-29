//! What a song's file gets besides the sound: its words (from LRCLIB), and its
//! volume turned down to about the same as the others (when those settings are on).

use crate::state::*;
use crate::sync::{load_manifest, save_manifest, RENAME_MU};
use crate::text::similarity;
use crate::{net, tools};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

// ---------------------------------------------------------------- words

/// A song's words without times, or None when LRCLIB does not know them (or the
/// song has none).
pub fn lyrics(title: &str, artist: &str, album: &str, secs: i64) -> Option<String> {
    let ua = format!("mp3mkr {} (https://github.com/fordpepper/mp3mkr)", crate::VERSION);
    let hdr = [("User-Agent", ua.as_str()), ("Lrclib-Client", ua.as_str())];
    let q = net::query_escape;
    let artist1 = crate::text::first_artist(artist);
    let artist1 = artist1.as_str();
    // the exact song first: its name, artist and length
    let u = format!("https://lrclib.net/api/get?track_name={}&artist_name={}&album_name={}&duration={secs}", q(title), q(artist1), q(album));
    if let Some(v) = net::get_status_with(&u, &hdr).ok().filter(|(c, _)| *c == 200).and_then(|(_, b)| serde_json::from_slice::<Value>(&b).ok()) {
        if let Some(t) = words(&v) {
            return Some(t);
        }
    }
    // then the closest one found by name
    let u = format!("https://lrclib.net/api/search?track_name={}&artist_name={}", q(title), q(artist1));
    let (code, b) = net::get_status_with(&u, &hdr).ok()?;
    if code != 200 {
        return None;
    }
    let list: Value = serde_json::from_slice(&b).ok()?;
    crate::sources::arr(&list)
        .iter()
        .filter(|v| secs == 0 || (crate::sources::fl(&v["duration"]) - secs as f64).abs() <= 4.0)
        .filter(|v| similarity(&crate::sources::s(&v["trackName"]), title) >= 0.8)
        .filter(|v| {
            let a = crate::sources::s(&v["artistName"]).to_lowercase();
            let b = artist1.to_lowercase();
            a.contains(&b) || b.contains(&a)
        })
        .find_map(words)
}

/// The words of one LRCLIB answer: the plain ones, or the timed ones without the times.
fn words(v: &Value) -> Option<String> {
    if v["instrumental"] == true {
        return None;
    }
    let plain = crate::sources::s(&v["plainLyrics"]);
    let text = if !plain.trim().is_empty() { plain } else { untimed(&crate::sources::s(&v["syncedLyrics"])) };
    let text = text.lines().map(str::trim_end).collect::<Vec<_>>().join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// "[01:02.03] words" → "words".
fn untimed(s: &str) -> String {
    s.lines()
        .map(|l| {
            let mut l = l.trim();
            while l.starts_with('[') {
                match l.find(']') {
                    Some(i) => l = l[i + 1..].trim_start(),
                    None => break,
                }
            }
            l
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------- volume

/// How loud songs end up at most, in LUFS: what YouTube and Spotify play at.
const TARGET: f64 = -14.0;
/// One step of an MP3's volume, in dB.
const STEP: f64 = 1.5;

/// How loud a song is, in LUFS (integrated loudness, EBU R 128).
fn loudness(path: &Path) -> Option<f64> {
    let a: Vec<String> = [
        "-hide_banner", "-loglevel", "error", "-nostdin", "-i", &path.to_string_lossy(), "-map", "0:a:0", "-af",
        "ebur128=metadata=1,ametadata=mode=print:key=lavfi.r128.I:file=-", "-f", "null", "-",
    ]
    .map(String::from)
    .to_vec();
    let out = tools::run_tool(&tools::ffmpeg(), &a).ok()?;
    String::from_utf8_lossy(&out).lines().rev().find_map(|l| l.split_once("lavfi.r128.I=")?.1.trim().parse::<f64>().ok()).filter(|v| v.is_finite() && *v > -70.0)
}

/// The steps a song this loud is turned down by (0 or less: never up).
pub fn steps_for(lufs: f64) -> i32 {
    if lufs <= TARGET {
        return 0;
    }
    -(((lufs - TARGET) / STEP).round() as i32)
}

/// Turns an MP3 up or down by `steps` × 1.5 dB without making it anew, as mp3gain does:
/// each frame says how loud it is (its global gain), only that number changes. So the
/// sound stays exactly as it was, and turning it back gives the very same file.
/// Returns how many frames were changed.
pub fn change_gain(data: &mut [u8], steps: i32) -> Result<usize, String> {
    const RATES: [u32; 15] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const HZ: [u32; 3] = [44100, 48000, 32000];
    let mut i = 0;
    if data.len() >= 10 && data.starts_with(b"ID3") {
        let size = data[6..10].iter().fold(0usize, |a, &x| (a << 7) | (x & 0x7f) as usize);
        i = 10 + size + if data[5] & 0x10 != 0 { 10 } else { 0 };
    }
    let mut end = data.len();
    if end >= 128 && &data[end - 128..end - 125] == b"TAG" {
        end -= 128;
    }
    // the first frame: the sound starts right after the tag, or a bit later
    let header = |d: &[u8], i: usize| -> Option<(usize, usize, bool, usize)> {
        let h = d.get(i..i + 4)?;
        let (mpeg1, layer3) = ((h[1] >> 3) & 3 == 3, (h[1] >> 1) & 3 == 1);
        let (br, sr) = ((h[2] >> 4) as usize, ((h[2] >> 2) & 3) as usize);
        if h[0] != 0xff || h[1] & 0xe0 != 0xe0 || !mpeg1 || !layer3 || br == 0 || br == 15 || sr == 3 {
            return None;
        }
        let len = 144 * RATES[br] as usize * 1000 / HZ[sr] as usize + ((h[2] >> 1) & 1) as usize;
        let crc = h[1] & 1 == 0;
        let channels = if h[3] >> 6 == 3 { 1 } else { 2 };
        Some((len, channels, crc, 4 + if crc { 2 } else { 0 }))
    };
    let start = (i..end.min(i + 64 << 10)).find(|&k| header(data, k).is_some_and(|(len, ..)| k + len == end || header(data, k + len).is_some()));
    let Some(mut i) = start else { return Err("no MP3 sound found".into()) };
    let mut n = 0;
    while let Some((len, ch, crc, side_at)) = header(data, i) {
        if i + len > end {
            break;
        }
        let side = i + side_at;
        let side_len = if ch == 1 { 17 } else { 32 };
        // the first frame of a LAME file holds no sound, only its own notes ("Info")
        let info = data.get(side + side_len..side + side_len + 4).is_some_and(|t| t == b"Info" || t == b"Xing");
        if !info {
            let base = 9 + if ch == 1 { 5 } else { 3 } + 4 * ch;
            for gc in 0..2 * ch {
                let bit = base + gc * 59 + 21;
                let (b, o) = (side + bit / 8, bit % 8);
                let two = u16::from_be_bytes([data[b], data[b + 1]]);
                let g = ((two >> (8 - o)) & 0xff) as i32;
                let new = (g + steps).clamp(0, 255) as u16;
                let mask = 0xffu16 << (8 - o);
                let two = (two & !mask) | (new << (8 - o));
                data[b..b + 2].copy_from_slice(&two.to_be_bytes());
            }
            if crc {
                // a frame with a checksum: over the end of the header and the side info
                let mut c: u16 = 0xffff;
                for &byte in data[i + 2..i + 4].iter().chain(&data[side..side + side_len]) {
                    for k in (0..8).rev() {
                        let top = (c >> 15) ^ ((byte as u16 >> k) & 1);
                        c <<= 1;
                        if top == 1 {
                            c ^= 0x8005;
                        }
                    }
                }
                data[i + 4..i + 6].copy_from_slice(&c.to_be_bytes());
            }
            n += 1;
        }
        i += len;
    }
    Ok(n)
}

/// Turns a file up or down by `steps`.
fn turn(path: &Path, steps: i32) -> Result<(), String> {
    if steps == 0 {
        return Ok(());
    }
    let mut data = std::fs::read(path).map_err(|e| e.to_string())?;
    change_gain(&mut data, steps)?;
    crate::covers::replace_file(path, &data)
}

// ---------------------------------------------------------------- one song, and all of them

/// What a song's file got: the words (1: in it, 2: none known), and the volume steps.
/// Made right after a song was downloaded; `e` is its entry.
pub fn fresh(path: &Path, e: &mut MEntry, album: &str) {
    let s = cur();
    if s.lyrics {
        add_words(path, e, album);
    }
    if s.level {
        level(path, e);
    }
}

fn add_words(path: &Path, e: &mut MEntry, album: &str) {
    match lyrics(&e.title, &e.artist, album, e.dur) {
        Some(t) => match crate::covers::put_lyrics(path, &t) {
            Ok(()) => e.ly = 1,
            Err(err) => logf!("  could not put the words into {}: {err}", e.file),
        },
        None => e.ly = 2,
    }
}

fn level(path: &Path, e: &mut MEntry) {
    let Some(lufs) = loudness(path) else { return };
    let steps = steps_for(lufs);
    match turn(path, steps) {
        Ok(()) => {
            e.g = steps;
            e.lv = true;
        }
        Err(err) => logf!("  could not change the volume of {}: {err}", e.file),
    }
}

/// Gives the songs of a playlist folder what the settings ask for: the words, the
/// volume (or the volume back as it was), and the title with or without its brackets.
/// Each song is tried once per start.
pub fn repair(id: &str, dir: &Path) {
    let _j = crate::doze::job();
    static TRIED: LazyLock<Mutex<HashSet<(PathBuf, u8)>>> = LazyLock::new(Default::default);
    let s = cur();
    let man = load_manifest(dir);
    let todo: Vec<(String, MEntry, u8)> = man
        .tracks
        .iter()
        .filter_map(|(k, e)| {
            let what = match () {
                _ if s.lyrics && e.ly == 0 => 1,
                _ if s.level && !e.lv => 2,
                _ if !s.level && e.lv => 3,
                _ if e.pt != s.plain => 4,
                _ => return None,
            };
            let p = dir.join(&e.file);
            (p.is_file() && TRIED.lock().unwrap().insert((p, what))).then(|| (k.clone(), e.clone(), what))
        })
        .collect();
    if todo.is_empty() || tools::wait().is_err() {
        return;
    }
    let count = |w: u8| todo.iter().filter(|x| x.2 == w).count();
    logf!("{} song(s) in {}: {} get their words, {} their volume, {} their volume back, {} another title", todo.len(), dir.display(), count(1), count(2), count(3), count(4));
    let state = || cfg().find(id).map(|p| p.state.clone());
    let before = state();
    let next = Mutex::new(todo.into_iter());
    std::thread::scope(|sc| {
        for _ in 0..3 {
            sc.spawn(|| loop {
                let Some((k, mut e, what)) = next.lock().unwrap().next() else { return };
                if quitting() || cur() != s {
                    TRIED.lock().unwrap().remove(&(dir.join(&e.file), what));
                    continue; // the settings changed meanwhile: the next pass does it
                }
                // the slow part first, without holding anything up
                let words = if what == 1 { Some(lyrics(&e.title, &e.artist, &e.album, e.dur)) } else { None };
                let _g = RENAME_MU.lock().unwrap();
                let now = state();
                let mut man = load_manifest(dir);
                let path = dir.join(&e.file);
                let here = man.tracks.get(&k).map(|x| x.file == e.file).unwrap_or(false);
                if now.is_none() || (now != before && now.as_deref() != Some("")) || !here {
                    TRIED.lock().unwrap().remove(&(path, what));
                    continue; // busy: next time
                }
                match (what, words) {
                    (1, Some(Some(t))) => match crate::covers::put_lyrics(&path, &t) {
                        Ok(()) => e.ly = 1,
                        Err(err) => logf!("  could not put the words into {}: {err}", e.file),
                    },
                    (1, _) => e.ly = 2,
                    (2, _) => level(&path, &mut e),
                    (3, _) => match turn(&path, -e.g) {
                        Ok(()) => {
                            e.g = 0;
                            e.lv = false;
                        }
                        Err(err) => logf!("  could not turn {} back: {err}", e.file),
                    },
                    _ => {}
                }
                // the title, along with whatever else the song got (it is quick)
                if e.pt != s.plain {
                    let title = if s.plain { crate::text::plain_title(&e.title) } else { e.title.clone() };
                    match if e.title.is_empty() { Ok(()) } else { crate::covers::put_title(&path, &title) } {
                        Ok(()) => e.pt = s.plain,
                        Err(err) => logf!("  could not change the title of {}: {err}", e.file),
                    }
                }
                if let Some(x) = man.tracks.get_mut(&k) {
                    (x.ly, x.g, x.lv, x.pt) = (e.ly, e.g, e.lv, e.pt);
                }
                // done: a setting turned off and on again may need it once more
                if matches!(what, 1 if e.ly != 0) || matches!(what, 2 if e.lv) || matches!(what, 3 if !e.lv) || matches!(what, 4 if e.pt == s.plain) {
                    TRIED.lock().unwrap().remove(&(path.clone(), what));
                }
                save_manifest(dir, &mut man);
            });
        }
    });
    crate::platform::media_scan(dir);
}

/// After the settings changed: every playlist.
pub fn repair_all() {
    let ps: Vec<(String, PathBuf)> = cfg().playlists.iter().filter_map(|p| p.folder().map(|f| (p.id.clone(), f))).collect();
    for (id, dir) in ps {
        repair(&id, &dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps() {
        assert_eq!((steps_for(-20.0), steps_for(-14.0), steps_for(-13.5), steps_for(-8.0), steps_for(-5.2)), (0, 0, 0, -4, -6));
    }

    #[test]
    fn words_without_times() {
        assert_eq!(untimed("[00:12.34] Hello\n[00:15.00][00:40.00] again\n[01:00.00]"), "Hello\nagain\n");
        let v = serde_json::json!({"instrumental": false, "plainLyrics": "", "syncedLyrics": "[00:01.00] a\n[00:02.00] b"});
        assert_eq!(words(&v).unwrap(), "a\nb");
        assert_eq!(words(&serde_json::json!({"instrumental": true, "plainLyrics": "x"})), None);
    }

    /// An MP3 made by LAME: turned down and up again, it is the same file; the sound in
    /// between is the same, only quieter.
    #[test]
    fn gain_without_making_it_anew() {
        let ff = ["ffmpeg"].into_iter().find(|f| std::process::Command::new(f).arg("-version").output().is_ok());
        let Some(ff) = ff else { return };
        let dir = std::env::temp_dir().join(format!("mp3mkr-test-gain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.mp3");
        let ok = std::process::Command::new(ff)
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=3", "-ac", "2", "-c:a", "libmp3lame", "-b:a", "320k", "-id3v2_version", "3", "-write_id3v1", "1", "-y"])
            .arg(&p)
            .status()
            .unwrap();
        assert!(ok.success());
        let orig = std::fs::read(&p).unwrap();
        let mut d = orig.clone();
        let n = change_gain(&mut d, -4).unwrap();
        assert!(n > 100, "{n} frames");
        assert_ne!(d, orig);
        assert_eq!(d.len(), orig.len());
        let q = dir.join("b.mp3");
        std::fs::write(&q, &d).unwrap();
        let vol = |f: &Path| {
            let o = std::process::Command::new(ff).args(["-hide_banner", "-nostdin", "-i"]).arg(f).args(["-af", "volumedetect", "-f", "null", "-"]).output().unwrap();
            let e = String::from_utf8_lossy(&o.stderr).to_string();
            e.lines().find_map(|l| l.split_once("mean_volume: ")?.1.trim_end_matches(" dB").parse::<f64>().ok()).unwrap()
        };
        let (a, b) = (vol(&p), vol(&q));
        assert!((a - b - 6.0).abs() < 0.3, "{a} → {b}");
        change_gain(&mut d, 4).unwrap();
        assert_eq!(d, orig, "back as it was");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
