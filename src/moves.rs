//! Moving a playlist to another folder (Settings → Folders). Only the songs
//! mp3mkr made move; other files in the old folder stay where they are.

use crate::names::unique_name;
use crate::platform;
use crate::state::*;
use crate::sync::{delete_manifest, ensure_dir, load_manifest, save_manifest, RENAME_MU};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// A typed folder as an absolute path that exists.
pub fn clean_root(root: &str) -> Result<String, String> {
    let root = root.trim();
    if root.is_empty() {
        return Err("choose a folder first".into());
    }
    let p = if let Some(rest) = root.strip_prefix('~') {
        platform::home().join(rest.trim_start_matches(['/', '\\']))
    } else {
        PathBuf::from(root)
    };
    let p = abs(&p);
    std::fs::create_dir_all(&p).map_err(|e| format!("cannot use folder: {e}"))?;
    Ok(p.to_string_lossy().into_owned())
}

pub fn api_move(b: &Body) -> Result<(), String> {
    let id = bstr(b, "id");
    let flat = bbool(b, "flat");
    let mut raw = bstr(b, "root");
    {
        let c = cfg();
        let p = c.playlists.iter().find(|p| p.id == id).ok_or("unknown playlist")?;
        if raw.is_empty() {
            raw = p.root.clone();
        }
        if !p.state.is_empty() {
            return Err("wait until it has finished".into());
        }
    }
    let root = clean_root(&raw)?;
    let mut c = cfg();
    let p = c.playlists.iter().find(|p| p.id == id).ok_or("unknown playlist")?.clone();
    if !p.state.is_empty() {
        return Err("wait until it has finished".into());
    }
    let old_dir = p.folder();
    // the new place
    let dir = if flat {
        ".".to_string()
    } else if !p.dir.is_empty() && p.dir != "." && root == p.root {
        p.dir.clone() // already in its own folder there
    } else if !p.name.is_empty() && p.name != "Loading…" {
        let pp = c.find(&id).unwrap();
        let (r0, d0) = (pp.root.clone(), pp.dir.clone());
        pp.root = root.clone();
        pp.dir.clear();
        ensure_dir(&mut c, &id, &p.name);
        let pp = c.find(&id).unwrap();
        let d = pp.dir.clone();
        pp.root = r0;
        pp.dir = d0;
        d
    } else {
        String::new()
    };
    let new_dir = (!dir.is_empty()).then(|| clean(&Path::new(&root).join(&dir)));
    if let Some(nd) = &new_dir {
        for q in &c.playlists {
            if q.id != id && q.folder().map(|f| f == *nd).unwrap_or(false) {
                return Err(format!("{} already uses that folder. Pick another one or turn on Own folder", q.name));
            }
        }
    }
    match (&old_dir, &new_dir) {
        (Some(o), Some(n)) if o != n => {}
        _ => {
            // nothing downloaded yet (or nothing changes): just remember it
            let pp = c.find(&id).unwrap();
            pp.root = root;
            pp.dir = dir;
            save_config(&c);
            drop(c);
            push_state();
            return Ok(());
        }
    }
    let pp = c.find(&id).unwrap();
    pp.state = "moving".into();
    pp.phase = "Moving files".into();
    pp.progress.clear();
    drop(c);
    push_state();
    let (o, n) = (old_dir.unwrap(), new_dir.unwrap());
    let was_flat = p.dir == ".";
    std::thread::spawn(move || {
        let _j = crate::doze::job();
        let r = move_songs(&id, &p.name, &o, &n, was_flat);
        {
            let mut c = cfg();
            if let Some(pp) = c.find(&id) {
                pp.state.clear();
                pp.phase.clear();
                pp.progress.clear();
                if r.is_ok() {
                    pp.root = root;
                    pp.dir = dir;
                }
            }
            save_config(&c);
        }
        push_state();
        match r {
            Err(e) => {
                logf!("Could not move {}: {e}", p.name);
                toast(&format!("Could not move {}: {e}", p.name));
            }
            Ok(()) => platform::media_scan(&n),
        }
    });
    Ok(())
}

fn move_songs(id: &str, name: &str, old: &Path, new: &Path, was_flat: bool) -> Result<(), String> {
    std::fs::create_dir_all(new).map_err(|e| e.to_string())?;
    let _g = RENAME_MU.lock().unwrap();
    let mut man = load_manifest(old);
    let mut used: HashSet<String> = std::fs::read_dir(new)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect())
        .unwrap_or_default();
    let total = man.tracks.len();
    let mut n = 0;
    let ids: Vec<String> = man.tracks.keys().cloned().collect();
    for tid in ids {
        let file = man.tracks[&tid].file.clone();
        let src = old.join(&file);
        if !src.exists() {
            continue; // gone already: the next sync gets it again
        }
        let to = unique_name(file.trim_end_matches(".mp3"), &used);
        used.insert(to.to_lowercase());
        if let Err(e) = move_file(&src, &new.join(&to)) {
            save_manifest(old, &mut man); // the ones moved so far are in the new folder…
            return Err(e); // …the playlist stays where it was; a sync fixes the rest
        }
        man.tracks.get_mut(&tid).unwrap().file = to;
        n += 1;
        set_state(id, |p| p.progress = format!("{n} of {total} songs moved"));
    }
    save_manifest(new, &mut man);
    delete_manifest(old);
    if !was_flat {
        let _ = std::fs::remove_dir(old); // only if empty
    }
    logf!("Moved {name}: {n} songs from {} to {}", old.display(), new.display());
    Ok(())
}

/// Renames, or copies and deletes when the folders are on different drives.
fn move_file(src: &Path, dst: &Path) -> Result<(), String> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let tmp = dst.with_extension("mp3mkr-copy");
    if let Err(e) = std::fs::copy(src, &tmp).and_then(|_| std::fs::rename(&tmp, dst)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    std::fs::remove_file(src).map_err(|e| e.to_string())
}
