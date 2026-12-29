//! Automatic checks (every N minutes, at a time of day, only on Wi-Fi), and
//! stopping mp3mkr when nothing needs it.

use crate::platform;
use crate::state::*;
use crate::sync;
use crate::{app_mode, no_browser, server_mode};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::Duration;

/// Started for a check that is due: by the phone's alarm, or by waiting with little memory.
pub static WOKEN: LazyLock<bool> = LazyLock::new(|| std::env::var("MP3MKR_WAKE").map(|v| !v.is_empty()).unwrap_or(false) || crate::doze::resumed().is_some());
static AUTO_RUNNING: AtomicBool = AtomicBool::new(false);
pub static HAD_WINDOW: AtomicBool = AtomicBool::new(false);
/// quit means quit: no alarm for the next check until mp3mkr is opened again
pub static NO_WAKE: AtomicBool = AtomicBool::new(false);
static LAST_NEXT: AtomicI64 = AtomicI64::new(-1);
static WIFI_RETRY: Mutex<Option<T>> = Mutex::new(None);
static LAST_WIFI: AtomicBool = AtomicBool::new(true);
/// The scheduler's first decision was made.
static FIRST_TICK: LazyLock<(Mutex<bool>, Condvar)> = LazyLock::new(|| (Mutex::new(false), Condvar::new()));

fn first_tick_done() {
    let (m, c) = &*FIRST_TICK;
    *m.lock().unwrap() = true;
    c.notify_all();
}
fn first_tick_passed() -> bool {
    *FIRST_TICK.0.lock().unwrap()
}

pub fn scheduler() {
    {
        let mut c = cfg();
        if !*WOKEN || c.last_auto.is_zero() {
            c.last_auto = T::now(); // the page checks when it opens; that counts as the first
        }
    }
    let mut wait = if *WOKEN { Duration::ZERO } else { Duration::from_secs(20) }; // the alarm went off because a check is due
    loop {
        if !sleep_or_quit(wait) {
            first_tick_done();
            return;
        }
        if !wait.is_zero() {
            first_tick_done();
        }
        wait = Duration::from_secs(20);
        tell_next_wake();
        let (s, daily, every) = {
            let mut c = cfg();
            let s = c.settings().clone();
            let daily = !s.daily_at.is_empty() && c.last_daily != today() && hhmm_now() >= s.daily_at;
            let every = s.every_min > 0 && c.last_auto.since() >= Duration::from_secs(s.every_min as u64 * 60);
            (s, daily, every)
        };
        let (mut daily, mut every) = (daily, every);
        if !s.background && !window_open() && !no_browser() {
            // closed and not meant to check while closed (e.g. an old alarm)
            daily = false;
            every = false;
        }
        if !daily && !every {
            first_tick_done();
            continue;
        }
        if s.wifi_only {
            let (ok, how) = platform::on_wifi();
            if ok != LAST_WIFI.swap(ok, Ordering::SeqCst) {
                if ok {
                    logf!("back on {how}, automatic checks resume");
                } else {
                    logf!("not on Wi-Fi, skipping automatic checks until it is");
                }
            }
            if !ok {
                *WIFI_RETRY.lock().unwrap() = Some(T::now().add(Duration::from_secs(15 * 60)));
                first_tick_done();
                continue; // again on the next tick, so it runs as soon as Wi-Fi is back
            }
        }
        {
            let mut c = cfg();
            c.last_auto = T::now();
            if daily {
                c.last_daily = today();
            }
            save_config(&c);
        }
        AUTO_RUNNING.store(true, Ordering::SeqCst);
        first_tick_done();
        auto_check(s.auto_sync);
        AUTO_RUNNING.store(false, Ordering::SeqCst);
        tell_next_wake();
    }
}

/// When the next automatic check is due (None: none, or not checking while closed).
pub fn next_wake() -> Option<T> {
    if !cur().background {
        return None;
    }
    next_check()
}

/// When the next automatic check is due, while mp3mkr runs.
pub fn next_check() -> Option<T> {
    let mut c = cfg();
    let s = c.settings().clone();
    if !s.has_schedule() {
        return None;
    }
    let mut t: Option<T> = None;
    if s.every_min > 0 {
        t = Some(c.last_auto.add(Duration::from_secs(s.every_min as u64 * 60)));
    }
    if !s.daily_at.is_empty() {
        let now = local_now();
        let (h, m) = s.daily_at.split_once(':').map(|(h, m)| (h.parse::<i8>().unwrap_or(0), m.parse::<i8>().unwrap_or(0))).unwrap_or((0, 0));
        if let Ok(mut d) = now.date().at(h, m, 0, 0).to_zoned(now.time_zone().clone()) {
            if c.last_daily == today() {
                d = d.tomorrow().unwrap_or(d);
            }
            let dt = T(d.timestamp());
            if t.map(|t| dt.before(&t)).unwrap_or(true) {
                t = Some(dt);
            }
        }
    }
    let mut t = t?;
    if let Some(r) = *WIFI_RETRY.lock().unwrap() {
        if t.before(&r) {
            t = r;
        }
    }
    let min = T::now().add(Duration::from_secs(60));
    if t.before(&min) {
        t = min;
    }
    Some(t)
}

/// Lets the Android app set an alarm for the next check, so mp3mkr does not
/// have to keep running in between.
pub fn tell_next_wake() {
    if !app_mode() || NO_WAKE.load(Ordering::SeqCst) {
        return;
    }
    let ms = next_wake().map(|t| t.unix_ms()).unwrap_or(0);
    if LAST_NEXT.swap(ms, Ordering::SeqCst) != ms {
        platform::app_msg("NEXT", &[&ms.to_string()]);
    }
}

/// Whether anything still needs mp3mkr running.
pub fn needed() -> bool {
    if server_mode() {
        return true; // a server runs until it is stopped
    }
    if window_open() || AUTO_RUNNING.load(Ordering::SeqCst) {
        return true;
    }
    if !first_tick_passed() && *WOKEN {
        return true; // the check the alarm was for has not run yet
    }
    if busy_now() && !PAUSED_ALL.load(Ordering::SeqCst) {
        return true;
    }
    if app_mode() {
        return false; // the phone's alarm wakes us for the next check
    }
    let s = cur();
    // also to copy to a stick when it is plugged in
    (s.background || no_browser()) && (s.has_schedule() || !s.copy_to.is_empty())
}

/// Stops mp3mkr once nothing needs it: no window, nothing syncing, no checks
/// due while closed. Waits a little first (a reload reconnects within a second).
pub fn idle_quit() {
    let mut idle = std::time::Instant::now();
    while sleep_or_quit(Duration::from_secs(1)) {
        if needed() {
            idle = std::time::Instant::now();
            if may_doze(0) {
                crate::doze::wait(next_check().map(|t| t.unix_ms() / 1000).unwrap_or(0), &cur().copy_to, None);
            }
            continue;
        }
        let had = HAD_WINDOW.load(Ordering::SeqCst);
        let grace = if *WOKEN && !had {
            Duration::from_secs(2)
        } else if app_mode() {
            Duration::from_secs(40) // screen off for a moment, switching apps
        } else if !had && !no_browser() {
            Duration::from_secs(90) // the browser is still starting
        } else {
            Duration::from_secs(12)
        };
        if idle.elapsed() < grace {
            continue;
        }
        tell_next_wake();
        logf!("nothing to do, quitting");
        stop_app();
        return;
    }
}

/// Nothing is going on (with `windows`: no window but the terminal's own), so mp3mkr
/// can wait with little memory.
pub fn may_doze(windows: usize) -> bool {
    HUB.count() <= windows
        && first_tick_passed()
        && !AUTO_RUNNING.load(Ordering::SeqCst)
        && !busy_now()
        && crate::copy::status().is_null()
        && !quitting()
        && crate::doze::quiet()
        && !app_mode()
}

/// Checks every idle playlist, then syncs or notifies.
fn auto_check(auto_sync: bool) {
    let list: Vec<String> = cfg().playlists.iter().filter(|p| p.state.is_empty()).map(|p| p.id.clone()).collect();
    let mut changed = Vec::new();
    for id in list {
        sync::check_playlist(&id);
        if let Some(p) = cfg().playlists.iter().find(|p| p.id == id) {
            if p.state.is_empty() && p.error.is_empty() && p.added + p.removed > 0 {
                changed.push((p.id.clone(), p.name.clone(), p.added, p.removed));
            }
        }
    }
    if changed.is_empty() {
        return;
    }
    if !auto_sync {
        if !window_open() {
            let parts: Vec<String> = changed.iter().map(|(_, n, a, r)| format!("{n}: {}", change_text(*a, *r))).collect();
            platform::notify("Playlists changed", &parts.join("\n"));
        }
        return;
    }
    for (id, name, add, rm) in changed {
        {
            let mut c = cfg();
            let Some(p) = c.find(&id) else { continue };
            if !p.state.is_empty() {
                continue;
            }
            p.state = "syncing".into(); // claim it, like the Sync button does
        }
        logf!("automatic sync of {name} ({})", change_text(add, rm));
        sync::sync_playlist(&id);
        let failed = cfg().playlists.iter().find(|p| p.id == id).and_then(|p| p.failed.as_ref().map(|f| f.len())).unwrap_or(0);
        if !window_open() {
            let msg = if failed > 0 {
                format!("{name} synced, {failed} song(s) failed")
            } else {
                format!("{name} is up to date ({})", change_text(add, rm))
            };
            platform::notify("Synced", &msg);
        }
    }
}

pub fn change_text(add: i64, rm: i64) -> String {
    let mut s = Vec::new();
    if add > 0 {
        s.push(format!("{add} new"));
    }
    if rm > 0 {
        s.push(format!("{rm} removed"));
    }
    s.join(", ")
}
