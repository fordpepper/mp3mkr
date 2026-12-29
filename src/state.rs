//! Data that is saved (playlists, settings, per-folder manifests) and the
//! state shared by every part of the program.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

// ---------------------------------------------------------------- time

/// A point in time as the Go version wrote it: RFC 3339 in JSON, and
/// "0001-01-01T00:00:00Z" for "never".
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct T(pub jiff::Timestamp);

static ZERO: LazyLock<jiff::Timestamp> = LazyLock::new(|| "0001-01-01T00:00:00Z".parse().unwrap());

impl Default for T {
    fn default() -> Self {
        T(*ZERO)
    }
}
impl T {
    pub fn now() -> T {
        T(jiff::Timestamp::now())
    }
    pub fn is_zero(&self) -> bool {
        self.0 == *ZERO
    }
    /// Time since then (zero time: very long ago).
    pub fn since(&self) -> Duration {
        if self.is_zero() {
            return Duration::from_secs(u64::MAX / 4);
        }
        let d = jiff::Timestamp::now().as_nanosecond() - self.0.as_nanosecond();
        if d <= 0 {
            Duration::ZERO
        } else {
            Duration::from_nanos(d.min(u64::MAX as i128) as u64)
        }
    }
    pub fn add(&self, d: Duration) -> T {
        T(self.0.checked_add(jiff::SignedDuration::try_from(d).unwrap_or_default()).unwrap_or(self.0))
    }
    pub fn unix_ms(&self) -> i64 {
        self.0.as_millisecond()
    }
    pub fn before(&self, o: &T) -> bool {
        self.0 < o.0
    }
}
impl Serialize for T {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if self.is_zero() {
            s.serialize_str("0001-01-01T00:00:00Z")
        } else {
            s.serialize_str(&self.0.to_string())
        }
    }
}
impl<'de> Deserialize<'de> for T {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(s.parse::<jiff::Timestamp>().map(T).unwrap_or_default())
    }
}

/// Local time now (the phone's or computer's time zone).
pub fn local_now() -> jiff::Zoned {
    jiff::Zoned::now()
}
pub fn today() -> String {
    local_now().strftime("%Y-%m-%d").to_string()
}
pub fn hhmm_now() -> String {
    local_now().strftime("%H:%M").to_string()
}

// ---------------------------------------------------------------- saved data

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Playlist {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub service: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub cover: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub synced: i64,
    #[serde(default)]
    pub added: i64,
    #[serde(default)]
    pub removed: i64,
    #[serde(default)]
    pub checked: T,
    #[serde(default, rename = "lastSync")]
    pub last_sync: T,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub warning: String,
    #[serde(default)]
    pub failed: Option<Vec<String>>,
    #[serde(default)]
    pub pending: Option<Vec<String>>,
    #[serde(default)]
    pub gone: Option<Vec<String>>,
    // runtime only
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub speed: f64,
    #[serde(default)]
    pub eta: i64,
    #[serde(default, rename = "finishAt")]
    pub finish_at: i64,
    #[serde(default)]
    pub done: i64,
    #[serde(default)]
    pub todo: i64,
    #[serde(default)]
    pub progress: String,
}

impl Playlist {
    /// The folder the songs are in ("" until the playlist was first read).
    pub fn folder(&self) -> Option<PathBuf> {
        if self.dir.is_empty() {
            None
        } else {
            Some(clean(&Path::new(&self.root).join(&self.dir)))
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Settings {
    #[serde(default)]
    pub theme: String,
    #[serde(default, rename = "everyMin")]
    pub every_min: i64,
    #[serde(default, rename = "dailyAt")]
    pub daily_at: String,
    #[serde(default, rename = "wifiOnly")]
    pub wifi_only: bool,
    #[serde(default, rename = "autoSync")]
    pub auto_sync: bool,
    #[serde(default)]
    pub quality: String,
    #[serde(default)]
    pub clean: bool,
    #[serde(default, rename = "coverPx")]
    pub cover_px: i64,
    #[serde(default)]
    pub workers: i64,
    #[serde(default)]
    pub naming: String,
    #[serde(default, rename = "keepRemoved")]
    pub keep_removed: bool,
    #[serde(default)]
    pub background: bool,
    #[serde(default, rename = "startAtLogin")]
    pub start_at_login: bool,
    #[serde(default)]
    pub quiet: bool,
    /// the page's colours: a built-in palette's id or one of `palettes`
    #[serde(default)]
    pub palette: String,
    /// palettes the user made
    #[serde(default)]
    pub palettes: Vec<Palette>,
    /// the words of each song go into its file
    #[serde(default)]
    pub lyrics: bool,
    /// loud songs are turned down, so all play about as loud
    #[serde(default)]
    pub level: bool,
    /// a folder on a USB stick or MP3 player that gets a copy of every song
    #[serde(default, rename = "copyTo")]
    pub copy_to: String,
    /// song names without their (…) and […] parts, in files, tags and lists
    #[serde(default)]
    pub plain: bool,
}

/// Colours the user made: a main and a second colour (#rrggbb).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub a: String,
    #[serde(default)]
    pub b: String,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: String::new(),
            every_min: 10,
            daily_at: String::new(),
            wifi_only: false,
            auto_sync: false,
            quality: String::new(),
            clean: false,
            cover_px: 0,
            workers: 0,
            naming: String::new(),
            keep_removed: false,
            background: crate::is_android(),
            start_at_login: false,
            quiet: false,
            palette: String::new(),
            palettes: Vec::new(),
            lyrics: false,
            level: false,
            copy_to: String::new(),
            plain: false,
        }
    }
}

impl Settings {
    /// Downloads at once: the chosen number, or one that fits the memory.
    pub fn workers(&self) -> usize {
        if self.workers < 1 {
            auto_workers()
        } else {
            self.workers as usize
        }
    }
    pub fn cover_px(&self) -> i64 {
        if self.cover_px < 100 {
            500
        } else {
            self.cover_px
        }
    }
    pub fn has_schedule(&self) -> bool {
        self.every_min > 0 || !self.daily_at.is_empty()
    }
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
pub struct Config {
    #[serde(default)]
    pub playlists: Vec<Playlist>,
    #[serde(default, rename = "lastRoot")]
    pub last_root: String,
    /// new playlists go straight into that folder, without one of their own
    #[serde(default, rename = "lastFlat", skip_serializing_if = "std::ops::Not::not")]
    pub last_flat: bool,
    #[serde(default, rename = "serverKey", skip_serializing_if = "String::is_empty")]
    pub server_key: String,
    #[serde(default, rename = "ytdlpUpdated")]
    pub ytdlp_upd: T,
    #[serde(default, rename = "ytdlpVersion")]
    pub ytdlp_ver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<Settings>,
    #[serde(default, rename = "lastDaily", skip_serializing_if = "String::is_empty")]
    pub last_daily: String,
    #[serde(default, rename = "lastAuto")]
    pub last_auto: T,
}

impl Config {
    pub fn settings(&mut self) -> &mut Settings {
        self.settings.get_or_insert_with(Settings::default)
    }
    pub fn find(&mut self, id: &str) -> Option<&mut Playlist> {
        self.playlists.iter_mut().find(|p| p.id == id)
    }
}

/// One song in a manifest (what mp3mkr made in a folder).
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct MEntry {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub dur: i64,
    #[serde(default)]
    pub yt: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub album: String,
    #[serde(default, rename = "albumArtist", skip_serializing_if = "String::is_empty")]
    pub album_artist: String,
    #[serde(default, rename = "trackNo", skip_serializing_if = "is_zero")]
    pub track_no: i64,
    #[serde(default, rename = "discNo", skip_serializing_if = "is_zero")]
    pub disc_no: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub year: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub genre: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tagged: bool,
    /// the song search version that found it (0: before 2.1)
    #[serde(default, skip_serializing_if = "is_zero")]
    pub m: i64,
    /// the cover rules it was saved with (0: before 4.0, the cover may be another record's)
    #[serde(default, skip_serializing_if = "is_zero")]
    pub c: i64,
    /// how the sound was made (0: before 4.0, V0 without room for loud parts)
    #[serde(default, skip_serializing_if = "is_zero")]
    pub q: i64,
    /// its words: 1 in the file, 2 none known
    #[serde(default, skip_serializing_if = "is_zero")]
    pub ly: i64,
    /// how many volume steps (1.5 dB) it was turned by for "same volume"
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub g: i32,
    /// its volume was looked at for "same volume"
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lv: bool,
    /// its title tag was written without the (…) and […] parts
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pt: bool,
}

fn is_zero32(n: &i32) -> bool {
    *n == 0
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
pub struct Manifest {
    #[serde(default)]
    pub url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    #[serde(default)]
    pub tracks: BTreeMap<String, MEntry>,
}

/// A song read from a playlist.
#[derive(Clone, Default, Debug)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub track_no: i64,
    pub track_count: i64,
    pub disc_no: i64,
    pub disc_count: i64,
    pub year: String,
    pub genre: String,
    pub dur_ms: i64,
    pub explicit: bool,
    pub cover: String,
    /// the cover (and, from YouTube Music, names and record) is the service's own for this song
    pub exact: bool,
    pub ytid: String,
    pub index: usize,
    pub err: String,
}

// ---------------------------------------------------------------- globals

pub struct Paths {
    pub cfg: PathBuf,
    pub man_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub cdir: PathBuf,
}
pub static PATHS: OnceLock<Paths> = OnceLock::new();
pub fn paths() -> &'static Paths {
    PATHS.get().expect("paths set at start")
}

pub static CFG: LazyLock<Mutex<Config>> = LazyLock::new(|| Mutex::new(Config::default()));

/// The config, locked. Keep it short: never block (network, programs) while holding it.
pub fn cfg() -> MutexGuard<'static, Config> {
    CFG.lock().unwrap_or_else(|e| e.into_inner())
}

/// A copy of the settings.
pub fn cur() -> Settings {
    cfg().settings().clone()
}

pub fn load_config() {
    let mut c: Config = std::fs::read(&paths().cfg)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    for p in c.playlists.iter_mut() {
        p.state.clear();
        p.phase.clear();
        p.progress.clear();
        p.done = 0;
        p.todo = 0;
        p.speed = 0.0;
        p.eta = 0;
        p.finish_at = 0;
    }
    *cfg() = c;
}

/// Saves the config; call with the lock held (pass the guarded value).
pub fn save_config(c: &Config) {
    if let Ok(b) = serde_json::to_vec_pretty(c) {
        let _ = write_atomic(&paths().cfg, &b);
    }
}

pub fn write_atomic(path: &Path, b: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    std::fs::write(&tmp, b)?;
    std::fs::rename(&tmp, path)
}

/// Lexically cleaned path (like Go's filepath.Clean, without touching the disk).
pub fn clean(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

pub fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() {
        clean(p)
    } else {
        clean(&std::env::current_dir().unwrap_or_default().join(p))
    }
}

// ---------------------------------------------------------------- live updates (server-sent events)

pub struct Hub {
    subs: Mutex<Vec<(u64, SyncSender<Arc<Vec<u8>>>)>>,
    next: std::sync::atomic::AtomicU64,
}
pub static HUB: LazyLock<Hub> = LazyLock::new(|| Hub { subs: Mutex::new(Vec::new()), next: Default::default() });

impl Hub {
    pub fn send(&self, event: &str, v: &impl Serialize) {
        let b = serde_json::to_string(v).unwrap_or_default();
        let msg = Arc::new(format!("event: {event}\ndata: {b}\n\n").into_bytes());
        // a full queue means a stuck window: it misses this one
        for (_, s) in self.subs.lock().unwrap().iter() {
            let _ = s.try_send(msg.clone());
        }
    }
    pub fn subscribe(&self) -> (u64, Receiver<Arc<Vec<u8>>>) {
        let (tx, rx) = sync_channel(1024);
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.subs.lock().unwrap().push((id, tx));
        (id, rx)
    }
    pub fn unsubscribe(&self, id: u64) {
        self.subs.lock().unwrap().retain(|(i, _)| *i != id);
    }
    pub fn count(&self) -> usize {
        self.subs.lock().unwrap().len()
    }
}

pub fn window_open() -> bool {
    HUB.count() > 0
}

pub fn toast(msg: &str) {
    HUB.send("toast", &msg);
}

// the log: printed, written to mp3mkr.log, and kept for windows opened later
pub static LOG_RING: LazyLock<Mutex<Vec<BTreeMap<&'static str, String>>>> = LazyLock::new(|| Mutex::new(Vec::new()));
pub static LOG_FILE: OnceLock<Mutex<std::fs::File>> = OnceLock::new();
const LOG_KEEP: usize = 3000;

/// Off in the terminal version: the log is shown in its own view instead.
pub static LOG_STDERR: AtomicBool = AtomicBool::new(true);

pub fn log_line(s: String) {
    use std::io::Write;
    let now = local_now();
    let line = format!("{} {}\n", now.strftime("%Y/%m/%d %H:%M:%S"), s);
    if LOG_STDERR.load(Ordering::Relaxed) {
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
    if let Some(f) = LOG_FILE.get() {
        let _ = f.lock().unwrap().write_all(line.as_bytes());
    }
    let mut e = BTreeMap::new();
    e.insert("t", now.strftime("%H:%M:%S").to_string());
    e.insert("msg", s);
    let mut ring = LOG_RING.lock().unwrap();
    ring.push(e.clone());
    if ring.len() > LOG_KEEP {
        let cut = ring.len() - LOG_KEEP * 9 / 10;
        ring.drain(..cut);
    }
    HUB.send("log", &e); // while holding the ring: no line missed or doubled for new windows
}

#[macro_export]
macro_rules! logf {
    ($($a:tt)*) => { $crate::state::log_line(format!($($a)*)) };
}

/// Subscribes a new window and returns its queue and the log so far, together.
pub fn subscribe_with_backlog() -> (u64, Receiver<Arc<Vec<u8>>>, String) {
    let ring = LOG_RING.lock().unwrap();
    let (id, rx) = HUB.subscribe();
    let backlog = serde_json::to_string(&*ring).unwrap_or_else(|_| "[]".into());
    (id, rx, backlog)
}

// state pushes are combined: at most about five a second
static PUSH: LazyLock<(Mutex<bool>, Condvar)> = LazyLock::new(|| (Mutex::new(false), Condvar::new()));

pub fn push_state() {
    let (m, c) = &*PUSH;
    *m.lock().unwrap() = true;
    c.notify_one();
}

pub fn start_pusher() {
    std::thread::spawn(|| loop {
        {
            let (m, c) = &*PUSH;
            let mut g = m.lock().unwrap();
            while !*g {
                g = c.wait(g).unwrap();
            }
            *g = false;
        }
        let snap = crate::api::snapshot();
        HUB.send("state", &snap);
        crate::platform::hold_awake(busy_now() && !PAUSED_ALL.load(Ordering::SeqCst));
        std::thread::sleep(Duration::from_millis(200));
    });
}

pub fn busy_now() -> bool {
    cfg().playlists.iter().any(|p| !p.state.is_empty())
}

pub fn set_state(id: &str, f: impl FnOnce(&mut Playlist)) {
    {
        let mut c = cfg();
        if let Some(p) = c.find(id) {
            f(p);
        }
    }
    push_state();
}

/// "Pause downloads": every sync, also ones waiting their turn.
pub static PAUSED_ALL: AtomicBool = AtomicBool::new(false);

// quitting
pub static QUIT: AtomicBool = AtomicBool::new(false);
static QUIT_WAIT: LazyLock<(Mutex<bool>, Condvar)> = LazyLock::new(|| (Mutex::new(false), Condvar::new()));
pub fn stop_app() {
    QUIT.store(true, Ordering::SeqCst);
    let (m, c) = &*QUIT_WAIT;
    *m.lock().unwrap() = true;
    c.notify_all();
}
pub fn quitting() -> bool {
    QUIT.load(Ordering::SeqCst)
}
/// Sleeps, but wakes up early when mp3mkr quits. Returns false when quitting.
pub fn sleep_or_quit(d: Duration) -> bool {
    let (m, c) = &*QUIT_WAIT;
    let g = m.lock().unwrap();
    let (g, _) = c.wait_timeout_while(g, d, |q| !*q).unwrap();
    !*g
}

/// Small helper: a map for JSON answers.
pub fn obj() -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::new()
}

pub type Body = HashMap<String, serde_json::Value>;
pub fn bstr(b: &Body, k: &str) -> String {
    b.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}
pub fn bbool(b: &Body, k: &str) -> bool {
    b.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
}

/// Each download runs yt-dlp (about 100 MB): fewer at once on small machines and phones.
pub fn auto_workers() -> usize {
    static N: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        if crate::is_android() {
            return 2;
        }
        match crate::platform::total_memory_mb() {
            Some(m) if m >= 7 * 1024 => 4,
            Some(m) if m >= 3500 => 3,
            Some(_) => 2,
            None => 4,
        }
    })
}
