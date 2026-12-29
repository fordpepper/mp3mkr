//! Songs that were taken off YouTube: what they were called and why they are
//! gone. YouTube only still says why; the name comes from the Internet
//! Archive's copy of the video's page, when there is one. With the name,
//! another upload of the song is looked for.

use crate::net;
use crate::state::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
pub struct Lost {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub why: String,
    /// seconds, 0 when not known
    #[serde(default, skip_serializing_if = "is_zero")]
    pub dur: i64,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn file() -> std::path::PathBuf {
    paths().cdir.join("lost.json")
}

static KNOWN: LazyLock<Mutex<BTreeMap<String, Lost>>> =
    LazyLock::new(|| Mutex::new(std::fs::read(file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()));
/// One look-up at a time.
static BUSY: Mutex<()> = Mutex::new(());

pub fn get(id: &str) -> Option<Lost> {
    KNOWN.lock().unwrap().get(id).cloned()
}

/// How many are known: the page and the terminal load the songs again when it changes.
pub fn count() -> usize {
    KNOWN.lock().unwrap().len()
}

/// Finds out about songs that are not known yet, in the background.
pub fn look_up(ids: Vec<String>) {
    let ids: Vec<String> = ids.into_iter().filter(|i| get(i).is_none()).take(50).collect();
    if ids.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let _j = crate::doze::job();
        let _one = BUSY.lock().unwrap();
        let mut named = Vec::new();
        for id in ids {
            if quitting() {
                return;
            }
            if get(&id).is_some() {
                continue;
            }
            // not reachable: again at the next check
            let Ok(mut x) = name(&id) else { continue };
            x.why = reason(&id);
            if !x.title.is_empty() {
                named.push(id.clone());
            }
            logf!("taken off YouTube: {} (youtu.be/{id}){}", if x.title.is_empty() { "a song without a known name".into() } else { format!("{} - {}", x.artist, x.title) }, if x.why.is_empty() { String::new() } else { format!(": {}", x.why) });
            let all = {
                let mut k = KNOWN.lock().unwrap();
                k.insert(id, x);
                serde_json::to_vec_pretty(&*k).unwrap_or_default()
            };
            let _ = std::fs::write(file(), all);
            push_state();
        }
        // their playlists are read again, so another upload of them is looked for
        let lists: Vec<String> = crate::sync::LISTS.lock().unwrap().iter().filter(|(_, l)| l.lost.iter().any(|i| named.iter().any(|n| n == crate::sources::base_id(i)))).map(|(p, _)| p.clone()).collect();
        for p in lists {
            crate::sync::check_playlist(&p);
        }
    });
}

/// Title, artist and length from the oldest archived page; empty when there is none.
fn name(id: &str) -> Result<Lost, String> {
    let (code, b) = net::get_status(&format!("https://web.archive.org/web/1id_/https://www.youtube.com/watch?v={id}"))?;
    match code {
        200 if b.is_empty() => Err("the page did not arrive".into()),
        200 => Ok(parse(&String::from_utf8_lossy(&b))),
        404 => Ok(Default::default()),
        c => Err(format!("HTTP {c}")),
    }
}

fn parse(page: &str) -> Lost {
    static OVERLAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""playerOverlayVideoDetailsRenderer":\{"title":\{"simpleText":("(?:[^"\\]|\\.)*")\},"subtitle":\{"runs":\[\{"text":("(?:[^"\\]|\\.)*")"#).unwrap()
    });
    static DETAILS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""videoDetails":\{"videoId":"[^"]*","title":("(?:[^"\\]|\\.)*").*?"author":("(?:[^"\\]|\\.)*")"#).unwrap());
    static LENGTH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""videoDetails":\{[^{}]*?"lengthSeconds":"(\d+)""#).unwrap());
    let text = |s: &str| serde_json::from_str::<String>(s).unwrap_or_default();
    let Some(c) = DETAILS.captures(page).or_else(|| OVERLAY.captures(page)) else { return Default::default() };
    let dur = LENGTH.captures(page).and_then(|c| c[1].parse().ok()).unwrap_or(0);
    Lost { title: text(&c[1]), artist: text(&c[2]).trim_end_matches(" - Topic").to_string(), why: String::new(), dur }
}

/// What YouTube says about the video now.
fn reason(id: &str) -> String {
    let body = serde_json::json!({"context": {"client": {"clientName": "ANDROID_VR", "clientVersion": "1.60.19", "hl": "en"}}, "videoId": id}).to_string();
    let Ok((200, b)) = net::post_json("https://www.youtube.com/youtubei/v1/player?prettyPrint=false", &body, &[]) else { return String::new() };
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap_or_default();
    v["playabilityStatus"]["reason"].as_str().unwrap_or("").trim().trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn archived_pages() {
        let a = r#"x"playerOverlayVideoDetailsRenderer":{"title":{"simpleText":"Say \"Hi\" \u0026 Go"},"subtitle":{"runs":[{"text":"Some Band - Topic"},{"text":" "}"#;
        let x = super::parse(a);
        assert_eq!((x.title.as_str(), x.artist.as_str(), x.dur), ("Say \"Hi\" & Go", "Some Band", 0));
        let b = r#""videoDetails":{"videoId":"abc","title":"Old Song","lengthSeconds":"3","author":"Her","x":1}"#;
        let x = super::parse(b);
        assert_eq!((x.title.as_str(), x.artist.as_str(), x.dur), ("Old Song", "Her", 3));
        assert_eq!(super::parse("<title> - YouTube</title>"), super::Lost::default());
    }

    /// Asks the real services about a video taken off YouTube:
    /// LOST_ID=… cargo test -- --ignored lost
    #[test]
    #[ignore]
    fn lost_live() {
        let id = std::env::var("LOST_ID").unwrap_or_default();
        let t = std::time::Instant::now();
        println!("{:?} {:?}", super::name(&id), t.elapsed());
        println!("{:?} {:?}", super::reason(&id), t.elapsed());
    }
}
