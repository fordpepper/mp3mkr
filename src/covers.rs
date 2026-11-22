//! Covers: where a song's picture comes from when the usual place has none, and
//! giving one to songs that were saved without.

use crate::sources;
use crate::state::*;
use crate::sync::{load_manifest, RENAME_MU};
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
    if !sources::enrich_deezer(&mut c, false) || c.cover.is_empty() {
        sources::enrich_search(&mut c, false);
    }
    if c.cover != t.cover {
        if let Some(b) = fetch(&c.cover) {
            return Some(b);
        }
    }
    if t.ytid.is_empty() {
        return None;
    }
    fetch(&format!("https://i.ytimg.com/vi/{}/hq720.jpg", t.ytid))
}

/// A cover for every song of the playlist that was saved without one.
/// Each song is tried once per start.
pub fn repair(id: &str, dir: &Path, tracks: &[Track]) {
    static TRIED: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Default::default);
    let man = load_manifest(dir);
    let mut seen = HashSet::new();
    let todo: Vec<(Track, String)> = tracks
        .iter()
        .filter(|t| seen.insert(t.id.clone()))
        .filter_map(|t| {
            let e = man.tracks.get(&t.id)?;
            let p = dir.join(&e.file);
            if !p.is_file() || picture_hash(&p).is_some() {
                return None;
            }
            let t = Track { ytid: e.yt.clone(), ..t.clone() };
            TRIED.lock().unwrap().insert(p).then(|| (t, e.file.clone()))
        })
        .collect();
    if todo.is_empty() || tools::wait().is_err() {
        return;
    }
    logf!("{} song(s) have no cover, looking for one", todo.len());
    let state = || cfg().find(id).map(|p| p.state.clone());
    let before = state();
    let mut n = 0;
    for (t, file) in todo {
        if quitting() {
            break;
        }
        let Some(pic) = fetch(&t.cover).or_else(|| search(&t)) else {
            logf!("  no cover found for {} - {}", t.artist, t.title);
            continue;
        };
        let res = to_jpeg(&pic).and_then(|jpg| {
            // renaming, moving or a sync that started must not happen at the same time
            let _g = RENAME_MU.lock().unwrap();
            let now = state();
            if now.is_none() || (now != before && now.as_deref() != Some("")) || load_manifest(dir).tracks.get(&t.id).map(|e| e.file != file).unwrap_or(true) {
                TRIED.lock().unwrap().remove(&dir.join(&file));
                return Err("the playlist is busy, trying again later".into());
            }
            embed(&dir.join(&file), &jpg)
        });
        match res {
            Ok(()) => {
                n += 1;
                logf!("  added the cover of {} - {}", t.artist, t.title);
            }
            Err(e) => logf!("  could not add the cover of {} - {}: {e}", t.artist, t.title),
        }
    }
    if n > 0 {
        CHANGED.fetch_add(1, Ordering::SeqCst);
        platform::media_scan(dir);
        push_state();
    }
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
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let new = with_cover(&data, jpg)?;
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let name: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let tmp = path.with_file_name(format!(".partial-{name}.mp3"));
    let write = || -> std::io::Result<()> {
        std::fs::write(&tmp, &new)?;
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

fn with_cover(data: &[u8], jpg: &[u8]) -> Result<Vec<u8>, String> {
    let syncsafe = |n: usize| [(n >> 21 & 0x7f) as u8, (n >> 14 & 0x7f) as u8, (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8];
    let un = |b: &[u8]| b.iter().fold(0usize, |a, &x| (a << 7) | (x & 0x7f) as usize);
    let (mut ver, mut frames, mut sound) = (3u8, &data[..0], data);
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
            i += 10 + n;
        }
        frames = &tag[..i];
        sound = &data[end..];
    }
    let mut pic = b"\0image/jpeg\0\x03\0".to_vec();
    pic.extend_from_slice(jpg);
    let size = frames.len() + 10 + pic.len();
    if size >= 1 << 28 {
        return Err("the picture is too big".into());
    }
    let mut out = Vec::with_capacity(10 + size + sound.len());
    out.extend_from_slice(&[b'I', b'D', b'3', ver, 0, 0]);
    out.extend_from_slice(&syncsafe(size));
    out.extend_from_slice(frames);
    out.extend_from_slice(b"APIC");
    out.extend_from_slice(&if ver == 4 { syncsafe(pic.len()) } else { (pic.len() as u32).to_be_bytes() });
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(&pic);
    out.extend_from_slice(sound);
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
        let b = with_cover(&sound, &jpg(2)).unwrap();
        assert!(b.starts_with(b"ID3\x03") && b.ends_with(&sound));
        // tags that are left alone: 2.2, flags, cut off
        assert!(with_cover(b"ID3\x02\0\0\0\0\0\0", &jpg(1)).is_err());
        assert!(with_cover(b"ID3\x03\0\x80\0\0\0\0", &jpg(1)).is_err());
        assert!(with_cover(b"ID3\x03\0\0\0\0\x10\0", &jpg(1)).is_err());
    }

    #[test]
    fn pictures() {
        assert!(is_picture(&jpg(0)));
        assert!(!is_picture(&[b'<'; 500]));
        assert!(!is_picture(b"\xff\xd8\xff"));
    }
}
