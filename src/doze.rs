//! Waiting with almost no memory (Linux). When nothing happened for half a minute,
//! mp3mkr starts itself anew in the same process as a small waiter, which keeps only
//! the port (and in the terminal, the screen as it is). Every few seconds the waiter
//! looks for a visitor on the port, a key or a new size of the terminal, the time of
//! the next check and the USB stick; then the whole of mp3mkr starts again in the
//! same process and goes on where it was.

use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds of nothing before mp3mkr waits with little memory.
pub const AFTER: i64 = 30;

static JOBS: AtomicUsize = AtomicUsize::new(0);
static LAST: AtomicI64 = AtomicI64::new(0);
/// The port's listener, kept while waiting.
static PORT_FD: AtomicI64 = AtomicI64::new(-1);

/// Something going on that waiting would end; held while it runs.
pub struct Job;

pub fn job() -> Job {
    JOBS.fetch_add(1, Ordering::SeqCst);
    touch();
    Job
}

impl Drop for Job {
    fn drop(&mut self) {
        JOBS.fetch_sub(1, Ordering::SeqCst);
        touch();
    }
}

/// Something happened: waiting starts later.
pub fn touch() {
    LAST.store(now(), Ordering::SeqCst);
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Nothing is going on, and nothing went on for a while.
pub fn quiet() -> bool {
    JOBS.load(Ordering::SeqCst) == 0 && now() - LAST.load(Ordering::SeqCst) >= AFTER
}

/// What the waiter hands back: why it woke, and how the screen was.
pub struct Resume {
    pub why: String,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fd: i32,
    /// the terminal's settings from before the screen, to put back at the end
    pub tios: String,
    /// where the cursor was on the screen
    pub focus: String,
}

static RESUMED: LazyLock<Option<Resume>> = LazyLock::new(|| {
    let p = std::env::var("MP3MKR_RESUME").ok()?;
    let get = |k: &str| p.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('='))).unwrap_or("").to_string();
    Some(Resume { why: get("why"), fd: get("fd").parse().ok()?, tios: get("tios"), focus: get("focus") })
});

/// Reads what the waiter handed back; first thing, before any thread starts, so
/// that programs started later do not get it.
pub fn init() {
    LazyLock::force(&RESUMED);
    std::env::remove_var("MP3MKR_RESUME");
    touch();
}

/// Started again by the waiter.
pub fn resumed() -> Option<&'static Resume> {
    RESUMED.as_ref()
}

/// The port as it was kept, when started again by the waiter.
pub fn listener() -> Option<std::net::TcpListener> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::FromRawFd;
        let fd = resumed()?.fd;
        unsafe {
            if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) != 0 {
                return None; // not open
            }
            return Some(std::net::TcpListener::from_raw_fd(fd));
        }
    }
    #[allow(unreachable_code)]
    None
}

/// The port the waiter keeps.
pub fn keep(l: &std::net::TcpListener) {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        PORT_FD.store(l.as_raw_fd() as i64, Ordering::SeqCst);
    }
    touch();
}

/// Waits with little memory until `at` (unix seconds, 0: no time), the stick at
/// `copy`, a visitor or (with `screen`: the terminal's settings and the cursor) a key.
/// Returns only when that could not be done (and then not again for a while).
pub fn wait(at: i64, copy: &str, screen: Option<(String, String)>) -> String {
    touch();
    if !cfg!(target_os = "linux") || crate::app_mode() {
        return "not here".into();
    }
    let fd = PORT_FD.load(Ordering::SeqCst);
    if fd < 0 {
        return "no port".into();
    }
    let mut p = format!("fd={fd}\nat={at}\ncopy={copy}\n");
    if let Some((tios, focus)) = &screen {
        p += &format!("tios={tios}\nfocus={focus}\n");
    }
    let when = if at > 0 {
        let t = jiff::Timestamp::from_second(at).map(|t| t.to_zoned(jiff::tz::TimeZone::system()).strftime("%H:%M").to_string()).unwrap_or_default();
        format!("until {t} or until something happens")
    } else {
        "until something happens".into()
    };
    logf!("Nothing to do: waiting with little memory {when}");
    // what is only in memory (like when the last check was) is read again after waiting
    crate::state::save_config(&crate::state::cfg());
    #[cfg(target_os = "linux")]
    unsafe {
        libc::fcntl(fd as i32, libc::F_SETFD, 0); // the port stays open
        let e = again("MP3MKR_DOZE", &p);
        libc::fcntl(fd as i32, libc::F_SETFD, libc::FD_CLOEXEC);
        logf!("could not wait with little memory: {e}");
        return e;
    }
    #[allow(unreachable_code)]
    "not here".into()
}

/// Starts this program anew in this process, with the same arguments and `var` set.
#[cfg(target_os = "linux")]
fn again(var: &str, val: &str) -> String {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let mut c = std::process::Command::new("/proc/self/exe");
    if let Some(a0) = args.next() {
        c.arg0(a0);
    }
    c.args(args).env_remove("MP3MKR_DOZE").env_remove("MP3MKR_RESUME").env(var, val);
    c.exec().to_string()
}

#[cfg(target_os = "linux")]
static SIG: AtomicI64 = AtomicI64::new(0);

#[cfg(target_os = "linux")]
extern "C" fn on_sig(s: libc::c_int) {
    SIG.store(s as i64, Ordering::SeqCst);
}

/// The waiter: runs first thing, when mp3mkr was asked to wait. Never returns then.
pub fn waiter() {
    #[cfg(target_os = "linux")]
    {
        let Some(p) = std::env::var_os("MP3MKR_DOZE") else { return };
        let p = p.to_string_lossy().into_owned();
        let get = |k: &str| p.lines().find_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('='))).unwrap_or("").to_string();
        let fd: i32 = get("fd").parse().unwrap_or(-1);
        let at: i64 = get("at").parse().unwrap_or(0);
        let copy = std::ffi::CString::new(get("copy")).unwrap_or_default();
        let screen = !get("tios").is_empty();
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let mut is_dir = || !copy.as_bytes().is_empty() && sys::stat(&copy, &mut st) && (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        let mut stick = is_dir();
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_sig as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // no SA_RESTART: a signal ends the poll
            let sigs: &[libc::c_int] = if screen { &[libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP, libc::SIGCONT] } else { &[] };
            for s in sigs {
                libc::sigaction(*s, &sa, std::ptr::null_mut());
            }
        }
        let (spans, n) = code_spans();
        for &(a, b) in &spans[..n] {
            sys::forget(a, b - a);
        }
        // only what follows stays in memory: the waiting itself, with the system's calls
        // made right here (not through other code of the program, which would be read again)
        let why = loop {
            let mut fds = [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: if screen { 0 } else { -1 }, events: libc::POLLIN, revents: 0 }];
            let n = sys::poll(&mut fds, 3000);
            match SIG.load(Ordering::SeqCst) as i32 {
                0 => {}
                libc::SIGWINCH | libc::SIGCONT => break "size",
                _ => break "end",
            }
            if n > 0 && fds[0].revents != 0 {
                break "visitor";
            }
            if n > 0 && fds[1].revents != 0 {
                break "key";
            }
            if at > 0 && sys::now() >= at {
                break "time"; // the wall clock: right also after the computer slept
            }
            let there = is_dir();
            if there && !stick {
                break "stick";
            }
            stick = there;
        };
        let e = again("MP3MKR_RESUME", &format!("{p}why={why}\n"));
        // cannot start again: nothing else to do
        eprintln!("mp3mkr could not start again: {e}");
        std::process::exit(1);
    }
}

/// The system calls of the waiting, made in place.
#[cfg(target_os = "linux")]
mod sys {
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    unsafe fn call(n: i64, a: usize, b: usize, c: usize) -> i64 {
        let r: i64;
        std::arch::asm!("syscall", inlateout("rax") n => r, in("rdi") a, in("rsi") b, in("rdx") c, lateout("rcx") _, lateout("r11") _, options(nostack));
        r
    }

    /// Drops the pages of program code from memory; they are read again when needed.
    #[inline(always)]
    pub fn forget(at: usize, len: usize) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            call(libc::SYS_madvise, at, len, libc::MADV_DONTNEED as usize);
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe {
            libc::madvise(at as *mut libc::c_void, len, libc::MADV_DONTNEED);
        }
    }

    #[inline(always)]
    pub fn poll(fds: &mut [libc::pollfd; 2], ms: i32) -> i64 {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            call(libc::SYS_poll, fds.as_mut_ptr() as usize, 2, ms as usize)
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe {
            libc::poll(fds.as_mut_ptr(), 2, ms) as i64
        }
    }

    /// Seconds since 1970, by the wall clock.
    #[inline(always)]
    pub fn now() -> i64 {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        #[cfg(target_arch = "x86_64")]
        unsafe {
            call(libc::SYS_clock_gettime, libc::CLOCK_REALTIME as usize, &mut t as *mut _ as usize, 0);
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe {
            libc::clock_gettime(libc::CLOCK_REALTIME, &mut t);
        }
        t.tv_sec
    }

    #[inline(always)]
    pub fn stat(p: &std::ffi::CStr, st: &mut libc::stat) -> bool {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            call(libc::SYS_stat, p.as_ptr() as usize, st as *mut _ as usize, 0) == 0
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe {
            libc::stat(p.as_ptr(), st) == 0
        }
    }
}

/// Where the program's code is in memory (the parts never written to): starting
/// needed all of it, the waiting only a little. Nothing it used stays behind.
#[cfg(target_os = "linux")]
fn code_spans() -> ([(usize, usize); 8], usize) {
    let mut spans = [(0, 0); 8];
    let mut n = 0;
    use std::io::BufRead;
    let (Ok(exe), Ok(f)) = (std::fs::read_link("/proc/self/exe"), std::fs::File::open("/proc/self/smaps")) else { return (spans, 0) };
    let exe = exe.to_string_lossy().into_owned();
    // a mapping of the program that was never written to (Anonymous: 0)
    let mut cur: Option<(usize, usize)> = None;
    let mut r = std::io::BufReader::with_capacity(4096, f);
    let mut line = String::new();
    while {
        line.clear();
        r.read_line(&mut line).map(|n| n > 0).unwrap_or(false)
    } {
        let line = line.trim_end();
        let first = line.split_whitespace().next().unwrap_or("");
        if first.contains('-') && first.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
            let f: Vec<&str> = line.split_whitespace().collect();
            let path = f.get(5..).map(|p| p.join(" ")).unwrap_or_default();
            let ours = f.len() >= 6 && (f[1] == "r-xp" || f[1] == "r--p") && path.trim_end_matches(" (deleted)") == exe.trim_end_matches(" (deleted)");
            cur = None;
            if ours {
                let (a, b) = first.split_once('-').unwrap();
                if let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) {
                    cur = Some((a, b));
                }
            }
        } else if let (Some(span), Some(kb)) = (cur, line.strip_prefix("Anonymous:")) {
            if kb.trim().trim_end_matches("kB").trim() == "0" && n < spans.len() {
                spans[n] = span;
                n += 1;
            }
            cur = None;
        }
    }
    (spans, n)
}
