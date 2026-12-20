//! Songs that were taken off YouTube: what they were called and why they are
//! gone. YouTube only still says why; the name comes from the Internet
//! Archive's copy of the video's page, when there is one.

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
        let _one = BUSY.lock().unwrap();
        for id in ids {
            if quitting() {
                return;
            }
            if get(&id).is_some() {
                continue;
            }
            // not reachable: again at the next check
            let Ok((title, artist)) = name(&id) else { continue };
            let x = Lost { title, artist, why: reason(&id) };
            logf!("taken off YouTube: {} (youtu.be/{id}){}", if x.title.is_empty() { "a song without a known name".into() } else { format!("{} - {}", x.artist, x.title) }, if x.why.is_empty() { String::new() } else { format!(": {}", x.why) });
            let all = {
                let mut k = KNOWN.lock().unwrap();
                k.insert(id, x);
                serde_json::to_vec_pretty(&*k).unwrap_or_default()
            };
            let _ = std::fs::write(file(), all);
            push_state();
        }
    });
}

/// Title and artist from the oldest archived page; empty when there is none.
fn name(id: &str) -> Result<(String, String), String> {
    let (code, b) = net::get_status(&format!("https://web.archive.org/web/1id_/https://www.youtube.com/watch?v={id}"))?;
    match code {
        200 if b.is_empty() => Err("the page did not arrive".into()),
        200 => Ok(parse(&String::from_utf8_lossy(&b))),
        404 => Ok(Default::default()),
        c => Err(format!("HTTP {c}")),
    }
}

fn parse(page: &str) -> (String, String) {
    static OVERLAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#""playerOverlayVideoDetailsRenderer":\{"title":\{"simpleText":("(?:[^"\\]|\\.)*")\},"subtitle":\{"runs":\[\{"text":("(?:[^"\\]|\\.)*")"#).unwrap()
    });
    static DETAILS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""videoDetails":\{"videoId":"[^"]*","title":("(?:[^"\\]|\\.)*").*?"author":("(?:[^"\\]|\\.)*")"#).unwrap());
    let text = |s: &str| serde_json::from_str::<String>(s).unwrap_or_default();
    let Some(c) = DETAILS.captures(page).or_else(|| OVERLAY.captures(page)) else { return Default::default() };
    let (title, by) = (text(&c[1]), text(&c[2]));
    (title, by.trim_end_matches(" - Topic").to_string())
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
        assert_eq!(super::parse(a), ("Say \"Hi\" & Go".into(), "Some Band".into()));
        let b = r#""videoDetails":{"videoId":"abc","title":"Old Song","lengthSeconds":"3","author":"Her","x":1}"#;
        assert_eq!(super::parse(b), ("Old Song".into(), "Her".into()));
        assert_eq!(super::parse("<title> - YouTube</title>"), (String::new(), String::new()));
    }

    /// Asks the real services: cargo test -- --ignored lost
    #[test]
    #[ignore]
    fn lost_live() {
        let t = std::time::Instant::now();
        println!("{:?} {:?}", super::name("dQw4w9WgXcQ"), t.elapsed());
        println!("{:?} {:?}", super::reason("dQw4w9WgXcQ"), t.elapsed());
    }
}
