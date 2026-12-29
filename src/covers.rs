//! Covers: where a song's picture comes from when the usual place has none, and
//! giving one to songs that were saved without.

use crate::sources;
use crate::state::*;
use crate::sync::{load_manifest, save_manifest, RENAME_MU};
use crate::{net, platform, tools};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::SystemTime;

/// Goes up when a song got a cover, so the page loads the pictures again.
pub static CHANGED: AtomicI64 = AtomicI64::new(0);

/// Whether these bytes are a picture (and not, say, an error page).
pub fn is_picture(b: &[u8]) -> bool {
    b.len() >= 100
        && (b.starts_with(&[0xff, 0xd8, 0xff])
            || b.starts_with(b"\x89PNG\r\n")
            || b.starts_with(b"GIF8")
            || (b.starts_with(b"RIFF") && &b[8..12] == b"WEBP"))
}

/// Downloads a picture; YouTube's older videos only have a smaller one.
pub fn fetch(u: &str) -> Option<Vec<u8>> {
    if u.is_empty() {
        return None;
    }
    if let Some(b) = net::get(u, &[]).ok().filter(|b| is_picture(b)) {
        return Some(b);
    }
    let other = if let Some(base) = u.strip_suffix("hq720.jpg") {
        format!("{base}mqdefault.jpg")
    } else if u.contains("1000x1000bb") {
        u.replace("1000x1000bb", "600x600bb")
    } else {
        return None;
    };
    net::get(&other, &[]).ok().filter(|b| is_picture(b))
}

/// Other places for a song's cover: Deezer, iTunes, then the video's own picture.
pub fn search(t: &Track) -> Option<Vec<u8>> {
    let mut c = Track { cover: String::new(), ..t.clone() };
    c.exact = false;
    if !sources::enrich_deezer(&mut c, false) || c.cover.is_empty() {
        sources::enrich_search(&mut c, false);
    }
    if c.cover != t.cover {
        if let Some(b) = fetch(&c.cover) {
            return Some(b);
        }
    }
    if t.ytid.is_empty() || t.ytid.starts_with("sc:") {
        return None;
    }
    fetch(&format!("https://i.ytimg.com/vi/{}/hq720.jpg", t.ytid))
}

/// The rules a saved song's cover followed. Below this, the cover and the album may be
/// those of another record with the same song (a party mix, for example).
pub const RULES: i64 = 1;

/// Gives every saved song of the playlist the cover the service shows: songs without
/// one, and songs from before the covers came from the service itself.
/// Each song is tried once per start.
pub fn repair(id: &str, dir: &Path, tracks: &[Track]) {
    static TRIED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
    let Some(service) = cfg().find(id).map(|p| p.service.clone()) else { return };
    let man = load_manifest(dir);
    let mut seen = HashSet::new();
    let todo: Vec<(Track, String, bool)> = tracks
        .iter()
        .filter(|t| seen.insert(t.id.clone()))
        .filter_map(|t| {
            let e = man.tracks.get(&t.id)?;
            let p = dir.join(&e.file);
            // Apple's covers always came with the song
            let old = e.c < RULES && (service == "spotify" || (service == "youtube" && t.exact));
            if !p.is_file() || (!old && picture_hash(&p).is_some()) {
                return None;
            }
            let t = Track { ytid: e.yt.clone(), ..t.clone() };
            TRIED.lock().unwrap().insert(p).then(|| (t, e.file.clone(), old))
        })
        .collect();
    if todo.is_empty() || tools::wait().is_err() {
        return;
    }
    logf!("Looking at the covers of {} song(s) in {}", todo.len(), dir.display());
    let state = || cfg().find(id).map(|p| p.state.clone());
    let before = state();
    let pics: Mutex<HashMap<String, Vec<u8>>> = Default::default(); // songs of one album share it
    let n = AtomicI64::new(0);
    let next = Mutex::new(todo.into_iter());
    let busy = std::sync::atomic::AtomicBool::new(false);
    let one = |mut t: Track, file: String, old: bool| {
        if old {
            sources::enrich(&mut t, &service);
            if !t.exact {
                return; // the service did not answer: next time
            }
        }
        let known = pics.lock().unwrap().get(&t.cover).cloned();
        let jpg = match known {
            Some(j) => Ok(j),
            None => match fetch(&t.cover).or_else(|| if old { None } else { search(&t) }) {
                Some(p) => to_jpeg(&p),
                None => Err("no picture found".into()),
            },
        };
        let res = jpg.and_then(|jpg| {
            pics.lock().unwrap().insert(t.cover.clone(), jpg.clone());
            // renaming, moving or a sync that started must not happen at the same time
            let _g = RENAME_MU.lock().unwrap();
            let now = state();
            let mut man = load_manifest(dir);
            let here = man.tracks.get(&t.id).map(|e| e.file == file).unwrap_or(false);
            if now.is_none() || (now != before && now.as_deref() != Some("")) || !here {
                TRIED.lock().unwrap().remove(&dir.join(&file));
                busy.store(true, Ordering::SeqCst);
                return Err("the playlist is busy, trying again later".to_string());
            }
            let path = dir.join(&file);
            if !old {
                return embed(&path, &jpg);
            }
            let e = man.tracks.get_mut(&t.id).unwrap();
            if !t.album.is_empty() {
                set_tags(&path, &album_tags(&t), &jpg)?;
                (e.album, e.album_artist, e.genre, e.year) = Default::default();
                (e.track_no, e.disc_no) = (0, 0);
                crate::names::merge_meta(e, &t);
            } else {
                embed(&path, &jpg)?;
            }
            e.c = RULES;
            save_manifest(dir, &mut man);
            Ok(())
        });
        match res {
            Ok(()) => {
                if n.fetch_add(1, Ordering::SeqCst) % 12 == 11 {
                    CHANGED.fetch_add(1, Ordering::SeqCst);
                    push_state();
                }
            }
            Err(e) => logf!("  could not change the cover of {} - {}: {e}", t.artist, t.title),
        }
    };
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let job = next.lock().unwrap().next();
                let Some((t, file, old)) = job else { return };
                if quitting() || busy.load(Ordering::SeqCst) {
                    TRIED.lock().unwrap().remove(&dir.join(&file));
                    continue;
                }
                one(t, file, old);
            });
        }
    });
    let n = n.into_inner();
    if n > 0 {
        logf!("  {n} cover(s) set to the ones {} shows", sources::svc_name(&service));
        CHANGED.fetch_add(1, Ordering::SeqCst);
        platform::media_scan(dir);
        push_state();
    }
}

/// The tags that depend on which record a song is from.
fn album_tags(t: &Track) -> Vec<(&'static str, String)> {
    let of = |n: i64, all: i64| match (n, all) {
        (0, _) => String::new(),
        // also a count below the number: the services' records differ at times
        (n, all) if all < n => n.to_string(),
        (n, all) => format!("{n}/{all}"),
    };
    let mut v = vec![
        ("TPE1", t.artist.clone()),
        ("TALB", t.album.clone()),
        ("TPE2", t.album_artist.clone()),
        ("TRCK", of(t.track_no, t.track_count)),
        ("TPOS", of(t.disc_no, t.disc_count)),
        ("TYER", t.year.clone()),
        ("TDRC", String::new()),
        ("TCON", t.genre.clone()),
    ];
    if !t.title.is_empty() {
        v.push(("TIT2", crate::names::shown_title(&t.title)));
    }
    v
}

/// A square baseline JPEG in the size chosen in the settings.
fn to_jpeg(pic: &[u8]) -> Result<Vec<u8>, String> {
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let name: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let (src, out) = (std::env::temp_dir().join(format!("mp3mkr-{name}.cover")), std::env::temp_dir().join(format!("mp3mkr-{name}.jpg")));
    std::fs::write(&src, pic).map_err(|e| e.to_string())?;
    let px = cur().cover_px();
    let a: Vec<String> = [
        "-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", &src.to_string_lossy(), "-frames:v", "1", "-c:v", "mjpeg", "-q:v", "2",
        "-pix_fmt", "yuvj420p", "-vf", &format!("crop='min(iw,ih)':'min(iw,ih)',scale={px}:{px}:flags=lanczos"), "-f", "image2", "-update", "1",
        &out.to_string_lossy(),
    ]
    .map(String::from)
    .to_vec();
    let res = tools::run_tool(&tools::ffmpeg(), &a).and_then(|_| std::fs::read(&out).map_err(|e| e.to_string()));
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&out);
    res.and_then(|b| if is_picture(&b) { Ok(b) } else { Err("no picture came out".into()) })
}

/// Puts a JPEG into an MP3's tag. The sound, the other tags and the file's date stay as they are.
pub fn embed(path: &Path, jpg: &[u8]) -> Result<(), String> {
    set_tags(path, &[], jpg)
}

/// The same with some text tags, which replace the ones there (an empty one only goes).
fn set_tags(path: &Path, texts: &[(&str, String)], jpg: &[u8]) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    replace_file(path, &with_tags(&data, texts, Some(jpg), &[])?)
}

/// Puts a song's words into its MP3 (an USLT frame), in place of the ones there.
pub fn put_lyrics(path: &Path, text: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let ver = if data.starts_with(b"ID3\x04") { 4 } else { 3 };
    let body: Vec<u8> = if ver == 4 {
        [&[3u8][..], b"eng\0", text.as_bytes()].concat()
    } else {
        // UTF-16 with a byte order mark: an empty description, then the words
        let mut b = vec![1u8, b'e', b'n', b'g', 0xff, 0xfe, 0, 0, 0xff, 0xfe];
        b.extend(text.encode_utf16().flat_map(|u| u.to_le_bytes()));
        b
    };
    replace_file(path, &with_tags(&data, &[], None, &[("USLT", body)])?)
}

/// Gives a song's MP3 another title (its ID3v2 tag, and the old ID3v1 one at the end).
pub fn put_title(path: &Path, title: &str) -> Result<(), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut new = with_tags(&data, &[("TIT2", title.to_string())], None, &[])?;
    let n = new.len();
    if n >= 128 && &new[n - 128..n - 125] == b"TAG" {
        // 30 letters of Latin-1, the rest zero
        let mut v1 = [0u8; 30];
        for (k, ch) in title.chars().filter(|c| (*c as u32) < 256).take(30).enumerate() {
            v1[k] = ch as u8;
        }
        new[n - 125..n - 95].copy_from_slice(&v1);
    }
    replace_file(path, &new)
}

/// Writes a file anew: next to it first, then in its place. Its date stays.
pub fn replace_file(path: &Path, new: &[u8]) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let name: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = path.with_file_name(format!(".partial-{name}.mp3"));
    let write = || -> std::io::Result<()> {
        std::fs::write(&tmp, new)?;
        // best effort: some file systems (phones) allow neither
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
        if let (Ok(t), Ok(f)) = (meta.modified(), std::fs::File::options().write(true).open(&tmp)) {
            let _ = f.set_modified(t);
        }
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/// The MP3 with these tags in place of the ones there: text frames, the picture (or the
/// one there stays) and other frames as they are made.
fn with_tags(data: &[u8], texts: &[(&str, String)], jpg: Option<&[u8]>, raw: &[(&str, Vec<u8>)]) -> Result<Vec<u8>, String> {
    let syncsafe = |n: usize| [(n >> 21 & 0x7f) as u8, (n >> 14 & 0x7f) as u8, (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8];
    let un = |b: &[u8]| b.iter().fold(0usize, |a, &x| (a << 7) | (x & 0x7f) as usize);
    let (mut ver, mut frames, mut sound) = (3u8, Vec::new(), data);
    if data.len() >= 10 && &data[..3] == b"ID3" {
        ver = data[3];
        if !(3..=4).contains(&ver) || data[5] != 0 {
            return Err("this kind of tag cannot be changed".into());
        }
        let end = 10 + un(&data[6..10]);
        if end > data.len() {
            return Err("the tag is damaged".into());
        }
        let tag = &data[10..end];
        let mut i = 0;
        while i + 10 <= tag.len() && tag[i] != 0 {
            let n = if ver == 4 { un(&tag[i + 4..i + 8]) } else { u32::from_be_bytes(tag[i + 4..i + 8].try_into().unwrap()) as usize };
            if i + 10 + n > tag.len() {
                return Err("the tag is damaged".into());
            }
            let id = &tag[i..i + 4];
            if !(id == b"APIC" && jpg.is_some()) && !texts.iter().any(|(k, _)| k.as_bytes() == id) && !raw.iter().any(|(k, _)| k.as_bytes() == id) {
                frames.extend_from_slice(&tag[i..i + 10 + n]);
            }
            i += 10 + n;
        }
        sound = &data[end..];
    }
    let size_of = |n: usize| if ver == 4 { syncsafe(n) } else { (n as u32).to_be_bytes() };
    for (id, text) in texts.iter().filter(|(_, x)| !x.is_empty()) {
        let id = if ver == 4 && *id == "TYER" { "TDRC" } else { id };
        let body: Vec<u8> = if ver == 4 {
            [&[3u8][..], text.as_bytes()].concat()
        } else {
            [1u8, 0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(|u| u.to_le_bytes())).collect()
        };
        frames.extend_from_slice(id.as_bytes());
        frames.extend_from_slice(&size_of(body.len()));
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&body);
    }
    for (id, body) in raw {
        frames.extend_from_slice(id.as_bytes());
        frames.extend_from_slice(&size_of(body.len()));
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(body);
    }
    if let Some(jpg) = jpg {
        let mut pic = b"\0image/jpeg\0\x03\0".to_vec();
        pic.extend_from_slice(jpg);
        frames.extend_from_slice(b"APIC");
        frames.extend_from_slice(&size_of(pic.len()));
        frames.extend_from_slice(&[0, 0]);
        frames.extend_from_slice(&pic);
    }
    let size = frames.len();
    if size >= 1 << 28 {
        return Err("the picture is too big".into());
    }
    let mut out = Vec::with_capacity(10 + size + sound.len());
    out.extend_from_slice(&[b'I', b'D', b'3', ver, 0, 0]);
    out.extend_from_slice(&syncsafe(size));
    out.extend_from_slice(&frames);
    out.extend_from_slice(sound);
    // the short old-style tag at the end names the album too
    let at = out.len().saturating_sub(128);
    if !texts.is_empty() && sound.len() > 128 && &out[at..at + 3] == b"TAG" {
        let mut put = |id: &str, from: usize, len: usize| {
            if let Some((_, x)) = texts.iter().find(|(k, _)| *k == id) {
                let mut b: Vec<u8> = x.chars().map(|c| if (c as u32) < 256 { c as u32 as u8 } else { b'?' }).take(len).collect();
                b.resize(len, 0);
                out[at + from..at + from + len].copy_from_slice(&b);
            }
        };
        put("TIT2", 3, 30);
        put("TPE1", 33, 30);
        put("TALB", 63, 30);
        put("TYER", 93, 4);
        if out[at + 125] == 0 {
            let no = texts.iter().find(|(k, _)| *k == "TRCK").and_then(|(_, x)| x.split('/').next()?.parse().ok());
            out[at + 126] = no.unwrap_or(0);
        }
    }
    Ok(out)
}

/// A number that is the same for the same picture; None without one. Remembered
/// until the file changes.
pub fn picture_hash(path: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    type Seen = HashMap<PathBuf, ((SystemTime, u64), Option<u64>)>;
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Default::default);
    let m = std::fs::metadata(path).ok()?;
    let key = (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len());
    if let Some((k, h)) = SEEN.lock().unwrap().get(path) {
        if *k == key {
            return *h;
        }
    }
    let h = crate::api::embedded_cover(path).map(|(_, b)| {
        let mut s = std::collections::hash_map::DefaultHasher::new();
        b.hash(&mut s);
        s.finish()
    });
    SEEN.lock().unwrap().insert(path.to_path_buf(), (key, h));
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpg(n: u8) -> Vec<u8> {
        let mut v = vec![0xff, 0xd8, 0xff, 0xe0];
        v.extend(vec![n; 5000]);
        v
    }

    #[test]
    fn cover_goes_in_and_the_rest_stays() {
        let sound = [vec![0xff, 0xfb, 0x90, 0x00], vec![7u8; 3000]].concat();
        for ver in [3u8, 4] {
            // one text frame and some padding
            let mut tag = b"TIT2\0\0\0\x04\0\0\0abc".to_vec();
            let frame = tag.clone();
            tag.extend([0u8; 40]);
            let mut mp3 = vec![b'I', b'D', b'3', ver, 0, 0, 0, 0, 0, tag.len() as u8];
            mp3.extend(&tag);
            mp3.extend(&sound);
            let dir = std::env::temp_dir().join(format!("mp3mkr-test-cover{ver}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = dir.join("a.mp3");
            std::fs::write(&p, &mp3).unwrap();
            let old = SystemTime::now() - std::time::Duration::from_secs(86400);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
            assert_eq!(picture_hash(&p), None);
            embed(&p, &jpg(1)).unwrap();
            assert_eq!(crate::api::embedded_cover(&p).unwrap(), ("image/jpeg".to_string(), jpg(1)));
            assert!(picture_hash(&p).is_some());
            let b = std::fs::read(&p).unwrap();
            assert!(b.ends_with(&sound) && b[10..].starts_with(&frame));
            let age = std::fs::metadata(&p).unwrap().modified().unwrap().elapsed().unwrap().as_secs();
            assert!(age > 86000, "the date stays");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // no tag at all
        let b = with_tags(&sound, &[], Some(&jpg(2)), &[]).unwrap();
        assert!(b.starts_with(b"ID3\x03") && b.ends_with(&sound));
        // tags that are left alone: 2.2, flags, cut off
        assert!(with_tags(b"ID3\x02\0\0\0\0\0\0", &[], Some(&jpg(1)), &[]).is_err());
        assert!(with_tags(b"ID3\x03\0\x80\0\0\0\0", &[], Some(&jpg(1)), &[]).is_err());
        assert!(with_tags(b"ID3\x03\0\0\0\0\x10\0", &[], Some(&jpg(1)), &[]).is_err());
    }

    #[test]
    fn another_album_replaces_the_wrong_one() {
        let mut end = b"TAG".to_vec();
        end.resize(128, 0);
        end[63..72].copy_from_slice(b"Pop Party");
        let sound = [vec![0xff, 0xfb, 0x90, 0x00], vec![7u8; 900], end].concat();
        for ver in [3u8, 4] {
            let mut mp3 = vec![b'I', b'D', b'3', ver, 0, 0, 0, 0, 0, 28];
            mp3.extend(b"TIT2\0\0\0\x04\0\0\0abcTALB\0\0\0\x04\0\0\0Pop");
            mp3.extend(&sound);
            let t = Track { album: "Когда".into(), artist: "Söng".into(), year: "2011".into(), track_no: 5, track_count: 12, ..Default::default() };
            let one = with_tags(&mp3, &album_tags(&t), Some(&jpg(1)), &[]).unwrap();
            let two = with_tags(&one, &album_tags(&t), Some(&jpg(2)), &[]).unwrap();
            assert_eq!(one.len(), two.len(), "nothing piles up");
            let p = std::env::temp_dir().join(format!("mp3mkr-test-album{ver}-{}.mp3", std::process::id()));
            std::fs::write(&p, &two).unwrap();
            let tags = crate::names::read_id3(&p).unwrap();
            assert_eq!(crate::api::embedded_cover(&p).unwrap().1, jpg(2));
            std::fs::remove_file(&p).unwrap();
            assert_eq!((tags["TIT2"].as_str(), tags["TALB"].as_str(), tags["TPE1"].as_str(), tags["TRCK"].as_str()), ("abc", "Когда", "Söng", "5/12"));
            assert_eq!(tags[if ver == 4 { "TDRC" } else { "TYER" }], "2011");
            let z = &two[two.len() - 128..];
            assert!(z.starts_with(b"TAG") && z[63..69] == *b"?????\0" && z[93..97] == *b"2011" && z[126] == 5);
        }
    }

    #[test]
    fn track_numbers() {
        let trck = |n, all| album_tags(&Track { track_no: n, track_count: all, ..Default::default() }).into_iter().find(|x| x.0 == "TRCK").unwrap().1;
        assert_eq!((trck(5, 12), trck(5, 0), trck(11, 10), trck(0, 10)), ("5/12".into(), "5".into(), "11".into(), String::new()));
    }

    #[test]
    fn pictures() {
        assert!(is_picture(&jpg(0)));
        assert!(!is_picture(&[b'<'; 500]));
        assert!(!is_picture(b"\xff\xd8\xff"));
    }
}
