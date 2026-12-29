//! Checking playlists for changes and syncing them: find each new song on
//! YouTube, download it with yt-dlp, convert and tag it with ffmpeg.

use crate::names::*;
use crate::platform;
use crate::sources::{self, svc_name};
use crate::state::*;
use crate::tools;
use regex::Regex;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- manifests

/// Which files mp3mkr made in a folder. Kept in the settings folder, keyed by
/// the music folder's path, so the music folder holds nothing but songs.
pub fn manifest_path(dir: &Path) -> PathBuf {
    let d = abs(dir);
    let h = Sha256::digest(d.to_string_lossy().as_bytes());
    let hex: String = h[..8].iter().map(|b| format!("{b:02x}")).collect();
    paths().man_dir.join(format!("{hex}.json"))
}
fn old_manifest_path(dir: &Path) -> PathBuf {
    dir.join(".mp3mkr.json")
}
pub fn load_manifest(dir: &Path) -> Manifest {
    std::fs::read(manifest_path(dir))
        .or_else(|_| std::fs::read(old_manifest_path(dir))) // older versions kept it in the music folder
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
pub fn save_manifest(dir: &Path, m: &mut Manifest) {
    crate::copy::changed(); // the stick gets it too
    m.folder = dir.to_string_lossy().into_owned();
    if let Ok(b) = serde_json::to_vec_pretty(m) {
        if write_atomic(&manifest_path(dir), &b).is_ok() {
            let _ = std::fs::remove_file(old_manifest_path(dir));
        }
    }
}
pub fn delete_manifest(dir: &Path) {
    crate::copy::changed();
    let _ = std::fs::remove_file(manifest_path(dir));
    let _ = std::fs::remove_file(old_manifest_path(dir));
}

/// Picks the playlist's subfolder name once, on its first successful read.
pub fn ensure_dir(c: &mut Config, id: &str, name: &str) {
    let Some(p) = c.playlists.iter().find(|p| p.id == id) else { return };
    if !p.dir.is_empty() {
        return;
    }
    let root = p.root.clone();
    let mut base = sanitize(name);
    if base.is_empty() {
        base = "Playlist".into();
    }
    let mut dir = base.clone();
    let mut i = 2;
    loop {
        let used = c.playlists.iter().any(|q| {
            q.id != id
                && ((q.root == root && q.dir.eq_ignore_ascii_case(&dir))
                    || (q.dir == "." && q.root.eq_ignore_ascii_case(&Path::new(&root).join(&dir).to_string_lossy())))
        });
        if !used {
            break;
        }
        dir = format!("{base} ({i})");
        i += 1;
    }
    if let Some(p) = c.find(id) {
        p.dir = dir;
    }
}

/// Songs to add (missing, or cut off) and manifest ids to remove.
pub fn diff(dir: &Path, tracks: &[Track], man: &Manifest) -> (Vec<Track>, Vec<String>) {
    let mut want = HashSet::new();
    let mut added = Vec::new();
    for t in tracks {
        want.insert(t.id.clone());
        match man.tracks.get(&t.id) {
            None => added.push(t.clone()),
            Some(e) if on_disk(&dir.join(&e.file)) => {}
            Some(_) => added.push(t.clone()),
        }
    }
    let removed = man.tracks.keys().filter(|id| !want.contains(*id)).cloned().collect();
    (added, removed)
}

/// Whether a song's file is really there (an MP3 is never this small otherwise).
pub fn on_disk(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.len() >= 16 << 10).unwrap_or(false)
}

/// A song of a playlist as it was read last: id, title, artist, seconds.
pub type Listed = (String, String, String, i64);

/// A playlist as it was read last.
#[derive(Clone, Default)]
pub struct Listing {
    /// its songs in their order
    pub songs: Vec<Listed>,
    /// the ids of those the service took away
    pub lost: Vec<String>,
}
/// Every playlist, since the last time it was read.
pub static LISTS: LazyLock<Mutex<HashMap<String, Listing>>> = LazyLock::new(Default::default);

fn remember(id: &str, f: &sources::Fetched) {
    let songs = f.tracks.iter().map(|t| (t.id.clone(), t.title.clone(), t.artist.clone(), t.dur_ms / 1000)).collect();
    let lost = f.lost.clone();
    LISTS.lock().unwrap().insert(id.to_string(), Listing { songs, lost: lost.clone() });
    crate::lost::look_up(lost.iter().map(|i| sources::base_id(i).to_string()).collect());
}

/// How many entries the service shows for the list: also the ones it took away.
fn entries(f: &sources::Fetched) -> i64 {
    (f.tracks.len() + f.lost.len()) as i64
}

fn playlist(id: &str) -> Option<Playlist> {
    cfg().playlists.iter().find(|p| p.id == id).cloned()
}

// ---------------------------------------------------------------- check

pub fn check_playlist(id: &str) {
    let _j = crate::doze::job();
    let p = {
        let mut c = cfg();
        let Some(p) = c.find(id) else { return };
        if !p.state.is_empty() {
            return;
        }
        p.state = "checking".into();
        p.clone()
    };
    push_state();
    let res = sources::fetch_playlist(&p.service, &p.url);
    let mut c = cfg();
    let Some(pp) = c.find(id) else { return }; // removed meanwhile
    pp.state.clear();
    pp.checked = T::now();
    let f = match res {
        Err(e) => {
            pp.error = e.clone();
            let name = pp.name.clone();
            save_config(&c);
            drop(c);
            push_state();
            logf!("{name}: check failed: {e}");
            return;
        }
        Ok(f) => f,
    };
    remember(id, &f);
    pp.error.clear();
    pp.name = f.name.clone();
    pp.cover = f.cover.clone();
    pp.total = entries(&f);
    pp.warning = f.warning.clone();
    ensure_dir(&mut c, id, &f.name);
    let pp = c.find(id).unwrap();
    let dir = pp.folder().unwrap();
    let man = load_manifest(&dir);
    let (added, mut removed) = diff(&dir, &f.tracks, &man);
    removed.retain(|id| !f.lost.contains(id));
    pp.added = added.len() as i64;
    pp.removed = removed.len() as i64;
    pp.pending = list_or_none(added.iter().take(100).map(|t| format!("{} - {}", t.artist, t.title)).collect());
    pp.gone = list_or_none(
        removed
            .iter()
            .take(100)
            .map(|id| {
                let e = &man.tracks[id];
                format!("{} - {}", e.artist, e.title)
            })
            .collect(),
    );
    pp.synced = man.tracks.len() as i64 - removed.len() as i64;
    let (name, svc, synced) = (pp.name.clone(), pp.service.clone(), pp.synced);
    save_config(&c);
    drop(c);
    push_state();
    logf!(
        "Checked {} ({}): {} songs, {} on disk, {} new, {} removed",
        name,
        svc_name(&svc),
        f.tracks.len(),
        synced,
        added.len(),
        removed.len()
    );
    crate::covers::repair(id, &dir, &f.tracks);
    crate::extras::repair(id, &dir);
}

fn list_or_none(v: Vec<String>) -> Option<Vec<String>> {
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

// ---------------------------------------------------------------- a running sync

/// A song being synced (shared by the threads that find, download and convert it).
pub struct Job {
    pub t: Mutex<Track>,
    pub ok: AtomicBool,
    /// a song already there, found by an older search (its YouTube id): looked at again
    pub old: String,
    /// the same upload once more, for the better sound
    pub renew: bool,
    /// other good uploads of the song, best first: tried when YouTube refuses one
    pub alts: Mutex<Vec<String>>,
}

impl Job {
    fn new(t: Track, old: String) -> Arc<Job> {
        Arc::new(Job { t: Mutex::new(t), ok: AtomicBool::new(false), old, renew: false, alts: Mutex::new(Vec::new()) })
    }
}

const CUT_OFF: &str = "the connection to YouTube broke off";

/// yt-dlp's message, said plainly where it is a known one.
fn plain_error(msg: &str) -> String {
    let m = msg.to_lowercase();
    if m.contains("please sign in") || m.contains("not a bot") {
        return "YouTube wants this computer to sign in, usually after many downloads in a short time. Try again in an hour".into();
    }
    if m.contains("age") && (m.contains("restricted") || m.contains("confirm your age")) {
        return "YouTube only shows this upload to signed-in adults (age limit)".into();
    }
    if m.contains("video unavailable") || m.contains("not available") {
        return "this upload is not available (removed, private or blocked in this country)".into();
    }
    if m.contains("http error 403") {
        return "YouTube refused the download for a moment (HTTP 403)".into();
    }
    if m.contains("timed out") || m.contains("connection reset") || m.contains("name resolution") || m.contains("getaddrinfo") {
        return format!("{CUT_OFF}. Sync again to retry");
    }
    // the advice about cookies does not apply to mp3mkr
    match msg.find(" Use --cookies") {
        Some(i) => msg[..i].trim().to_string(),
        None => msg.to_string(),
    }
}

/// Download errors that another try of the same upload will not fix.
fn refused(err: &str) -> bool {
    let e = err.to_lowercase();
    ["sign in", "signed-in", "age limit", "not available", "age-restricted", "age restricted", "inappropriate", "unavailable", "private video", "has been removed", "copyright", "blocked", "not available", "members-only", "premium"]
        .iter()
        .any(|w| e.contains(w))
}

struct DlStat {
    at: Instant,
    bytes: f64,
}

pub struct RunSt {
    pub man: Manifest,
    used: HashSet<String>,
    failed: Vec<String>,
    speeds: HashMap<String, DlStat>,
    flow: VecDeque<(Instant, f64)>, // recent downloaded data (last SPEED_WINDOW)
    sizes: Vec<f64>,
    start: Instant,
    done: i64,
    todo: i64,
    covers: HashMap<String, Arc<Vec<u8>>>,
    tmp: PathBuf,
    retries: bool,
    pub paused: bool,
    paused_at: Instant,
    procs: HashSet<u32>,  // running downloads (process ids)
    replace: Vec<Arc<Job>>, // songs already there that get a better version
    halted: HashSet<u32>, // stopped by a pause: their songs go back in the queue
}

pub struct SyncRun {
    pub id: String,
    dir: PathBuf,
    total: i64,
    name: String,
    pub st: Mutex<RunSt>,
    resume: Condvar,
}

const SPEED_WINDOW: Duration = Duration::from_secs(10);

/// Running syncs, by playlist id.
pub static RUNS: LazyLock<Mutex<HashMap<String, Arc<SyncRun>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

impl SyncRun {
    fn lock(&self) -> std::sync::MutexGuard<'_, RunSt> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits while the sync is paused.
    fn wait_resume(&self) {
        let mut g = self.lock();
        while g.paused && !quitting() {
            g = self.resume.wait_timeout(g, Duration::from_millis(500)).unwrap().0;
        }
    }

    pub fn set_paused(&self, on: bool) {
        {
            let mut g = self.lock();
            if g.paused == on {
                return;
            }
            g.paused = on;
            if on {
                g.paused_at = Instant::now();
                let pids: Vec<u32> = g.procs.iter().copied().collect();
                for pid in pids {
                    g.halted.insert(pid);
                    platform::kill_tree(pid);
                }
                g.speeds.clear();
                g.flow.clear();
            } else {
                let paused_for = g.paused_at.elapsed();
                g.start += paused_for; // time paused does not count for the estimate
            }
        }
        self.resume.notify_all();
        if on {
            set_state(&self.id, |p| {
                p.speed = 0.0;
                p.eta = 0;
                p.finish_at = 0;
            });
            logf!("Paused {}", self.name);
        } else {
            logf!("Resumed {}", self.name);
        }
    }

    fn track_proc(&self, pid: u32, add: bool) {
        let mut g = self.lock();
        if add {
            g.procs.insert(pid);
            if g.paused {
                // paused while starting
                g.halted.insert(pid);
                platform::kill_tree(pid);
            }
        } else {
            g.procs.remove(&pid);
        }
    }

    fn was_halted(&self, pid: u32) -> bool {
        self.lock().halted.remove(&pid)
    }

    fn drop_partial(&self, ytid: &str) {
        let tmp = self.lock().tmp.clone();
        if let Ok(rd) = std::fs::read_dir(&tmp) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with(&format!("{ytid}.")) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
    }

    fn publish(&self, name: &str) {
        let (done, todo) = {
            let g = self.lock();
            (g.done, g.todo)
        };
        set_state(&self.id, |p| {
            p.done = done;
            p.todo = todo;
            if !name.is_empty() {
                p.progress = format!("Saved {name}");
            }
        });
    }
}

fn register(r: &Arc<SyncRun>) {
    RUNS.lock().unwrap().insert(r.id.clone(), r.clone());
    if PAUSED_ALL.load(Ordering::SeqCst) {
        r.set_paused(true);
    }
}

fn unregister(r: &SyncRun) {
    let mut runs = RUNS.lock().unwrap();
    if runs.get(&r.id).map(|x| std::ptr::eq(x.as_ref(), r)).unwrap_or(false) {
        runs.remove(&r.id);
    }
    drop(runs);
    let more = cfg().playlists.iter().any(|p| p.id != r.id && p.state == "syncing");
    if !more {
        PAUSED_ALL.store(false, Ordering::SeqCst); // nothing left to pause
    }
}

/// Stops every running download (mp3mkr is quitting).
pub fn kill_all() {
    let list: Vec<Arc<SyncRun>> = RUNS.lock().unwrap().values().cloned().collect();
    for r in list {
        let pids: Vec<u32> = r.lock().procs.iter().copied().collect();
        for pid in pids {
            platform::kill_tree(pid);
        }
    }
}

/// Pauses or resumes every download.
pub fn pause_all(on: bool) {
    let on = on && busy_now();
    PAUSED_ALL.store(on, Ordering::SeqCst);
    let list: Vec<Arc<SyncRun>> = RUNS.lock().unwrap().values().cloned().collect();
    for r in list {
        r.set_paused(on);
    }
    push_state();
}

// ---------------------------------------------------------------- sync

pub fn sync_playlist(id: &str) {
    let _j = crate::doze::job();
    set_state(id, |p| {
        p.state = "syncing".into();
        p.phase = "Reading playlist".into();
        p.progress.clear();
        p.done = 0;
        p.todo = 0;
        p.speed = 0.0;
        p.eta = 0;
        p.finish_at = 0;
    });
    sync_inner(id);
    {
        let mut c = cfg();
        if let Some(p) = c.find(id) {
            p.state.clear();
            p.phase.clear();
            p.progress.clear();
            p.speed = 0.0;
            p.eta = 0;
            p.finish_at = 0;
        }
        save_config(&c);
    }
    push_state();
}

fn sync_inner(id: &str) {
    if let Err(e) = tools::wait() {
        set_state(id, |p| p.error = e);
        return;
    }
    let Some(p) = playlist(id) else { return };
    set_state(id, |p| {
        p.phase = "Reading playlist".into();
        p.progress = format!("Getting the song list from {}", svc_name(&p.service));
        p.done = 0;
        p.todo = 0;
    });
    let t0 = Instant::now();
    logf!("Sync {}: step 1 of 3, reading the playlist from {}", p.name, svc_name(&p.service));
    let f = match sources::fetch_playlist(&p.service, &p.url) {
        Ok(f) => f,
        Err(e) => {
            logf!("{}: {e}", p.name);
            set_state(id, |p| p.error = e);
            return;
        }
    };
    remember(id, &f);
    let dir = {
        let mut c = cfg();
        let Some(pp) = c.find(id) else { return };
        pp.error.clear();
        pp.name = f.name.clone();
        pp.cover = f.cover.clone();
        pp.total = entries(&f);
        pp.warning = f.warning.clone();
        ensure_dir(&mut c, id, &f.name);
        c.find(id).and_then(|p| p.folder()).unwrap()
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        set_state(id, |p| p.error = e.to_string());
        return;
    }
    // leftovers from a sync that was stopped halfway
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if (n.starts_with(".partial-") && n.ends_with(".mp3")) || (n.starts_with(".mp3mkr-rename-") && n.ends_with(".tmp")) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut man = load_manifest(&dir);
    man.url = p.url.clone();
    let (added, mut removed) = diff(&dir, &f.tracks, &man);
    removed.retain(|id| !f.lost.contains(id)); // taken off the service: the copy is all that is left
    let renew = RENEW.lock().unwrap().remove(id);
    logf!("Syncing {}: {} new, {} removed", f.name, added.len(), removed.len());
    if added.is_empty() && removed.is_empty() && !renew {
        toast(&format!("{}: all {} songs are there", f.name, f.tracks.len()));
    }
    let keep = cur().keep_removed;
    for rid in &removed {
        let e = man.tracks[rid].clone();
        if keep {
            // the file stays and becomes the user's; mp3mkr forgets it
            logf!("  kept {} (left the playlist)", e.file.trim_end_matches(".mp3"));
            man.tracks.remove(rid);
            continue;
        }
        match std::fs::remove_file(dir.join(&e.file)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => continue,
        }
        logf!("  − {}", e.file.trim_end_matches(".mp3"));
        man.tracks.remove(rid);
    }
    let redo: HashSet<String> = added.iter().map(|t| t.id.clone()).collect();
    let used = {
        let _g = RENAME_MU.lock().unwrap();
        rename_to_titles(&dir, &f.tracks, &mut man, &redo, &f.name)
    };
    if p.dir != "." && !p.dir.is_empty() {
        let _ = std::fs::remove_file(dir.join(format!("{}.m3u8", sanitize(&p.dir)))); // older versions wrote one
    }
    save_manifest(&dir, &mut man);

    // songs found by an older song search get one more look (an improved search
    // may find the studio version where an older one took a live or cover version)
    let new_ids: HashSet<String> = added.iter().map(|t| t.id.clone()).collect();
    let mut recheck: Vec<(Track, String)> = Vec::new();
    if p.service != "youtube" && !renew {
        let mut seen = HashSet::new();
        for t in &f.tracks {
            if new_ids.contains(&t.id) || !seen.insert(t.id.clone()) {
                continue;
            }
            if let Some(e) = man.tracks.get(&t.id) {
                if e.m < sources::MATCHER && !e.yt.is_empty() && dir.join(&e.file).exists() {
                    recheck.push((t.clone(), e.yt.clone()));
                }
            }
        }
    }

    // asked for: the songs saved before the sound got better, once more
    let mut again: Vec<Arc<Job>> = Vec::new();
    if renew {
        let mut seen = HashSet::new();
        for t in &f.tracks {
            if let Some(e) = man.tracks.get(&t.id) {
                if !new_ids.contains(&t.id) && old_sound(&dir, e) && seen.insert(t.id.clone()) {
                    again.push(Arc::new(Job {
                        t: Mutex::new(Track { ytid: e.yt.clone(), ..t.clone() }),
                        ok: AtomicBool::new(false),
                        old: e.yt.clone(),
                        renew: true,
                        alts: Mutex::new(Vec::new()),
                    }));
                }
            }
        }
        logf!("{} song(s) are downloaded again for the better sound", again.len());
    }

    let r = Arc::new(SyncRun {
        id: id.to_string(),
        dir: dir.clone(),
        total: f.tracks.len() as i64,
        name: f.name.clone(),
        st: Mutex::new(RunSt {
            man,
            used,
            failed: vec![],
            speeds: HashMap::new(),
            flow: VecDeque::new(),
            sizes: vec![],
            start: Instant::now(),
            done: 0,
            todo: 0,
            covers: HashMap::new(),
            tmp: PathBuf::new(),
            retries: false,
            paused: false,
            paused_at: Instant::now(),
            procs: HashSet::new(),
            halted: HashSet::new(),
            replace: Vec::new(),
        }),
        resume: Condvar::new(),
    });
    register(&r);
    if !added.is_empty() || !recheck.is_empty() || !again.is_empty() {
        let n_new = added.len();
        let mut todo: Vec<Arc<Job>> = added.into_iter().map(|t| Job::new(t, String::new())).collect();
        let n_old = recheck.len();
        todo.extend(again);
        todo.extend(recheck.into_iter().map(|(t, old)| Job::new(t, old)));
        if n_old > 0 {
            logf!(
                "Sync {}: step 2 of 3, finding {} song(s) on YouTube, and looking at {} older match(es) once more with the improved search",
                f.name,
                n_new,
                n_old
            );
        } else {
            logf!("Sync {}: step 2 of 3, finding {} song(s) on YouTube", f.name, n_new);
        }
        let matched = find_songs(&r, &p, todo);
        if !matched.is_empty() {
            let workers = cur().workers();
            logf!(
                "Sync {}: step 3 of 3, downloading {} song(s), {} at a time ({})",
                f.name,
                matched.len(),
                workers,
                quality_text()
            );
            let tmp = make_temp_dir();
            r.lock().tmp = tmp.clone();
            let stop = Arc::new(AtomicBool::new(false));
            start_meter(&r, stop.clone());
            let mut failed = download_all(&r, &matched, workers);
            if !failed.is_empty() && !quitting() {
                // YouTube often fails for a moment (403): one more round
                logf!("  retrying {} song(s)…", failed.len());
                // refused uploads (sign-in, age limit, removed): the next best one instead
                for j in &failed {
                    let err = j.t.lock().unwrap().err.clone();
                    if !refused(&err) {
                        continue;
                    }
                    let next = {
                        let mut a = j.alts.lock().unwrap();
                        (!a.is_empty()).then(|| a.remove(0))
                    };
                    if let Some(alt) = next {
                        let mut t = j.t.lock().unwrap();
                        logf!("  {} - {}: youtu.be/{} cannot be downloaded, trying youtu.be/{}", t.artist, t.title, t.ytid, alt);
                        t.ytid = alt;
                    }
                }
                std::thread::sleep(Duration::from_secs(5));
                r.lock().retries = true;
                failed = download_all(&r, &failed, 2);
            }
            // a server of YouTube's that cannot be reached from here: asking again often
            // gives another one
            for _ in 0..3 {
                let (cut, rest): (Vec<_>, Vec<_>) = failed.into_iter().partition(|j| j.t.lock().unwrap().err.contains(CUT_OFF));
                failed = rest;
                if cut.is_empty() || quitting() {
                    failed.extend(cut);
                    break;
                }
                logf!("  asking YouTube for another server for {} song(s)…", cut.len());
                std::thread::sleep(Duration::from_secs(3));
                failed.extend(download_all(&r, &cut, 2));
            }
            stop.store(true, Ordering::SeqCst);
            let _ = std::fs::remove_dir_all(&tmp);
            let mut kept = 0;
            for j in failed {
                let t = j.t.lock().unwrap();
                if !j.old.is_empty() {
                    // the song that was there stays; it is looked at again next time
                    logf!("  kept the older file of {} - {} (the new one failed: {})", t.artist, t.title, t.err);
                    if j.renew {
                        kept += 1;
                    }
                    continue;
                }
                let line = format!("{} - {}: {}", t.artist, t.title, t.err);
                logf!("  ✗ {} - {}: {}", t.artist, t.title, t.err);
                r.lock().failed.push(line);
            }
            if kept > 0 {
                toast(&format!("{kept} song(s) could not be downloaded again. The older files are still there"));
            }
        }
    }

    let mut g = r.lock();
    {
        let _rg = RENAME_MU.lock().unwrap();
        rename_to_titles(&dir, &f.tracks, &mut g.man, &HashSet::new(), &f.name); // the pattern may have changed meanwhile
    }
    let order: Vec<String> = f.tracks.iter().filter(|t| g.man.tracks.contains_key(&t.id)).map(|t| t.id.clone()).collect();
    let mut seen = HashSet::new();
    g.man.order = order.into_iter().filter(|i| seen.insert(i.clone())).collect();
    save_manifest(&dir, &mut g.man);
    let (failed, n) = (g.failed.clone(), g.man.tracks.len());
    drop(g);
    unregister(&r);
    {
        let mut c = cfg();
        if let Some(p) = c.find(id) {
            p.failed = list_or_none(failed.clone());
            p.pending = None;
            p.gone = None;
            p.synced = n as i64;
            p.added = failed.len() as i64;
            p.removed = 0;
            p.last_sync = T::now();
            p.checked = T::now();
        }
    }
    logf!(
        "Finished {} in {}: {} songs in {}, {} failed",
        f.name,
        fmt_dur(t0.elapsed()),
        n,
        dir.display(),
        failed.len()
    );
    platform::media_scan(&dir);
    crate::covers::repair(id, &dir, &f.tracks);
    crate::extras::repair(id, &dir);
}

fn make_temp_dir() -> PathBuf {
    let mut rnd = [0u8; 6];
    let _ = getrandom::getrandom(&mut rnd);
    let name: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
    let d = std::env::temp_dir().join(format!("mp3mkr-{name}"));
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs_f64().round() as u64;
    if s >= 3600 {
        format!("{}h{}m{}s", s / 3600, s % 3600 / 60, s % 60)
    } else if s >= 60 {
        format!("{}m{}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

pub fn quality_text() -> String {
    let q = cur().quality;
    if q.is_empty() {
        "best MP3 quality, 320 kbit/s".into()
    } else {
        format!("{q} kbit/s MP3")
    }
}

pub fn mmss(sec: i64) -> String {
    if sec <= 0 {
        "?:??".into()
    } else {
        format!("{}:{:02}", sec / 60, sec % 60)
    }
}

fn mb(n: f64) -> String {
    format!("{:.1} MB", n / 1e6)
}

fn dur_diff(want: i64, got: i64) -> String {
    if want <= 0 || got <= 0 {
        return "length unknown".into();
    }
    match got - want {
        0 => "same length".into(),
        d => format!("{d:+}s"),
    }
}

/// Fills in song details and finds each song on YouTube, 8 at a time.
/// Looks at a song found by an older search: queued for download when the new
/// search finds a clearly better version, otherwise only marked as looked at.
fn recheck_one(r: &Arc<SyncRun>, j: &Arc<Job>, t: Track) {
    let mark = |r: &Arc<SyncRun>| {
        if let Some(e) = r.lock().man.tracks.get_mut(&t.id) {
            e.m = sources::MATCHER;
        }
    };
    match sources::match_scored(&t) {
        Ok(m) if sources::better_than_old(&m, &j.old) => {
            let kind = if m.best.video { "video" } else { "song" };
            logf!(
                "  ↻ {} - {}: a better version: YouTube {kind} \"{}\" by {} ({}, {}) youtu.be/{} instead of youtu.be/{}",
                t.artist,
                t.title,
                m.best.title,
                m.best.artist,
                mmss(m.best.dur),
                dur_diff(t.dur_ms / 1000, m.best.dur),
                m.best.id,
                j.old
            );
            let mut t = t;
            t.ytid = m.best.id.clone();
            *j.t.lock().unwrap() = t;
            *j.alts.lock().unwrap() = m.alternatives();
            r.lock().replace.push(j.clone());
        }
        Ok(_) => mark(r),
        Err(_) => {} // no answer now: next time
    }
}

fn find_songs(r: &Arc<SyncRun>, p: &Playlist, todo: Vec<Arc<Job>>) -> Vec<Arc<Job>> {
    let n = todo.len() as i64;
    set_state(&r.id, |p| {
        p.phase = "Finding songs".into();
        p.done = 0;
        p.todo = n;
    });
    if p.service == "apple" {
        let mut ts: Vec<Track> = todo.iter().map(|j| j.t.lock().unwrap().clone()).collect();
        sources::enrich_apple(&mut ts, &sources::apple_storefront(&p.url));
        for (j, t) in todo.iter().zip(ts) {
            *j.t.lock().unwrap() = t;
        }
    }
    let queue = Arc::new(Mutex::new(VecDeque::from(todo)));
    let out = Arc::new(Mutex::new(Vec::new()));
    let service = p.service.clone();
    let mut hs = Vec::new();
    for _ in 0..8 {
        let (queue, out, r, service) = (queue.clone(), out.clone(), r.clone(), service.clone());
        hs.push(std::thread::spawn(move || loop {
            let Some(j) = queue.lock().unwrap().pop_front() else { return };
            if quitting() {
                return;
            }
            r.wait_resume();
            let mut t = j.t.lock().unwrap().clone();
            sources::enrich(&mut t, &service);
            if !j.old.is_empty() && !j.renew {
                recheck_one(&r, &j, t);
                set_state(&r.id, |p| p.done += 1);
                continue;
            }
            let mut m = sources::YtResult::default();
            let mut err = None;
            if t.ytid.is_empty() {
                match sources::match_scored(&t) {
                    Ok(x) => {
                        t.ytid = x.best.id.clone();
                        *j.alts.lock().unwrap() = x.alternatives();
                        m = x.best;
                    }
                    // its upload in the playlist was taken off YouTube
                    Err(e) if service == "youtube" && e.starts_with("no matching") => err = Some("taken off YouTube, and no other upload of it was found".into()),
                    Err(e) => err = Some(e),
                }
            }
            let line = format!("Found {} - {}", t.artist, t.title);
            match err {
                Some(e) => {
                    r.lock().failed.push(format!("{} - {}: {e}", t.artist, t.title));
                    logf!("  ✗ {} - {}: {e}", t.artist, t.title);
                }
                None => {
                    if !m.id.is_empty() {
                        let mut kind = if m.video { "video".to_string() } else { "song".to_string() };
                        if m.explicit {
                            kind += ", explicit";
                        }
                        logf!(
                            "  found {} - {} ({}) → YouTube {}: \"{}\" by {} ({}, {}) youtu.be/{}",
                            t.artist,
                            t.title,
                            mmss(t.dur_ms / 1000),
                            kind,
                            m.title,
                            m.artist,
                            mmss(m.dur),
                            dur_diff(t.dur_ms / 1000, m.dur),
                            m.id
                        );
                    } else {
                        logf!("  found {} - {} ({}) → {}", t.artist, t.title, mmss(t.dur_ms / 1000), sources::media_url(&t.ytid).replace("https://music.youtube.com/watch?v=", "youtu.be/"));
                    }
                    *j.t.lock().unwrap() = t;
                    out.lock().unwrap().push(j.clone());
                }
            }
            set_state(&r.id, |p| {
                p.done += 1;
                p.progress = line;
            });
        }));
    }
    for h in hs {
        let _ = h.join();
    }
    let mut v = std::mem::take(&mut *out.lock().unwrap());
    let better = std::mem::take(&mut r.lock().replace);
    v.extend(better);
    v.sort_by_key(|j| j.t.lock().unwrap().index);
    v
}

/// Download speed, time left and finish time, once a second.
fn start_meter(r: &Arc<SyncRun>, stop: Arc<AtomicBool>) {
    {
        r.lock().start = Instant::now();
    }
    let r = r.clone();
    std::thread::spawn(move || {
        let mut eta = 0.0f64;
        while !stop.load(Ordering::SeqCst) && sleep_or_quit(Duration::from_secs(1)) && !stop.load(Ordering::SeqCst) {
            let workers = cur().workers() as f64;
            let (speed, est) = {
                let mut g = r.lock();
                if g.paused {
                    eta = 0.0;
                    continue;
                }
                g.speeds.retain(|_, s| s.at.elapsed() <= Duration::from_secs(30));
                // songs download in bursts with pauses in between (finding the next
                // video), so the speed is the average over the last seconds
                while g.flow.front().map(|(t, _)| t.elapsed() > SPEED_WINDOW).unwrap_or(false) {
                    g.flow.pop_front();
                }
                let sum: f64 = g.flow.iter().map(|(_, b)| b).sum();
                let span = SPEED_WINDOW.min(g.start.elapsed()).as_secs_f64();
                let speed = if span >= 1.0 { sum / span } else { 0.0 };
                let remaining = (g.todo - g.done) as f64;
                let elapsed = g.start.elapsed().as_secs_f64();
                let est = if remaining <= 0.0 {
                    0.0
                } else if g.done >= 3 {
                    elapsed / g.done as f64 * remaining
                } else if speed > 0.0 {
                    let avg = if g.sizes.is_empty() { 4.5e6 } else { g.sizes.iter().sum::<f64>() / g.sizes.len() as f64 };
                    remaining * avg / speed + remaining * 3.0 / workers
                } else {
                    0.0
                };
                (speed, est)
            };
            eta = if eta == 0.0 || est == 0.0 { est } else { 0.8 * eta + 0.2 * est }; // smooth out jumps
            set_state(&r.id, |p| {
                p.speed = speed.max(0.0);
                p.eta = eta as i64;
                p.finish_at = if eta > 0.0 { T::now().unix_ms() + (eta * 1000.0) as i64 } else { 0 };
            });
        }
    });
}

/// Downloads with long-running yt-dlp processes (one per batch, so the
/// start-up cost is paid once per batch) and converts finished files in
/// parallel. Returns the songs that failed.
fn download_all(r: &Arc<SyncRun>, jobs: &[Arc<Job>], procs: usize) -> Vec<Arc<Job>> {
    let phase = if r.lock().retries { "Retrying" } else { "Downloading" };
    {
        let mut g = r.lock();
        g.todo = jobs.len() as i64;
        g.done = 0;
        g.start = Instant::now();
    }
    let n = jobs.len() as i64;
    set_state(&r.id, |p| {
        p.phase = phase.into();
        p.progress = "Starting the downloads".into();
        p.done = 0;
        p.todo = n;
    });

    let (enc_tx, enc_rx) = sync_channel::<(Arc<Job>, PathBuf)>(64);
    let enc_rx = Arc::new(Mutex::new(enc_rx));
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    let mut encoders = Vec::new();
    for _ in 0..cpus.clamp(2, 6).min(procs.max(2)) {
        let (rx, r) = (enc_rx.clone(), r.clone());
        encoders.push(std::thread::spawn(move || loop {
            let msg = rx.lock().unwrap().recv();
            match msg {
                Ok((j, path)) => finish(&r, &j, &path),
                Err(_) => return,
            }
        }));
    }

    // a queue rather than a channel: a pause puts stopped batches back in front
    const BATCH: usize = 6;
    let queue: Arc<(Mutex<(VecDeque<Vec<Arc<Job>>>, usize)>, Condvar)> = Arc::new((
        Mutex::new((jobs.chunks(BATCH).map(|c| c.to_vec()).collect(), 0)),
        Condvar::new(),
    ));
    let failed = Arc::new(Mutex::new(Vec::<Arc<Job>>::new()));
    let mut dls = Vec::new();
    for _ in 0..procs {
        let (queue, failed, r, enc_tx) = (queue.clone(), failed.clone(), r.clone(), enc_tx.clone());
        dls.push(std::thread::spawn(move || loop {
            r.wait_resume();
            let batch = {
                let (m, c) = &*queue;
                let mut g = m.lock().unwrap();
                while g.0.is_empty() && g.1 > 0 {
                    g = c.wait(g).unwrap();
                }
                match g.0.pop_front() {
                    Some(b) if !quitting() => {
                        g.1 += 1;
                        b
                    }
                    _ => return,
                }
            };
            let (bad, again) = run_batch(&r, &batch, &enc_tx);
            let (m, c) = &*queue;
            let mut g = m.lock().unwrap();
            g.1 -= 1;
            failed.lock().unwrap().extend(bad);
            if !again.is_empty() {
                g.0.push_front(again);
            }
            c.notify_all();
        }));
    }
    for h in dls {
        let _ = h.join();
    }
    drop(enc_tx);
    for h in encoders {
        let _ = h.join();
    }
    let mut failed = std::mem::take(&mut *failed.lock().unwrap());
    // converting can fail too (reported in the song's err)
    for j in jobs {
        let has_err = !j.t.lock().unwrap().err.is_empty();
        if has_err && !j.ok.load(Ordering::SeqCst) && !failed.iter().any(|f| Arc::ptr_eq(f, j)) {
            failed.push(j.clone());
        }
    }
    failed.retain(|j| !j.ok.load(Ordering::SeqCst));
    failed
}

static RE_YT_ERR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^ERROR: \[[^\]]+\] ([\w-]+): (.*)$").unwrap());

/// Downloads one batch. Returns the songs that failed and those a pause stopped.
fn run_batch(r: &Arc<SyncRun>, batch: &[Arc<Job>], enc: &std::sync::mpsc::SyncSender<(Arc<Job>, PathBuf)>) -> (Vec<Arc<Job>>, Vec<Arc<Job>>) {
    // by the id yt-dlp gives each download; and where it is
    let mut by_id: Vec<(String, Vec<Arc<Job>>)> = Vec::new();
    let mut urls = String::new();
    for j in batch {
        let yt = j.t.lock().unwrap().ytid.clone();
        match by_id.iter_mut().find(|(id, _)| id == sources::media_id(&yt)) {
            Some((_, v)) => v.push(j.clone()),
            None => {
                urls += &format!("{}\n", sources::media_url(&yt));
                by_id.push((sources::media_id(&yt).to_string(), vec![j.clone()]));
            }
        }
    }
    let fail_all = |e: String| {
        for j in batch {
            j.t.lock().unwrap().err = e.clone();
        }
        (batch.to_vec(), vec![])
    };
    let tmp = r.lock().tmp.clone();
    let mut rnd = [0u8; 4];
    let _ = getrandom::getrandom(&mut rnd);
    let list = tmp.join(format!("batch-{}.txt", u32::from_le_bytes(rnd)));
    if let Err(e) = std::fs::write(&list, urls) {
        return fail_all(e.to_string());
    }
    let mut args = tools::ytdlp_pre();
    args.extend(
        [
            "-f",
            "bestaudio/best",
            "--no-playlist",
            "--no-warnings",
            "-i",
            "--no-part",
            "--socket-timeout",
            "12",
            "--retries",
            "1",
            "--fragment-retries",
            "5",
            "--newline",
            "--progress",
            "--no-simulate",
            "--progress-template",
            "download:MP3MKR|P|%(info.id)s|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(progress.speed)s",
            "--print",
            "after_move:MP3MKR|D|%(id)s|%(filepath)s",
            "-o",
        ]
        .map(String::from),
    );
    args.push(tmp.join("%(id)s.%(ext)s").to_string_lossy().into_owned());
    args.push("-a".into());
    args.push(list.to_string_lossy().into_owned());
    let mut cmd = std::process::Command::new(tools::ytdlp());
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    tools::tool_env(&mut cmd);
    platform::hide_window(&mut cmd);
    platform::own_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return fail_all(e.to_string()),
    };
    let pid = child.id();
    r.track_proc(pid, true);
    let got = Arc::new(Mutex::new(HashSet::<String>::new()));
    let errs = Arc::new(Mutex::new((HashMap::<String, String>::new(), String::new())));
    let handle = {
        let (r, got, errs, enc) = (r.clone(), got.clone(), errs.clone(), enc.clone());
        let by_id = by_id.clone();
        move |line: &str| {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("MP3MKR|") {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts[0] == "P" && parts.len() >= 5 {
                    let bytes: f64 = parts[2].parse().unwrap_or(0.0);
                    let mut g = r.lock();
                    let before = g.speeds.get(parts[1]).map(|s| s.bytes).unwrap_or(0.0);
                    if bytes - before > 0.0 && !g.paused {
                        g.flow.push_back((Instant::now(), bytes - before));
                    }
                    g.speeds.insert(parts[1].to_string(), DlStat { at: Instant::now(), bytes });
                } else if parts[0] == "D" && parts.len() >= 3 {
                    let (id, path) = (parts[1].to_string(), PathBuf::from(parts[2..].join("|")));
                    got.lock().unwrap().insert(id.clone());
                    {
                        let mut g = r.lock();
                        g.speeds.remove(&id);
                        if let Ok(st) = std::fs::metadata(&path) {
                            g.sizes.push(st.len() as f64);
                            let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                            drop(g);
                            logf!("  ↓ downloaded {id} ({}, {})", mb(st.len() as f64), ext);
                        }
                    }
                    if let Some((_, js)) = by_id.iter().find(|(i, _)| *i == id) {
                        // a song the list has twice (or two songs with one upload): each
                        // gets its own copy, as each one's file is deleted when it is done
                        let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                        let copies: Vec<PathBuf> = (0..js.len())
                            .map(|k| {
                                if k == 0 {
                                    return path.clone();
                                }
                                let p = path.with_extension(format!("{k}.{ext}"));
                                if std::fs::hard_link(&path, &p).is_err() {
                                    let _ = std::fs::copy(&path, &p);
                                }
                                p
                            })
                            .collect();
                        for (j, p) in js.iter().zip(copies) {
                            let _ = enc.send((j.clone(), p));
                        }
                    }
                }
                return;
            }
            if let Some(m) = RE_YT_ERR.captures(line) {
                errs.lock().unwrap().0.insert(m[1].to_string(), crate::net::html_unescape(&m[2]));
            } else if let Some(e) = line.strip_prefix("ERROR: ") {
                errs.lock().unwrap().1 = e.to_string();
            }
        }
    };
    let stderr = child.stderr.take();
    let h2 = handle.clone();
    let et = std::thread::spawn(move || {
        if let Some(e) = stderr {
            for l in BufReader::new(e).lines().map_while(Result::ok) {
                h2(&l);
            }
        }
    });
    if let Some(o) = child.stdout.take() {
        for l in BufReader::new(o).lines().map_while(Result::ok) {
            handle(&l);
        }
    }
    let _ = et.join();
    let _ = child.wait();
    let _ = std::fs::remove_file(&list);
    r.track_proc(pid, false);
    let halted = r.was_halted(pid);

    let got = got.lock().unwrap();
    let errs = errs.lock().unwrap();
    let (mut failed, mut again) = (Vec::new(), Vec::new());
    for (id, js) in &by_id {
        if got.contains(id) {
            continue;
        }
        if halted {
            r.drop_partial(id);
            r.lock().speeds.remove(id);
            again.extend(js.iter().cloned());
            continue;
        }
        let mut msg = errs.0.get(id).cloned().unwrap_or_default();
        if msg.is_empty() {
            msg = errs.1.clone();
        }
        if msg.is_empty() {
            msg = "download failed".into();
        }
        msg = plain_error(&msg);
        for j in js {
            j.t.lock().unwrap().err = format!("download: {msg}");
            failed.push(j.clone());
        }
    }
    r.lock().done += failed.len() as i64;
    again.sort_by_key(|j| j.t.lock().unwrap().index);
    r.publish("");
    (failed, again)
}

/// A cover picture (kept for the sync: songs of one album share it).
fn cover(r: &SyncRun, t: &Track) -> Option<Arc<Vec<u8>>> {
    if let Some(b) = r.lock().covers.get(&t.cover) {
        return Some(b.clone());
    }
    if let Some(b) = crate::covers::fetch(&t.cover).map(Arc::new) {
        let mut g = r.lock();
        if g.covers.len() > 64 {
            g.covers.clear(); // keep memory low on long playlists
        }
        g.covers.insert(t.cover.clone(), b.clone());
        return Some(b);
    }
    logf!("  the usual cover of {} - {} could not be loaded, looking elsewhere", t.artist, t.title);
    crate::covers::search(t).map(Arc::new)
}

/// Converts one downloaded file into the playlist folder.
fn finish(r: &Arc<SyncRun>, j: &Arc<Job>, path: &Path) {
    let t = j.t.lock().unwrap().clone();
    let name = format!("{} - {}", file_artist(&t.artist, &t.title), t.title);
    let cover_path = cover(r, &t).and_then(|b| {
        let p = path.with_extension("cover");
        std::fs::write(&p, b.as_slice()).ok().map(|_| p)
    });
    let file = {
        let mut g = r.lock();
        let file = unique_name(&sanitize(&file_base(&track_info(&t, r.total, &r.name))), &g.used);
        g.used.insert(file.to_lowercase());
        file
    };
    // a song the list has twice is made twice at once: each one in a file of its own
    let res = encode_mp3(&t, path, cover_path.as_deref(), &r.dir.join(&file), &t.id.replace('#', "-"));
    let _ = std::fs::remove_file(path);
    if let Some(c) = &cover_path {
        let _ = std::fs::remove_file(c);
    }
    match res {
        Err(e) => {
            r.lock().used.remove(&file.to_lowercase());
            j.t.lock().unwrap().err = e;
        }
        Ok(()) => {
            j.ok.store(true, Ordering::SeqCst);
            j.t.lock().unwrap().err.clear();
            let mut e = MEntry {
                file: file.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                dur: t.dur_ms / 1000,
                yt: t.ytid.clone(),
                tagged: true,
                m: sources::MATCHER,
                c: crate::covers::RULES,
                q: SOUND,
                pt: cur().plain,
                ..Default::default()
            };
            merge_meta(&mut e, &t);
            // its words and volume, when the settings ask for them
            crate::extras::fresh(&r.dir.join(&file), &mut e, &t.album);
            {
                let mut g = r.lock();
                // a song that was there before (another version): only now its old file goes
                if let Some(old) = g.man.tracks.get(&t.id).map(|e| e.file.clone()) {
                    if old != file {
                        let _ = std::fs::remove_file(r.dir.join(&old));
                        g.used.remove(&old.to_lowercase());
                    }
                }
                g.man.tracks.insert(t.id.clone(), e);
                let mut man = std::mem::take(&mut g.man);
                save_manifest(&r.dir, &mut man);
                g.man = man;
            }
            let size = std::fs::metadata(r.dir.join(&file)).map(|m| format!(", {}", mb(m.len() as f64))).unwrap_or_default();
            let cov = if cover_path.is_some() { format!("cover {}px", cur().cover_px()) } else { "no cover".into() };
            logf!("  + {name} → {file} ({cov}{size})");
        }
    }
    r.lock().done += 1;
    r.publish(&name);
}

/// How the sound is made now. Files with a lower number were made with less care.
pub const SOUND: i64 = 1;

/// Playlists whose older files are to be downloaded again with their next sync.
pub static RENEW: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

/// A file that would sound better if it was made again.
pub fn old_sound(dir: &Path, e: &MEntry) -> bool {
    e.q < SOUND && !e.yt.is_empty() && dir.join(&e.file).is_file()
}

/// The loudest point of a file in dB (0 = the most an MP3 player can play).
fn peak_db(audio: &Path) -> Option<f64> {
    let a: Vec<String> = [
        "-hide_banner", "-loglevel", "error", "-nostdin", "-i", &audio.to_string_lossy(), "-map", "0:a:0", "-af",
        "astats=metadata=1:measure_perchannel=none:measure_overall=Peak_level,ametadata=mode=print:key=lavfi.astats.Overall.Peak_level:file=-",
        "-f", "null", "-",
    ]
    .map(String::from)
    .to_vec();
    let out = tools::run_tool(&tools::ffmpeg(), &a).ok()?;
    String::from_utf8_lossy(&out).lines().rev().find_map(|l| l.split_once("Peak_level=")?.1.trim().parse().ok())
}

/// How many dB to turn a song down so that its loudest points fit. YouTube's
/// sound goes above the limit in loud songs; cut off there, it crackles.
pub fn turn_down(peak: f64) -> f64 {
    if peak.is_finite() {
        (peak + 1.5).clamp(0.0, 12.0)
    } else {
        0.0
    }
}

/// MP3 (320 kbit/s or the chosen bit rate) with ID3v2.3 tags and a square baseline JPEG cover.
pub fn encode_mp3(t: &Track, audio: &Path, cover: Option<&Path>, out: &Path, tag: &str) -> Result<(), String> {
    let st = cur();
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"].map(String::from).to_vec();
    a.push(audio.to_string_lossy().into_owned());
    if let Some(c) = cover {
        a.push("-i".into());
        a.push(c.to_string_lossy().into_owned());
        a.extend(
            [
                "-map",
                "0:a:0",
                "-map",
                "1:v:0",
                "-c:v",
                "mjpeg",
                "-q:v",
                "2",
                "-pix_fmt",
                "yuvj420p",
                "-vf",
                &format!("crop='min(iw,ih)':'min(iw,ih)',scale={0}:{0}:flags=lanczos", st.cover_px()),
                "-disposition:v",
                "attached_pic",
                "-metadata:s:v",
                "title=Album cover",
                "-metadata:s:v",
                "comment=Cover (front)",
            ]
            .map(String::from),
        );
    } else {
        a.extend(["-map", "0:a:0"].map(String::from));
    }
    // the sound was already made smaller once, so "best" spends all an MP3 can:
    // V0 added about 5 dB more noise
    let rate = if st.quality.is_empty() { "320" } else { st.quality.as_str() };
    let down = peak_db(audio).map(turn_down).unwrap_or(0.0);
    if down > 0.05 {
        a.extend(["-af".into(), format!("volume=-{down:.2}dB:precision=float")]);
    }
    a.extend(["-c:a".into(), "libmp3lame".into(), "-b:a".into(), format!("{rate}k")]);
    a.extend(["-ar", "44100", "-map_metadata", "-1", "-id3v2_version", "3", "-write_id3v1", "1"].map(String::from));
    let mut meta = |k: &str, v: &str| {
        if !v.is_empty() {
            a.push("-metadata".into());
            a.push(format!("{k}={v}"));
        }
    };
    meta("title", &crate::names::shown_title(&t.title));
    meta("artist", &t.artist);
    meta("album", &t.album);
    meta("album_artist", &t.album_artist);
    if t.track_no > 0 {
        meta("track", &if t.track_count >= t.track_no { format!("{}/{}", t.track_no, t.track_count) } else { t.track_no.to_string() });
    }
    if t.disc_no > 0 {
        meta("disc", &if t.disc_count >= t.disc_no { format!("{}/{}", t.disc_no, t.disc_count) } else { t.disc_no.to_string() });
    }
    meta("date", &t.year);
    meta("genre", &t.genre);
    if t.explicit {
        meta("ITUNESADVISORY", "1");
    }
    let partial = out.parent().unwrap_or(Path::new(".")).join(format!(".partial-{tag}.mp3"));
    a.extend(["-f".into(), "mp3".into(), partial.to_string_lossy().into_owned()]);
    if let Err(e) = tools::run_tool(&tools::ffmpeg(), &a) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("convert: {e}"));
    }
    std::fs::rename(&partial, out).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- renaming

/// One rename pass at a time: two at once lose track of files.
pub static RENAME_MU: Mutex<()> = Mutex::new(());
static RENAME_MORE: AtomicBool = AtomicBool::new(false);

/// Renames every playlist's files to the current pattern. Calls while a pass
/// runs are folded into one more pass afterwards.
pub fn rename_all() {
    let _j = crate::doze::job();
    RENAME_MORE.store(true, Ordering::SeqCst);
    while RENAME_MORE.load(Ordering::SeqCst) {
        let Ok(_g) = RENAME_MU.try_lock() else { return };
        while RENAME_MORE.swap(false, Ordering::SeqCst) {
            let list: Vec<String> = cfg().playlists.iter().filter(|p| !p.dir.is_empty()).map(|p| p.id.clone()).collect();
            for id in list {
                let Some(p) = playlist(&id) else { continue };
                if !p.state.is_empty() {
                    continue; // a running sync renames at its end
                }
                let dir = p.folder().unwrap();
                let mut man = load_manifest(&dir);
                if man.tracks.is_empty() {
                    continue;
                }
                let tracks: Vec<Track> = man.order.iter().map(|id| Track { id: id.clone(), ..Default::default() }).collect();
                rename_to_titles(&dir, &tracks, &mut man, &HashSet::new(), &p.name);
                save_manifest(&dir, &mut man);
                platform::media_scan(&dir);
            }
        }
    }
}

/// Gives every file mp3mkr made its name in the chosen pattern. Returns the
/// names in use (lower case) for new downloads.
pub fn rename_to_titles(dir: &Path, tracks: &[Track], man: &mut Manifest, redo: &HashSet<String>, playlist: &str) -> HashSet<String> {
    let mut used = HashSet::new();
    let ours: HashSet<String> = man.tracks.values().map(|e| e.file.to_lowercase()).collect();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for de in rd.flatten() {
            let n = de.file_name().to_string_lossy().to_lowercase();
            if !ours.contains(&n) {
                used.insert(n); // never take the name of a file we did not make
            }
        }
    }
    let mut pos: HashMap<String, i64> = HashMap::new();
    for (i, t) in tracks.iter().enumerate() {
        pos.entry(t.id.clone()).or_insert(i as i64 + 1);
        if !t.title.is_empty() {
            if let Some(e) = man.tracks.get_mut(&t.id) {
                merge_meta(e, t);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut order = Vec::new();
    for t in tracks {
        if man.tracks.contains_key(&t.id) && !redo.contains(&t.id) && seen.insert(t.id.clone()) {
            order.push(t.id.clone());
        }
    }
    for id in man.tracks.keys() {
        // files not in the playlist order (should not happen)
        if !seen.contains(id) && !redo.contains(id) {
            order.push(id.clone());
        }
    }
    struct Mv {
        id: String,
        from: String,
        tmp: String,
        to: String,
    }
    let mut moves: Vec<Mv> = Vec::new();
    for id in &order {
        let e = man.tracks.get_mut(id).unwrap();
        fill_from_tags(e, &dir.join(&e.file));
        let want = unique_name(&sanitize(&file_base(&entry_info(e, *pos.get(id).unwrap_or(&0), tracks.len() as i64, playlist))), &used);
        used.insert(want.to_lowercase());
        if want != e.file {
            let tmp = format!(".mp3mkr-rename-{}.tmp", moves.len());
            moves.push(Mv { id: id.clone(), from: e.file.clone(), tmp, to: want });
        }
    }
    // two steps, so names can be swapped safely
    for m in moves.iter_mut() {
        if std::fs::rename(dir.join(&m.from), dir.join(&m.tmp)).is_err() {
            m.tmp.clear();
            used.insert(man.tracks[&m.id].file.to_lowercase());
        }
    }
    let mut n = 0;
    for m in &moves {
        if m.tmp.is_empty() {
            continue;
        }
        let e = man.tracks.get_mut(&m.id).unwrap();
        // a file that could not be moved away keeps its name
        let taken = std::fs::symlink_metadata(dir.join(&m.to)).is_ok();
        if !taken && std::fs::rename(dir.join(&m.tmp), dir.join(&m.to)).is_ok() {
            e.file = m.to.clone();
            n += 1;
        } else if std::fs::rename(dir.join(&m.tmp), dir.join(&m.from)).is_err() {
            e.file = m.tmp.clone();
        }
    }
    if n > 0 {
        logf!("  renamed {n} file(s)");
    }
    used
}
