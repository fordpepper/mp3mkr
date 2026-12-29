//! A copy of every song on a USB stick or MP3 player ("copy to" in the settings):
//! made whenever its folder is there, that is when the stick is plugged in, and kept
//! like the playlists are. Only files mp3mkr copied there are ever changed or deleted.

use crate::state::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Something changed in the folders (a sync, a move, new settings): copy again.
static DIRTY: AtomicBool = AtomicBool::new(true);
static BUSY: AtomicBool = AtomicBool::new(false);
static DONE: AtomicI64 = AtomicI64::new(0);
static TODO: AtomicI64 = AtomicI64::new(0);
static TO: Mutex<String> = Mutex::new(String::new());

/// The songs changed: the stick gets them the next time it is looked at.
pub fn changed() {
    DIRTY.store(true, Ordering::SeqCst);
}

/// For the page: what is being copied.
pub fn status() -> Value {
    if !BUSY.load(Ordering::SeqCst) {
        return Value::Null;
    }
    json!({"to": *TO.lock().unwrap(), "done": DONE.load(Ordering::SeqCst), "todo": TODO.load(Ordering::SeqCst)})
}

/// The name a stick goes by: its folder, or the drive it is on.
fn name_of(to: &Path) -> String {
    let n = |p: &Path| p.file_name().map(|f| f.to_string_lossy().into_owned());
    // /run/media/me/STICK/Music → STICK
    let parent = to.parent().and_then(n).filter(|p| !["", "media", "mnt", "Volumes"].contains(&p.as_str()));
    match (n(to), parent) {
        (Some(m), Some(p)) if ["music", "musik", "mp3", "songs"].contains(&m.to_lowercase().as_str()) => p,
        (Some(m), _) => m,
        _ => to.to_string_lossy().into_owned(),
    }
}

/// Looks every few seconds whether the folder is there; copies when it just came, or
/// when something changed.
pub fn watch() {
    std::thread::Builder::new()
        .stack_size(256 << 10)
        .spawn(|| {
            let (mut was_there, mut last_to) = (false, String::new());
            while sleep_or_quit(Duration::from_secs(3)) {
                let to = cur().copy_to;
                if to != last_to {
                    last_to = to.clone();
                    was_there = false;
                }
                let there = !to.is_empty() && Path::new(&to).is_dir();
                let came = there && !was_there;
                was_there = there;
                if there && (came || DIRTY.load(Ordering::SeqCst)) && !busy_now() {
                    DIRTY.store(false, Ordering::SeqCst);
                    if let Err(e) = mirror(Path::new(&to)) {
                        logf!("copying to {to}: {e}");
                        toast(&format!("Could not copy the songs to {}: {e}", name_of(Path::new(&to))));
                    }
                }
            }
        })
        .ok();
}

/// What was copied where (by the path inside the stick): the size and the date of the
/// song, and its volume steps (a changed volume keeps both).
type Copied = BTreeMap<String, (u64, i64, i32)>;

fn list_path(to: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(to.to_string_lossy().as_bytes());
    let hex: String = h[..8].iter().map(|b| format!("{b:02x}")).collect();
    paths().cdir.join("copies").join(format!("{hex}.json"))
}

fn stamp(p: &Path, g: i32) -> Option<(u64, i64, i32)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((m.len(), t, g))
}

/// Every song that should be on the stick: where it goes there, where it is, and its volume steps.
fn wanted(to: &Path) -> BTreeMap<String, (PathBuf, i32)> {
    let mut out = BTreeMap::new();
    let ps = cfg().playlists.clone();
    let to = std::fs::canonicalize(to).unwrap_or_else(|_| to.to_path_buf());
    for p in ps {
        let Some(dir) = p.folder() else { continue };
        let real = std::fs::canonicalize(&dir).unwrap_or(dir.clone());
        if real.starts_with(&to) || to.starts_with(&real) {
            continue; // the stick's folder is this playlist's, or in it
        }
        let man = crate::sync::load_manifest(&dir);
        let sub = if p.dir == "." { String::new() } else { format!("{}/", p.dir) };
        for e in man.tracks.values() {
            let src = dir.join(&e.file);
            if crate::sync::on_disk(&src) {
                out.entry(format!("{sub}{}", e.file)).or_insert((src, e.g));
            }
        }
    }
    out
}

/// Makes the stick hold the songs: new and changed ones are copied, gone ones deleted.
fn mirror(to: &Path) -> Result<(), String> {
    let _j = crate::doze::job();
    let want = wanted(to);
    let lp = list_path(to);
    let mut had: Copied = std::fs::read(&lp).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    // copied before, and still there as it was copied
    let fine = |rel: &str, had: &Copied, (src, g): &(PathBuf, i32)| -> bool {
        let Some(&old) = had.get(rel) else { return false };
        stamp(src, *g) == Some(old) && std::fs::metadata(to.join(rel)).map(|m| m.len() == old.0).unwrap_or(false)
    };
    let todo: Vec<(&String, &(PathBuf, i32))> = want.iter().filter(|(rel, x)| !fine(rel, &had, x)).collect();
    let gone: Vec<String> = had.keys().filter(|k| !want.contains_key(*k)).cloned().collect();
    if todo.is_empty() && gone.is_empty() {
        return Ok(());
    }
    let name = name_of(to);
    *TO.lock().unwrap() = name.clone();
    DONE.store(0, Ordering::SeqCst);
    TODO.store(todo.len() as i64, Ordering::SeqCst);
    BUSY.store(true, Ordering::SeqCst);
    push_state();
    logf!("Copying to {}: {} new, {} gone", to.display(), todo.len(), gone.len());
    let save = |had: &Copied| {
        let _ = std::fs::create_dir_all(lp.parent().unwrap());
        let _ = write_atomic(&lp, &serde_json::to_vec(had).unwrap_or_default());
    };
    let res = (|| -> Result<(usize, usize), String> {
        let mut removed = 0;
        for rel in &gone {
            let p = to.join(rel);
            let ours = std::fs::metadata(&p).map(|m| Some(m.len()) == had.get(rel).map(|x| x.0)).unwrap_or(false);
            if ours && std::fs::remove_file(&p).is_ok() {
                removed += 1;
                if let Some(d) = p.parent().filter(|d| *d != to) {
                    let _ = std::fs::remove_dir(d); // only when empty
                }
            }
            had.remove(rel);
        }
        let mut copied = 0;
        for (rel, (src, g)) in &todo {
            if quitting() || !to.is_dir() {
                break; // unplugged
            }
            let dst = to.join(rel);
            let st = stamp(src, *g).ok_or("a song went away while copying")?;
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            let tmp = dst.with_extension("mp3mkr-copy");
            let r = std::fs::copy(src, &tmp).and_then(|_| std::fs::File::options().write(true).open(&tmp)?.sync_all()).and_then(|_| std::fs::rename(&tmp, &dst));
            if let Err(e) = r {
                let _ = std::fs::remove_file(&tmp);
                save(&had);
                return Err(if e.raw_os_error() == Some(28) { format!("{name} is full") } else { e.to_string() });
            }
            had.insert(rel.to_string(), st);
            copied += 1;
            DONE.store(copied as i64, Ordering::SeqCst);
            if copied % 10 == 0 {
                save(&had);
                push_state();
            }
        }
        Ok((copied, removed))
    })();
    save(&had);
    BUSY.store(false, Ordering::SeqCst);
    let (copied, removed) = res?;
    if copied < todo.len() {
        changed(); // unplugged halfway: the rest next time
        toast(&format!("{name} was unplugged: {copied} of {} songs are on it", todo.len()));
        return Ok(());
    }
    let mut s = Vec::new();
    if copied > 0 {
        s.push(format!("{copied} song{} copied", if copied == 1 { "" } else { "s" }));
    }
    if removed > 0 {
        s.push(format!("{removed} removed"));
    }
    logf!("  {} on {}", s.join(", "), to.display());
    toast(&format!("{name}: {}. It can be unplugged", s.join(", ")));
    if !window_open() {
        crate::platform::notify("Copied", &format!("{name}: {}. It can be unplugged", s.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stick_names() {
        assert_eq!(name_of(Path::new("/run/media/me/SANDISK/Music")), "SANDISK");
        assert_eq!(name_of(Path::new("/run/media/me/SANDISK")), "SANDISK");
        assert_eq!(name_of(Path::new("/media/PLAYER")), "PLAYER");
        assert_eq!(name_of(Path::new("E:\\Songs")), "E:\\Songs");
    }
}
