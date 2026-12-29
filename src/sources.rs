//! Reading playlists (Apple Music, Spotify, YouTube Music), filling in song
//! details (iTunes, Deezer) and finding each song on YouTube Music.

use crate::net;
use crate::state::*;
use crate::text::*;
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

const COVER_SIZE: &str = "1000x1000"; // source size; the file gets the size chosen in settings

#[derive(Default)]
pub struct Fetched {
    pub name: String,
    pub cover: String,
    pub warning: String,
    pub tracks: Vec<Track>,
    /// songs the list still has, but that cannot be played any more: copies on disk stay
    pub lost: Vec<String>,
}

/// The service's own id of a song: a song that is in a list more than once is there
/// as "id#2", "id#3" and so on, and gets a file each time.
pub fn base_id(id: &str) -> &str {
    id.split('#').next().unwrap_or(id)
}

/// Songs that are in the list again get ids of their own.
fn number_repeats(ids: &mut [&mut String]) {
    let mut n: HashMap<String, usize> = HashMap::new();
    for id in ids {
        let k = n.entry(id.to_string()).or_insert(0);
        *k += 1;
        if *k > 1 {
            **id = format!("{id}#{k}");
        }
    }
}

// ---------------------------------------------------------------- JSON helpers (keys like Go: any case)

/// Field of an object, matching the key exactly or else ignoring case.
pub fn get<'a>(v: &'a Value, key: &str) -> &'a Value {
    static NULL: Value = Value::Null;
    match v {
        Value::Object(m) => m
            .get(key)
            .or_else(|| m.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v))
            .unwrap_or(&NULL),
        _ => &NULL,
    }
}
pub fn path<'a>(v: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().fold(v, |v, k| get(v, k))
}
pub fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}
pub fn n(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        _ => 0,
    }
}
pub fn fl(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}
pub fn b(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}
pub fn arr(v: &Value) -> &[Value] {
    match v {
        Value::Array(a) => a,
        _ => &[],
    }
}

/// Every value under `key`, anywhere in the tree (keys in sorted order).
pub fn find_key<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == key {
                    out.push(x);
                } else {
                    find_key(x, key, out);
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                find_key(x, key, out);
            }
        }
        _ => {}
    }
}


// Streaming search: hands over the values under one key, one by one, and
// skips the rest of a big JSON answer without building it in memory.
struct Finder<'a> {
    key: &'a str,
    f: &'a mut dyn FnMut(Value) -> bool, // false: enough
}
impl<'de> serde::de::DeserializeSeed<'de> for Finder<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> serde::de::Visitor<'de> for Finder<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<(), A::Error> {
        let mut more = true;
        while let Some(k) = m.next_key::<std::borrow::Cow<'de, str>>()? {
            if more && k == self.key {
                more = (self.f)(m.next_value::<Value>()?);
            } else if more {
                m.next_value_seed(Finder { key: self.key, f: &mut *self.f })?;
            } else {
                m.next_value::<serde::de::IgnoredAny>()?;
            }
        }
        Ok(())
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut s: A) -> Result<(), A::Error> {
        while s.next_element_seed(Finder { key: self.key, f: &mut *self.f })?.is_some() {}
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

/// Calls f with each value under `key` in a JSON text, read as a stream.
pub fn each_key(json: &[u8], key: &str, f: &mut dyn FnMut(Value) -> bool) -> Result<(), String> {
    let mut d = serde_json::Deserializer::from_slice(json);
    serde::de::DeserializeSeed::deserialize(Finder { key, f }, &mut d).map_err(|e| e.to_string())
}

/// The values under `key` anywhere in a JSON text (at most `limit`).
pub fn find_key_stream(json: &[u8], key: &str, limit: usize) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    each_key(json, key, &mut |v| {
        out.push(v);
        out.len() < limit
    })?;
    Ok(out)
}

fn extract_script(page: &[u8], id: &str) -> Result<String, String> {
    let page = String::from_utf8_lossy(page);
    let re = Regex::new(&format!(r#"(?s)<script[^>]*id="{}"[^>]*>(.*?)</script>"#, regex::escape(id))).unwrap();
    re.captures(&page).map(|c| c[1].to_string()).ok_or_else(|| format!("page format changed (no {id})"))
}

// ---------------------------------------------------------------- services

pub fn detect_service(u: &str) -> &'static str {
    let u = u.trim();
    let Some((scheme, rest)) = u.split_once("://") else { return "" };
    if scheme.is_empty() {
        return "";
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").to_lowercase();
    let host = host.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_string();
    if host.is_empty() {
        ""
    } else if host.ends_with("music.apple.com") || host.ends_with("itunes.apple.com") {
        "apple"
    } else if host.ends_with("spotify.com") {
        "spotify"
    } else if host.ends_with("youtube.com") || host == "youtu.be" {
        "youtube"
    } else if on(&host, "deezer.com") || on(&host, "deezer.page.link") || on(&host, "dzr.page.link") {
        "deezer"
    } else if on(&host, "soundcloud.com") || on(&host, "snd.sc") {
        "soundcloud"
    } else if on(&host, "tidal.com") {
        "tidal"
    } else {
        ""
    }
}

/// The host is this domain or one of its parts.
fn on(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

pub fn svc_name(s: &str) -> &str {
    match s {
        "apple" => "Apple Music",
        "spotify" => "Spotify",
        "youtube" => "YouTube Music",
        "deezer" => "Deezer",
        "soundcloud" => "SoundCloud",
        "tidal" => "TIDAL",
        o => o,
    }
}

pub fn fetch_playlist(service: &str, url: &str) -> Result<Fetched, String> {
    let mut f = match service {
        "apple" => fetch_apple(url),
        "spotify" => fetch_spotify(url),
        "youtube" => fetch_youtube(url),
        "deezer" => fetch_deezer(url),
        "soundcloud" => fetch_soundcloud(url),
        "tidal" => fetch_tidal(url),
        _ => Err("unknown service".into()),
    }?;
    let mut ids: Vec<&mut String> = f.tracks.iter_mut().map(|t| &mut t.id).collect();
    number_repeats(&mut ids);
    number_repeats(&mut f.lost.iter_mut().collect::<Vec<_>>());
    Ok(f)
}

// --- Apple Music: public web page data + iTunes lookup API

fn am_art(u: &str) -> String {
    u.replace("{w}", "1000").replace("{h}", "1000").replace("{f}", "jpg").replace("{c}", "bb")
}

pub fn apple_storefront(u: &str) -> String {
    let p = net::url_path(u);
    let first = p.trim_matches('/').split('/').next().unwrap_or("");
    if first.len() == 2 {
        first.to_string()
    } else {
        "us".into()
    }
}

static RE_SONGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([\d.,]+)\s+songs?").unwrap());

fn fetch_apple(u: &str) -> Result<Fetched, String> {
    let page = net::get(u, &[])?;
    let js = extract_script(&page, "serialized-server-data")?;
    drop(page);
    let found = find_key_stream(js.as_bytes(), "sections", 1).map_err(|e| format!("apple page: {e}"))?;
    drop(js);
    let Some(sections) = found.first() else {
        return Err("apple page: no data (is the playlist public?)".into());
    };
    let mut f = Fetched::default();
    let mut expected = 0usize;
    for sec in arr(sections) {
        let items = arr(get(sec, "items"));
        match s(get(sec, "itemKind")).as_str() {
            "containerDetailHeaderLockup" => {
                if let Some(it) = items.first() {
                    f.name = s(get(it, "title"));
                    f.cover = am_art(&s(path(it, &["artwork", "dictionary", "url"])));
                }
            }
            "containerDetailTracklistFooterLockup" => {
                if let Some(it) = items.first() {
                    if let Some(m) = RE_SONGS.captures(&s(get(it, "description"))) {
                        expected = m[1].replace([',', '.'], "").parse().unwrap_or(0);
                    }
                }
            }
            "trackLockup" => {
                for it in items {
                    let cd = get(it, "contentDescriptor");
                    let id = s(path(cd, &["identifiers", "storeAdamID"]));
                    let kind = s(get(cd, "kind"));
                    if id.is_empty() || (!kind.is_empty() && kind != "song") {
                        continue;
                    }
                    let mut t = Track {
                        id,
                        title: s(get(it, "title")),
                        artist: s(get(it, "artistName")),
                        dur_ms: n(get(it, "duration")),
                        explicit: b(get(it, "showExplicitBadge")),
                        cover: am_art(&s(path(it, &["artwork", "dictionary", "url"]))),
                        index: f.tracks.len(),
                        ..Default::default()
                    };
                    if let Some(l) = arr(get(it, "tertiaryLinks")).first() {
                        t.album = s(get(l, "title"));
                    }
                    f.tracks.push(t);
                }
            }
            _ => {}
        }
    }
    if f.name.is_empty() {
        f.name = "Apple Music playlist".into();
    }
    if f.tracks.is_empty() {
        return Err("no songs found (is the playlist public / shared?)".into());
    }
    if expected > f.tracks.len() {
        f.warning = format!(
            "Apple Music only shows {} of {} songs publicly; the rest cannot be synced.",
            f.tracks.len(),
            expected
        );
    }
    Ok(f)
}

fn itunes_apply(r: &Value, t: &mut Track, overwrite_names: bool) {
    if overwrite_names || t.title.is_empty() {
        t.title = s(get(r, "trackName"));
        t.artist = s(get(r, "artistName"));
    }
    t.album = s(get(r, "collectionName"));
    t.album_artist = s(get(r, "collectionArtistName"));
    if t.album_artist.is_empty() {
        t.album_artist = s(get(r, "artistName"));
    }
    t.track_no = n(get(r, "trackNumber"));
    t.track_count = n(get(r, "trackCount"));
    t.disc_no = n(get(r, "discNumber"));
    t.disc_count = n(get(r, "discCount"));
    let date = s(get(r, "releaseDate"));
    if date.len() >= 4 {
        t.year = date[..4].to_string();
    }
    t.genre = s(get(r, "primaryGenreName"));
    let art = s(get(r, "artworkUrl100"));
    if !art.is_empty() {
        t.cover = art.replacen("100x100bb", &format!("{COVER_SIZE}bb"), 1);
    }
    if s(get(r, "trackExplicitness")) == "explicit" {
        t.explicit = true;
    }
    if t.dur_ms == 0 {
        t.dur_ms = n(get(r, "trackTimeMillis"));
    }
}

/// Spaces calls to a service evenly (rate limits).
struct Tick {
    next: Mutex<Instant>,
    every: Duration,
}
impl Tick {
    fn wait(&self) {
        let at = {
            let mut n = self.next.lock().unwrap();
            let now = Instant::now();
            let at = (*n).max(now);
            *n = at + self.every;
            at
        };
        let now = Instant::now();
        if at > now {
            std::thread::sleep(at - now);
        }
    }
}

// iTunes allows roughly 20 requests per minute
static ITUNES_TICK: LazyLock<Tick> = LazyLock::new(|| Tick { next: Mutex::new(Instant::now()), every: Duration::from_millis(3100) });

fn itunes_get(u: &str) -> Result<Vec<Value>, String> {
    for attempt in 0..4u64 {
        ITUNES_TICK.wait();
        match net::get_status(u) {
            Err(_) => std::thread::sleep(Duration::from_secs(3)),
            Ok((code, _)) if code == 403 || code == 429 || code >= 500 => std::thread::sleep(Duration::from_secs(15 * (attempt + 1))),
            Ok((_, body)) => {
                let v: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
                return Ok(arr(get(&v, "results")).to_vec());
            }
        }
    }
    Err("iTunes API unavailable".into())
}

pub fn enrich_apple(ts: &mut [Track], storefront: &str) {
    for chunk in ts.chunks_mut(150) {
        let ids: Vec<&str> = chunk.iter().map(|t| base_id(&t.id)).collect();
        let res = match itunes_get(&format!(
            "https://itunes.apple.com/lookup?entity=song&country={storefront}&id={}",
            ids.join(",")
        )) {
            Ok(r) => r,
            Err(e) => {
                logf!("metadata lookup failed: {e}");
                continue;
            }
        };
        let mut by_id: HashMap<String, &Value> = HashMap::new();
        for r in &res {
            if s(get(r, "wrapperType")) == "track" {
                by_id.insert(n(get(r, "trackId")).to_string(), r);
            }
        }
        for t in chunk.iter_mut() {
            if let Some(r) = by_id.get(base_id(&t.id)) {
                itunes_apply(r, t, false);
            }
        }
    }
}

fn dur_points(d: f64, near: f64) -> f64 {
    if d <= 3.0 {
        1.5
    } else if d <= near {
        0.8
    } else if d > 25.0 {
        -1.5
    } else {
        0.0
    }
}

/// What the playlist does not say about a song from Spotify or YouTube: track
/// number, genre and so on. Names and covers the service gave stay as they are.
pub fn enrich(t: &mut Track, service: &str) {
    if service == "apple" {
        return; // enrich_apple knows the exact songs
    }
    if service == "spotify" {
        spotify_song(t);
    }
    if service == "deezer" {
        // the very song, by its id: nothing to look for
        deezer_apply(t, serde_json::json!({"id": base_id(&t.id).parse::<i64>().unwrap_or(0)}), false, true);
        return;
    }
    // an upload's name is that of the uploader's choice: the record's is better
    let yt = service == "youtube" || service == "soundcloud";
    if !enrich_deezer(t, yt) && t.album.is_empty() {
        enrich_search(t, yt);
    }
    if t.album_artist.is_empty() && !t.album.is_empty() {
        t.album_artist = first_artist(&t.artist).to_string();
    }
}

/// The service's own picture of this very song is never replaced by a search result's.
fn keeps_cover(t: &Track, from_youtube: bool) -> bool {
    !t.cover.is_empty() && (t.exact || from_youtube)
}

/// The same record, also as another edition.
fn same_album(a: &str, b: &str) -> bool {
    let (x, y) = (album_core(a), album_core(b));
    x == y || similarity(&x, &y) >= 0.8
}

fn is_various(artist: &str) -> bool {
    let a = artist.to_lowercase();
    ["various", "varios", "verschiedene", "multi-interpr", "artistes divers"].iter().any(|w| a.starts_with(w))
}

/// Names of records that collect songs of many artists.
fn looks_mixed(album: &str) -> bool {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(party|hits|best of|greatest|karaoke|toddlers?|kids|children|sing[- ]?along|work ?out|playlist|throwbacks?|(19|20)?\d0'?s|anthems|compilation|collection|essentials?|retrospective|instrumentals?|a cappellas?|radio: volume|soundtrack|season \d+)\b").unwrap()
    });
    RE.is_match(album)
}

/// Album, track number, year, genre and cover for songs from Spotify or
/// YouTube, from the public iTunes search.
pub fn enrich_search(t: &mut Track, from_youtube: bool) {
    let q = format!("{} {}", first_artist(&t.artist), core_title(&t.title));
    let res = match itunes_get(&format!(
        "https://itunes.apple.com/search?entity=song&limit=15&country=us&term={}",
        net::query_escape(&q)
    )) {
        Ok(r) if !r.is_empty() => r,
        _ => return,
    };
    let known = !t.album.is_empty();
    let (mut best, mut best_score) = (None, 0.0);
    for (i, r) in res.iter().enumerate() {
        if s(get(r, "kind")) != "song" {
            continue;
        }
        let mut sc = 2.0 * similarity(&t.title, &s(get(r, "trackName"))) + 1.5 * artist_match(&t.artist, &s(get(r, "artistName")));
        let ms = n(get(r, "trackTimeMillis"));
        if t.dur_ms > 0 && ms > 0 {
            sc += dur_points((t.dur_ms - ms).abs() as f64 / 1000.0, 8.0);
        }
        let expl = s(get(r, "trackExplicitness")) == "explicit";
        if t.explicit == expl {
            sc += 0.3;
        }
        if expl {
            sc += 0.1;
        }
        let album = s(get(r, "collectionName"));
        if known && !same_album(&t.album, &album) {
            continue;
        }
        if !known && (looks_mixed(&album) || is_various(&s(get(r, "collectionArtistName")))) {
            sc -= 1.0;
        }
        if album.to_lowercase().contains("karaoke") || s(get(r, "artistName")).to_lowercase().contains("karaoke") {
            sc -= 3.0;
        }
        if sc > best_score {
            best = Some(i);
            best_score = sc;
        }
    }
    if let Some(i) = best {
        if best_score >= 3.4 {
            let old = t.clone();
            itunes_apply(&res[i], t, from_youtube && !t.exact);
            if keeps_cover(&old, from_youtube) {
                t.cover = old.cover;
            }
            if known {
                t.album = old.album;
            }
            if !old.year.is_empty() {
                t.year = old.year;
            }
        }
    }
}

// --- Deezer: fast public metadata API (no key)

static DEEZER_TICK: LazyLock<Tick> = LazyLock::new(|| Tick { next: Mutex::new(Instant::now()), every: Duration::from_millis(110) });
static DZ_ALBUMS: LazyLock<Mutex<HashMap<i64, Value>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn deezer_get(p: &str) -> Result<Value, String> {
    DEEZER_TICK.wait();
    let b = net::get(&format!("https://api.deezer.com{p}"), &[])?;
    let v: Value = serde_json::from_slice(&b).map_err(|e| e.to_string())?;
    let err = get(&v, "error");
    if !err.is_null() {
        return Err(format!("deezer: {}", s(get(err, "message"))));
    }
    Ok(v)
}

fn deezer_album(id: i64) -> Value {
    if let Some(a) = DZ_ALBUMS.lock().unwrap().get(&id) {
        return a.clone();
    }
    let a = deezer_get(&format!("/album/{id}")).unwrap_or(Value::Null);
    let mut m = DZ_ALBUMS.lock().unwrap();
    if m.len() > 2000 {
        m.clear();
    }
    m.insert(id, a.clone());
    a
}

pub fn enrich_deezer(t: &mut Track, from_youtube: bool) -> bool {
    let mut titles = vec![core_title(&t.title)];
    let st = strip_parens(&titles[0]);
    if st != titles[0] && !st.is_empty() {
        titles.push(st);
    }
    for title in titles {
        let q = format!("{} {}", first_artist(&t.artist), title);
        if let Ok(res) = deezer_get(&format!("/search?limit=15&q={}", net::query_escape(&q))) {
            let data = arr(get(&res, "data"));
            if !data.is_empty() && pick_deezer(t, data, from_youtube) {
                return true;
            }
        }
    }
    false
}

fn pick_deezer(t: &mut Track, cands: &[Value], from_youtube: bool) -> bool {
    let known = !t.album.is_empty();
    let mut list: Vec<(f64, usize)> = Vec::new();
    for (i, r) in cands.iter().enumerate() {
        let title = s(get(r, "title"));
        let album = s(path(r, &["album", "title"]));
        if known && !same_album(&t.album, &album) {
            continue; // another record with the same song
        }
        let sim = similarity(&t.title, &title).max(similarity(&strip_parens(&t.title), &strip_parens(&title)));
        let artist = s(path(r, &["artist", "name"]));
        let mut sc = 2.0 * sim + 1.5 * artist_match(&t.artist, &artist);
        let dur = n(get(r, "duration"));
        if t.dur_ms > 0 && dur > 0 {
            sc += dur_points((t.dur_ms as f64 / 1000.0 - dur as f64).abs(), 8.0);
        }
        let expl = b(get(r, "explicit_lyrics"));
        if t.explicit == expl {
            sc += 0.3;
        }
        if expl {
            sc += 0.1;
        }
        if contains_word(&format!("{album} {artist}").to_lowercase(), "karaoke") {
            sc -= 3.0;
        }
        if sc < 3.4 {
            continue;
        }
        if !known && looks_mixed(&album) {
            sc -= 1.0;
        }
        list.push((sc, i));
    }
    list.sort_by(|a, b| b.0.total_cmp(&a.0)); // stable: Deezer's own order decides a tie
    let Some(&(top, first)) = list.first() else { return false };
    // the artist's own record, not a party mix that has the song too; best the one
    // from the year the service says
    let mut best = None;
    if known {
        best = Some(first);
    } else {
        for &(sc, i) in list.iter().take(5) {
            if sc < top - 1.2 {
                break;
            }
            let al = deezer_album(n(path(&cands[i], &["album", "id"])));
            let by = s(path(&al, &["artist", "name"]));
            if is_various(&by) || s(get(&al, "record_type")) == "compile" {
                continue;
            }
            if t.year.is_empty() || s(get(&al, "release_date")).starts_with(&t.year) {
                best = Some(i);
                break;
            }
            best = best.or(Some(i));
        }
    }
    let Some(i) = best else { return false };
    deezer_apply(t, cands[i].clone(), from_youtube, known);
    true
}

/// Track number, record, year and so on of a song on Deezer.
fn deezer_apply(t: &mut Track, mut tr: Value, from_youtube: bool, known: bool) {
    if let Ok(full) = deezer_get(&format!("/track/{}", n(get(&tr, "id")))) {
        if n(get(&full, "id")) != 0 {
            tr = full;
        }
    }
    let al = deezer_album(n(path(&tr, &["album", "id"])));
    if (from_youtube && !t.exact) || t.title.is_empty() {
        t.title = s(get(&tr, "title"));
        t.artist = s(path(&tr, &["artist", "name"]));
        let contrib = arr(get(&tr, "contributors"));
        if contrib.len() > 1 {
            t.artist = contrib.iter().map(|c| s(get(c, "name"))).collect::<Vec<_>>().join(", ");
        }
    }
    if !known {
        t.album = s(path(&tr, &["album", "title"]));
    }
    t.album_artist = s(path(&al, &["artist", "name"]));
    if t.album_artist.is_empty() {
        t.album_artist = s(path(&tr, &["artist", "name"]));
    }
    t.track_no = n(get(&tr, "track_position"));
    t.track_count = n(get(&al, "nb_tracks"));
    t.disc_no = n(get(&tr, "disk_number"));
    let mut date = s(get(&tr, "release_date"));
    if date.is_empty() {
        date = s(get(&al, "release_date"));
    }
    if date.len() >= 4 && t.year.is_empty() {
        t.year = date[..4].to_string();
    }
    if let Some(g) = arr(path(&al, &["genres", "data"])).first() {
        t.genre = s(get(g, "name"));
    }
    let cover = s(path(&tr, &["album", "cover_big"]));
    if !cover.is_empty() && !keeps_cover(t, from_youtube) {
        t.cover = cover;
    }
    if b(get(&tr, "explicit_lyrics")) {
        t.explicit = true;
    }
    if t.dur_ms == 0 {
        t.dur_ms = n(get(&tr, "duration")) * 1000;
    }
}

// --- Spotify: public embed page

fn fetch_spotify(u: &str) -> Result<Fetched, String> {
    let p = net::url_path(u);
    let parts: Vec<&str> = p.trim_matches('/').split('/').collect();
    let (mut kind, mut id) = ("", "");
    for i in 0..parts.len().saturating_sub(1) {
        if parts[i] == "playlist" || parts[i] == "album" {
            kind = parts[i];
            id = parts[i + 1];
        }
    }
    if id.is_empty() {
        return Err("not a Spotify playlist or album link".into());
    }
    let page = net::get(&format!("https://open.spotify.com/embed/{kind}/{id}"), &[])?;
    let js = extract_script(&page, "__NEXT_DATA__")?;
    let d: Value = serde_json::from_str(&js).map_err(|e| format!("spotify page: {e}"))?;
    let e = path(&d, &["props", "pageProps", "state", "data", "entity"]);
    let mut f = Fetched { name: s(get(e, "name")), ..Default::default() };
    if let Some(src) = arr(path(e, &["coverArt", "sources"])).first() {
        f.cover = s(get(src, "url"));
    }
    for t in arr(get(e, "trackList")) {
        let uri = s(get(t, "uri"));
        let Some(tid) = uri.strip_prefix("spotify:track:") else { continue };
        if tid.is_empty() {
            continue;
        }
        f.tracks.push(Track {
            id: tid.to_string(),
            title: s(get(t, "title")),
            artist: s(get(t, "subtitle")).replace('\u{a0}', " "),
            dur_ms: n(get(t, "duration")),
            explicit: b(get(t, "isExplicit")),
            cover: f.cover.clone(),
            index: f.tracks.len(),
            ..Default::default()
        });
    }
    if f.tracks.is_empty() {
        return Err("no songs found (is the playlist public?)".into());
    }
    if f.tracks.len() >= 100 && kind == "playlist" {
        f.warning = "Spotify only shares the first 100 songs of a playlist publicly; songs after that are not synced.".into();
    }
    Ok(f)
}

/// Spotify's page of one song: its own cover and release year.
fn spotify_song(t: &mut Track) {
    if t.exact {
        return;
    }
    let Ok(page) = net::get(&format!("https://open.spotify.com/embed/track/{}", base_id(&t.id)), &[]) else { return };
    let Some(d) = extract_script(&page, "__NEXT_DATA__").ok().and_then(|js| serde_json::from_str::<Value>(&js).ok()) else { return };
    spotify_apply(path(&d, &["props", "pageProps", "state", "data", "entity"]), t);
}

fn spotify_apply(e: &Value, t: &mut Track) {
    let pic = arr(path(e, &["visualIdentity", "image"])).iter().max_by_key(|i| n(get(i, "maxWidth"))).map(|i| s(get(i, "url"))).unwrap_or_default();
    if pic.is_empty() {
        return;
    }
    t.cover = pic;
    t.exact = true;
    let date = s(path(e, &["releaseDate", "isoString"]));
    if date.len() >= 4 && t.year.is_empty() {
        t.year = date[..4].to_string();
    }
}

// --- YouTube Music's own details of its songs

#[derive(Clone, Default, Debug, PartialEq)]
pub struct YtmSong {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    pub cover: String,
}

/// What YouTube Music shows for these videos, by id. Asked once per song and start.
pub fn ytm_songs(ids: &[String]) -> HashMap<String, YtmSong> {
    static SEEN: LazyLock<Mutex<HashMap<String, YtmSong>>> = LazyLock::new(Default::default);
    let new: Vec<String> = {
        let seen = SEEN.lock().unwrap();
        ids.iter().filter(|i| !seen.contains_key(*i)).cloned().collect()
    };
    let mut asks = 0;
    for chunk in new.chunks(50) {
        let mut got = HashMap::new();
        if let Err(e) = ytm_queue(chunk, &mut got, &mut asks) {
            logf!("YouTube Music did not answer about {} song(s): {e}", chunk.len());
        }
        let mut seen = SEEN.lock().unwrap();
        if seen.len() > 20_000 {
            seen.clear();
        }
        seen.extend(got);
    }
    let seen = SEEN.lock().unwrap();
    ids.iter().filter_map(|i| seen.get(i).map(|x| (i.clone(), x.clone()))).collect()
}

/// One id YouTube Music does not know makes it refuse the whole question, so a
/// refused one is asked again in halves.
fn ytm_queue(ids: &[String], out: &mut HashMap<String, YtmSong>, asks: &mut usize) -> Result<(), String> {
    if ids.is_empty() || *asks > 120 {
        return Ok(());
    }
    *asks += 1;
    let body = serde_json::json!({
        "context": {"client": {"clientName": "WEB_REMIX", "clientVersion": "1.20241106.01.00", "hl": "en", "gl": "US"}},
        "videoIds": ids,
    })
    .to_string();
    let (code, b) = net::post_json(
        "https://music.youtube.com/youtubei/v1/music/get_queue?prettyPrint=false",
        &body,
        &[("Origin", "https://music.youtube.com")],
    )?;
    if code == 200 {
        return each_key(&b, "playlistPanelVideoRenderer", &mut |v| {
            if let Some((id, x)) = ytm_song(&v) {
                out.insert(id, x);
            }
            true
        });
    }
    if code != 404 && code != 400 {
        return Err(format!("HTTP {code}"));
    }
    if ids.len() > 1 {
        let (a, b) = ids.split_at(ids.len() / 2);
        ytm_queue(a, out, asks)?;
        ytm_queue(b, out, asks)?;
    }
    Ok(())
}

fn ytm_song(v: &Value) -> Option<(String, YtmSong)> {
    let text = |v: &Value| arr(get(v, "runs")).iter().map(|r| s(get(r, "text"))).collect::<String>();
    let id = s(get(v, "videoId"));
    let line = get(v, "longBylineText");
    let mut x = YtmSong { title: text(get(v, "title")), artist: text(line).split(" • ").next().unwrap_or("").trim().to_string(), ..Default::default() };
    for r in arr(get(line, "runs")) {
        let kind = path(r, &["navigationEndpoint", "browseEndpoint", "browseEndpointContextSupportedConfigs", "browseEndpointContextMusicConfig", "pageType"]);
        let t = s(get(r, "text"));
        if s(kind) == "MUSIC_PAGE_TYPE_ALBUM" {
            x.album = t;
        } else if t.len() == 4 && t.bytes().all(|c| c.is_ascii_digit()) {
            x.year = t;
        }
    }
    let pic = arr(path(v, &["thumbnail", "thumbnails"])).last().map(|p| s(get(p, "url"))).unwrap_or_default();
    // the square picture of the record; a video only has its preview picture
    if net::host_of(&pic).ends_with("googleusercontent.com") || net::host_of(&pic).ends_with("ggpht.com") {
        x.cover = match pic.rfind('=') {
            Some(i) => format!("{}=w1000-h1000-l90-rj", &pic[..i]),
            None => pic,
        };
    }
    (!id.is_empty() && !x.title.is_empty()).then_some((id, x))
}

// --- Deezer: its public API (no key), playlists and records

/// A short link (link.deezer.com/s/…) leads to the real one.
fn final_url(u: &str) -> String {
    match net::AGENT.get(u).call() {
        Ok(r) => r.get_url().to_string(),
        Err(_) => u.to_string(),
    }
}

static RE_DEEZER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"deezer\.com/(?:[a-z]{2}(?:-[a-z]{2})?/)?(playlist|album)/(\d+)").unwrap());

fn fetch_deezer(u: &str) -> Result<Fetched, String> {
    let u = if RE_DEEZER.is_match(u) { u.to_string() } else { final_url(u) };
    let m = RE_DEEZER.captures(&u).ok_or("not a Deezer playlist or album link")?;
    let (kind, id) = (m[1].to_string(), m[2].to_string());
    let head = deezer_get(&format!("/{kind}/{id}"))?;
    let mut f = Fetched { name: s(get(&head, "title")), ..Default::default() };
    f.cover = s(get(&head, if kind == "album" { "cover_xl" } else { "picture_xl" }));
    let mut next = format!("/{kind}/{id}/tracks?limit=100&index=0");
    while !next.is_empty() && f.tracks.len() < 10_000 {
        let page = deezer_get(&next)?;
        for x in arr(get(&page, "data")) {
            let tid = n(get(x, "id"));
            if tid == 0 {
                continue;
            }
            let album = get(x, "album");
            let mut t = Track {
                id: tid.to_string(),
                title: s(get(x, "title")),
                artist: s(path(x, &["artist", "name"])),
                album: if kind == "album" { f.name.clone() } else { s(get(album, "title")) },
                dur_ms: n(get(x, "duration")) * 1000,
                explicit: b(get(x, "explicit_lyrics")),
                cover: if kind == "album" { f.cover.clone() } else { s(get(album, "cover_xl")) },
                exact: true,
                index: f.tracks.len(),
                ..Default::default()
            };
            if t.cover.is_empty() {
                t.cover = f.cover.clone();
            }
            f.tracks.push(t);
        }
        // the next page, as a path of the API
        next = s(get(&page, "next")).split_once("api.deezer.com").map(|x| x.1.to_string()).unwrap_or_default();
    }
    if f.tracks.is_empty() {
        return Err("no songs found (is the playlist public?)".into());
    }
    Ok(f)
}

// --- SoundCloud: what yt-dlp reads; the songs come from SoundCloud itself

/// What yt-dlp downloads for a song: a YouTube video, or ("sc:123") a SoundCloud track.
pub fn media_url(ytid: &str) -> String {
    match ytid.strip_prefix("sc:") {
        Some(id) => format!("https://api.soundcloud.com/tracks/{id}"),
        None => format!("https://music.youtube.com/watch?v={ytid}"),
    }
}

/// The id yt-dlp gives the download.
pub fn media_id(ytid: &str) -> &str {
    ytid.strip_prefix("sc:").unwrap_or(ytid)
}

fn fetch_soundcloud(u: &str) -> Result<Fetched, String> {
    crate::tools::wait()?;
    let mut args: Vec<String> = crate::tools::ytdlp_pre();
    // songs only sold on SoundCloud cannot be downloaded; their names still count
    args.extend(["-J", "--skip-download", "--ignore-no-formats-error", "--no-warnings", "--", u].map(String::from));
    let out = crate::tools::run_tool(&crate::tools::ytdlp(), &args).map_err(|e| format!("yt-dlp: {e}"))?;
    let d: Value = serde_json::from_slice(&out).map_err(|e| format!("yt-dlp output: {e}"))?;
    let mut f = Fetched { name: s(get(&d, "title")), cover: s(get(&d, "thumbnail")), ..Default::default() };
    // one song's link is a list of one
    let one = [d.clone()];
    let entries = if get(&d, "entries").is_array() { arr(get(&d, "entries")) } else { &one[..] };
    for e in entries {
        let id = s(get(e, "id"));
        if id.is_empty() {
            continue;
        }
        let uploader = s(get(e, "uploader"));
        let title0 = s(get(e, "title"));
        let mut artist = s(get(e, "artist"));
        let mut title = title0.clone();
        if artist.is_empty() {
            // "Artist - Song" by someone who uploads others' songs
            match title0.split_once(" - ") {
                Some((a, t)) if !a.trim().is_empty() && !t.trim().is_empty() => {
                    artist = a.trim().to_string();
                    title = t.trim().to_string();
                }
                _ => artist = uploader.clone(),
            }
        } else if let Some(t) = title0.strip_prefix(&format!("{artist} - ")) {
            title = t.to_string();
        }
        let cover = s(get(e, "thumbnail"));
        if f.cover.is_empty() {
            f.cover = cover.clone();
        }
        // a song SoundCloud does not let anyone download is looked for on YouTube
        let free = !arr(get(e, "formats")).is_empty();
        f.tracks.push(Track {
            id: id.clone(),
            ytid: if free { format!("sc:{id}") } else { String::new() },
            title: clean_video_title(&title),
            artist,
            album: s(get(e, "album")),
            genre: s(get(e, "genre")),
            year: get(e, "release_year").as_i64().map(|y| y.to_string()).unwrap_or_default(),
            dur_ms: (fl(get(e, "duration")) * 1000.0) as i64,
            cover,
            exact: true,
            index: f.tracks.len(),
            ..Default::default()
        });
    }
    if f.name.is_empty() {
        f.name = f.tracks.first().map(|t| t.title.clone()).unwrap_or_default();
    }
    if f.tracks.is_empty() {
        return Err("no songs found (is the playlist public?)".into());
    }
    Ok(f)
}

// --- TIDAL: the player TIDAL lets every page show (the first 50 songs)

static RE_TIDAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"tidal\.com/(?:browse/)?(playlist|album)s?/([0-9a-fA-F-]{8,})").unwrap());
static RE_TIDAL_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)<list-item[^>]*product-id="(\d+)"[^>]*product-type="track"[^>]*>(.*?)</list-item>"#).unwrap());
static RE_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());

fn fetch_tidal(u: &str) -> Result<Fetched, String> {
    let m = RE_TIDAL.captures(u).ok_or("not a TIDAL playlist or album link")?;
    let (kind, id) = (m[1].to_string(), m[2].to_string());
    // the name and picture from the page, the songs from the player
    let page = String::from_utf8_lossy(&net::get(&format!("https://tidal.com/{kind}/{id}"), &[])?).into_owned();
    let meta = |p: &str| Regex::new(&format!(r#"<meta property="og:{p}" content="([^"]*)""#)).unwrap().captures(&page).map(|c| net::html_unescape(&c[1])).unwrap_or_default();
    let mut f = Fetched { name: meta("title"), cover: meta("image"), ..Default::default() };
    let player = String::from_utf8_lossy(&net::get(&format!("https://embed.tidal.com/{kind}s/{id}"), &[])?).into_owned();
    let details: Value = Regex::new(r"(?m)window\.tidalMediaSessionMetadata=(\{.*\});\s*$")
        .unwrap()
        .captures(&player)
        .and_then(|c| serde_json::from_str(&c[1]).ok())
        .unwrap_or(Value::Null);
    let slot = |item: &str, name: &str| {
        Regex::new(&format!(r#"(?s)<(?:span|time) slot="{name}">(.*?)</(?:span|time)>"#)).unwrap().captures(item).map(|c| net::html_unescape(RE_TAG.replace_all(&c[1], "\u{1}").split('\u{1}').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(", ").as_str())).unwrap_or_default()
    };
    for c in RE_TIDAL_ITEM.captures_iter(&player) {
        let (tid, item) = (c[1].to_string(), &c[2]);
        let d = get(&details, &tid);
        let secs = slot(item, "duration").split(':').fold(0i64, |a, x| a * 60 + x.trim().parse::<i64>().unwrap_or(0));
        let cover = arr(get(d, "artwork")).last().map(|a| s(get(a, "src"))).unwrap_or_default();
        f.tracks.push(Track {
            id: tid,
            title: slot(item, "title"),
            artist: slot(item, "artist"),
            album: s(get(d, "album")),
            dur_ms: secs * 1000,
            explicit: item.contains(r#"slot="explicit-badge""#),
            cover: if cover.is_empty() { f.cover.clone() } else { cover },
            exact: true,
            index: f.tracks.len(),
            ..Default::default()
        });
    }
    if f.tracks.is_empty() {
        return Err("no songs found (is the playlist public?)".into());
    }
    if f.tracks.len() >= 50 && kind == "playlist" {
        f.warning = "TIDAL only shares the first 50 songs of a playlist publicly; songs after that are not synced.".into();
    }
    Ok(f)
}

// --- YouTube / YouTube Music: yt-dlp flat playlist

fn fetch_youtube(u: &str) -> Result<Fetched, String> {
    crate::tools::wait()?;
    let mut args: Vec<String> = crate::tools::ytdlp_pre();
    args.extend(["--flat-playlist", "-J", "--no-warnings", "--", u].map(String::from));
    let out = crate::tools::run_tool(&crate::tools::ytdlp(), &args).map_err(|e| format!("yt-dlp: {e}"))?;
    let d: Value = serde_json::from_slice(&out).map_err(|e| format!("yt-dlp output: {e}"))?;
    let mut f = Fetched { name: s(get(&d, "title")), ..Default::default() };
    if let Some(t) = arr(get(&d, "thumbnails")).last() {
        f.cover = yt_cover(&s(get(t, "url")));
    }
    for e in arr(get(&d, "entries")) {
        let id = s(get(e, "id"));
        let title0 = s(get(e, "title"));
        if id.is_empty() {
            continue;
        }
        if title0.is_empty() || title0 == "[Deleted video]" || title0 == "[Private video]" {
            // taken off YouTube: with a known name, another upload of the song is looked for
            // (also when the list has the song as another upload too: each entry is a file)
            match crate::lost::get(&id).filter(|x| !x.title.is_empty()) {
                Some(x) => f.tracks.push(Track { id, title: x.title, artist: x.artist, dur_ms: x.dur * 1000, index: f.tracks.len(), ..Default::default() }),
                None => f.lost.push(id),
            }
            continue;
        }
        let mut artist = s(get(e, "channel"));
        if artist.is_empty() {
            artist = s(get(e, "uploader"));
        }
        let mut title = title0;
        if let Some(a) = artist.strip_suffix(" - Topic") {
            artist = a.to_string();
        } else if let Some((a, t)) = video_names(&title, &artist) {
            artist = a;
            title = t;
        }
        let cover = format!("https://i.ytimg.com/vi/{id}/hq720.jpg");
        if f.cover.is_empty() {
            f.cover = cover.clone();
        }
        f.tracks.push(Track {
            id: id.clone(),
            ytid: id,
            title: clean_video_title(&title),
            artist,
            dur_ms: (fl(get(e, "duration")) * 1000.0) as i64,
            index: f.tracks.len(),
            cover,
            ..Default::default()
        });
    }
    if f.tracks.is_empty() {
        return Err("no videos found in playlist".into());
    }
    if !f.lost.is_empty() {
        f.warning = match f.lost.len() {
            1 => "1 song of this playlist was taken off YouTube and its name is not known, so it cannot be downloaded.".into(),
            n => format!("{n} songs of this playlist were taken off YouTube and their names are not known, so they cannot be downloaded."),
        };
    }
    let ids: Vec<String> = f.tracks.iter().filter(|t| !t.ytid.is_empty()).map(|t| t.ytid.clone()).collect();
    let songs = ytm_songs(&ids);
    for t in f.tracks.iter_mut() {
        if let Some(x) = songs.get(&t.ytid) {
            apply_ytm(x, t);
        }
    }
    if f.cover.ends_with("/hq720.jpg") && !net::exists(&f.cover) {
        f.cover = format!("{}mqdefault.jpg", f.cover.trim_end_matches("hq720.jpg"));
    }
    Ok(f)
}

/// A song's names, record and cover as YouTube Music shows them. A video keeps its
/// own picture, which is what YouTube Music shows for it too.
fn apply_ytm(x: &YtmSong, t: &mut Track) {
    t.exact = true;
    if x.cover.is_empty() {
        return;
    }
    if t.title.ends_with("...") || t.title.ends_with('…') || t.title.is_empty() {
        t.title = x.title.clone(); // the list cuts long titles off
    }
    if !x.artist.is_empty() {
        t.artist = x.artist.clone();
    }
    t.album = x.album.clone();
    t.year = x.year.clone();
    t.cover = x.cover.clone();
}

static RE_YT_THUMB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://i\d?\.ytimg\.com/vi(?:_webp)?/([\w-]{11})/").unwrap());

/// YouTube's 4:3 preview images have black bars; the widescreen one crops cleanly.
pub fn yt_cover(u: &str) -> String {
    match RE_YT_THUMB.captures(u) {
        Some(m) => format!("https://i.ytimg.com/vi/{}/hq720.jpg", &m[1]),
        None => u.to_string(),
    }
}

// ---------------------------------------------------------------- YouTube Music search & matching

#[derive(Clone, Default, Debug)]
pub struct YtResult {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub dur: i64,
    pub explicit: bool,
    pub video: bool,
    /// place in the search results (0 = first): YouTube Music lists the original first
    pub rank: usize,
}

pub const YTM_SONGS: &str = "EgWKAQIIAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D";
pub const YTM_VIDEOS: &str = "EgWKAQIQAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D";

/// After very many searches in a short time YouTube refuses them from this network
/// for a while ("Sorry…"). None are sent until then, so that it ends sooner.
static REFUSED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
const REFUSED: &str = "YouTube does not answer searches from this network for a while (too many at once); it is tried again at the next sync";

pub fn ytm_search(q: &str, params: &str) -> Result<Vec<YtResult>, String> {
    if REFUSED_UNTIL.lock().unwrap().is_some_and(|t| Instant::now() < t) {
        return Err(REFUSED.into());
    }
    let body = serde_json::json!({
        "context": {"client": {"clientName": "WEB_REMIX", "clientVersion": "1.20241106.01.00", "hl": "en", "gl": "US"}},
        "query": q,
        "params": net::query_unescape(params),
    })
    .to_string();
    let mut out = Vec::new();
    let mut err = String::new();
    for _ in 0..3 {
        match net::post_json(
            "https://music.youtube.com/youtubei/v1/search?prettyPrint=false",
            &body,
            &[("Origin", "https://music.youtube.com")],
        ) {
            Err(e) => {
                err = e;
                std::thread::sleep(Duration::from_secs(2));
            }
            Ok((200, b)) => {
                out = b;
                err.clear();
                break;
            }
            Ok((403 | 429, _)) => {
                let mut until = REFUSED_UNTIL.lock().unwrap();
                if !until.is_some_and(|t| Instant::now() < t) {
                    logf!("YouTube does not answer searches for now; no more are sent for 20 minutes");
                }
                *until = Some(Instant::now() + Duration::from_secs(20 * 60));
                return Err(REFUSED.into());
            }
            Ok((code, _)) => {
                err = format!("YouTube Music search HTTP {code}");
                std::thread::sleep(Duration::from_secs(3));
            }
        }
    }
    if !err.is_empty() {
        return Err(err);
    }
    let mut res = Vec::new();
    each_key(&out, "musicResponsiveListItemRenderer", &mut |m| {
        if let Some(mut r) = ytm_item(&m, params) {
            r.rank = res.len();
            res.push(r);
        }
        res.len() < 60
    })?;
    Ok(res)
}

/// One search result (a song or video row).
fn ytm_item(m: &Value, params: &str) -> Option<YtResult> {
    if !m.is_object() {
        return None;
    }
    let mut cols = Vec::new();
    for c in arr(get(m, "flexColumns")) {
        let mut runs = Vec::new();
        find_key(c, "runs", &mut runs);
        let mut sb = String::new();
        if let Some(r) = runs.first() {
            for run in arr(r) {
                sb.push_str(&s(get(run, "text")));
            }
        }
        cols.push(sb);
    }
    if cols.len() < 2 {
        return None;
    }
    let mut r = YtResult { title: cols[0].clone(), ..Default::default() };
    r.id = s(path(m, &["playlistItemData", "videoId"]));
    if r.id.is_empty() {
        let mut v = Vec::new();
        find_key(m, "videoId", &mut v);
        if let Some(x) = v.first() {
            r.id = s(x);
        }
    }
    if r.id.is_empty() {
        return None;
    }
    let mut meta: Vec<String> = Vec::new();
    for p in cols[1].split(" • ") {
        let p = p.trim();
        match p {
            "Song" => continue,
            "Video" => {
                r.video = true;
                continue;
            }
            _ => meta.push(p.to_string()),
        }
    }
    if !meta.is_empty() {
        r.artist = meta[0].clone();
        let d = parse_dur(meta.last().unwrap());
        if d > 0 {
            r.dur = d;
            meta.pop();
        }
        if meta.len() > 1 && !meta.last().unwrap().contains("views") {
            r.album = meta.last().unwrap().clone();
        }
    }
    r.explicit = get(m, "badges").to_string().contains("MUSIC_EXPLICIT_BADGE");
    if params == YTM_VIDEOS {
        r.video = true;
    }
    Some(r)
}

/// Words in a result's title that mark another version than the studio original,
/// unless the playlist's song has them too.
const BAD_WORDS: &[&str] = &[
    "clean", "radio edit", "censored", "instrumental", "karaoke", "cover", "remix", "live", "sped up", "slowed", "nightcore", "8d",
    "reverb", "acoustic", "extended", "edit", "a cappella", "acapella", "bass boosted", "tribute", "festival", "concert", "unplugged",
    "session", "sessions", "in session", "live session", "tour", "rehearsal", "demo", "piano version", "orchestral", "symphonic",
    "mashup", "medley", "lullaby", "parody", "reaction", "8 bit", "8-bit", "music box", "loop", "tutorial", "piano tutorial", "1 hour", "10 hours", "mtv", "bbc",
    "kexp", "tiny desk", "jimmy fallon", "fallon", "snl", "grammys", "awards", "coachella", "lollapalooza", "tomorrowland",
    "glastonbury", "rock in rio", "ultra music", "boiler room", "primavera", "wembley", "o2 arena", "arena", "stadium", "remastered live",
    "made famous", "originally performed", "in the style of", "rendition", "remake", "re-recorded", "rerecorded", "mixed",
    "classic version", "play-along", "playalong", "play along", "lesson", "tabs", "rockschool", "how to play",
];

/// Not the song at all, only its music or someone playing it.
const HEAVY_WORDS: &[&str] = &[
    "instrumental", "karaoke", "cover", "tutorial", "piano tutorial", "8d", "nightcore", "sped up", "slowed", "reverb", "bass boosted",
    "lullaby", "music box", "8 bit", "8-bit", "reaction", "parody", "a cappella", "acapella", "in the style of", "originally performed",
    "made famous", "play-along", "playalong", "play along", "lesson", "tabs", "rockschool", "how to play",
];

/// A singer named "Done Again (In The Style of Bryan Adams)" is never the artist.
const BAD_ARTIST_WORDS: &[&str] = &["in the style of", "karaoke", "made famous", "originally performed", "tribute", "cover", "covers", "as made famous"];

/// A lyrics or translation video: fine sound, but the artist's own upload is better.
const LYRIC_WORDS: &[&str] = &[
    "lyrics", "lyric", "letra", "letras", "paroles", "testo", "traduzione", "terjemahan", "lirik", "legendado", "tradução", "traducida",
    "traduccion", "traducción", "subtitulado", "sub español", "visualizer", "español",
];
static RE_HZ: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{3}\s?hz\b").unwrap());

/// Words in a result's album or artist that mark a live album, tribute act and the like.
const BAD_ALBUM_WORDS: &[&str] = &[
    "live", "festival", "concert", "tribute", "karaoke", "cover", "covers", "unplugged", "session", "sessions", "tour", "lullaby",
    "lullabies", "instrumental", "instrumentals", "piano", "made famous", "originally performed", "in the style of", "string quartet",
    "rockabye", "8-bit", "8 bit", "music box", "workout", "fitness", "cardio", "party hits", "kids", "mtv", "bbc", "in concert",
    "coachella", "lollapalooza", "tomorrowland", "glastonbury", "wembley", "arena", "stadium", "symphonic", "orchestral",
];

/// Channels that upload recordings of shows, covers and the like.
const BAD_CHANNEL_WORDS: &[&str] = &[
    "event", "events", "festival", "festivals", "concert", "concerts", "live", "karaoke", "cover", "covers", "tribute", "session",
    "sessions", "fancam", "fan cam", "tv", "bootleg", "bootlegs",
];

pub fn score_result(t: &Track, r: &YtResult, clean: bool) -> f64 {
    let mut best = score_one(t, r, clean);
    // video titles are often "Artist - Title" (or the other way round) from an
    // uploader whose channel name is not the artist
    if r.video {
        if let Some((a, ti)) = cut_dash(&r.title) {
            let ti = clean_video_title(&ti);
            // the words of the whole title still count ("Song – Artist | Drum Cover")
            let raw = word_penalty(t, &r.title.to_lowercase(), clean);
            // someone else's upload of the song ("Artist - Song (Lyrics)")
            let stranger = if own_channel(&t.artist, &r.artist) { 0.0 } else { 1.0 };
            let lr = r.title.to_lowercase();
            let lt = format!("{} {}", t.title, t.album).to_lowercase();
            let lyric = if stranger > 0.0 && LYRIC_WORDS.iter().any(|w| contains_word(&lr, w) && !contains_word(&lt, w)) { 1.0 } else { 0.0 };
            for (artist, title) in [(a.clone(), ti.clone()), (ti.clone(), clean_video_title(&a))] {
                let own = word_penalty(t, &title.to_lowercase(), clean);
                let v = YtResult { artist, title, ..r.clone() };
                best = best.max(score_one(t, &v, clean) - (raw - own).max(0.0) - stranger - lyric);
            }
        }
        // "Song (Remix)" by "Good Vibes Event Co": filmed at a party or festival
        let ch = r.artist.to_lowercase();
        let lt = format!("{} {}", t.title, t.artist).to_lowercase();
        if BAD_CHANNEL_WORDS.iter().any(|w| contains_word(&ch, w) && !contains_word(&lt, w)) {
            best -= 1.0;
        }
    }
    best
}

fn score_one(t: &Track, r: &YtResult, clean: bool) -> f64 {
    let mut sim = similarity(&t.title, &r.title);
    // "Lose Yourself (From "8 Mile")" is the same song as "Lose Yourself"
    let (a, b) = (strip_parens(&t.title), strip_parens(&r.title));
    if !a.is_empty() && !b.is_empty() {
        sim = sim.max(0.9 * similarity(&a, &b));
    }
    // Spotify's "Title - 12\" Club Mix", "Title - 2001 Remaster"
    if let Some((head, _)) = t.title.split_once(" - ") {
        sim = sim.max(0.9 * similarity(head, &r.title)).max(0.9 * similarity(head, &b));
    }
    let am = artist_match(&t.artist, &r.artist);
    let mut s = 2.0 * sim + 1.5 * am;
    if sim < 0.5 {
        s -= 2.0; // a different song by the same artist with a similar length
    }
    // someone else's version (a cover, karaoke, a tribute act) often has the very
    // same length: the artist counts more than the length
    let known = !tokens(&first_artist(&t.artist)).is_empty() && !tokens(&r.artist).is_empty();
    if known && am < 0.3 {
        s -= 1.5;
    }
    if t.dur_ms > 0 && r.dur > 0 {
        let d = (t.dur_ms as f64 / 1000.0 - r.dur as f64).abs();
        let mut pts: f64 = if d <= 3.0 {
            1.5
        } else if d <= 7.0 {
            0.9
        } else if d <= 15.0 {
            0.2
        } else if d <= 30.0 {
            -0.5
        } else if d <= 60.0 {
            -1.0
        } else {
            -2.0
        };
        // the artist's own release of the song, only in another length (an album
        // version instead of the radio edit) beats a stranger's upload
        let long = r.dur as f64 > 1.6 * (t.dur_ms as f64 / 1000.0);
        if !r.video && am >= 0.8 && sim >= 0.85 {
            pts = pts.max(if long { -1.0 } else { -0.5 });
        }
        s += pts;
    }
    // never a censored version when an explicit one exists (unless clean versions are wanted)
    if clean && r.explicit {
        s -= 0.8;
    } else if clean && t.explicit {
        s += 0.6;
    } else if r.explicit {
        s += 0.6;
    } else if t.explicit {
        s -= 0.8;
    }
    let lr = r.title.to_lowercase();
    s -= word_penalty(t, &lr, clean);
    let lt = format!("{} {} {}", t.title, t.album, t.artist).to_lowercase();
    // "New Sensation" from "Tribute to INXS", a song on "Live at Lollapalooza"
    let la = format!("{} {}", r.album, r.artist).to_lowercase();
    let lra = r.artist.to_lowercase();
    if BAD_ARTIST_WORDS.iter().any(|w| contains_word(&lra, w) && !contains_word(&lt, w)) {
        s -= 3.0;
    } else if BAD_ALBUM_WORDS.iter().any(|w| contains_word(&la, w) && !contains_word(&lt, w)) {
        s -= 1.2;
    }
    // "Song @ Tomorrowland 2024", "Song (Glastonbury 2019)": a festival or show with a year
    if (lr.contains(" @ ") || lr.contains("@ ")) && !lt.contains('@') {
        s -= 1.0;
    }
    // the album of the playlist's song: the very version that is in the playlist
    if !t.album.is_empty() && !r.album.is_empty() {
        let (ta, ra) = (album_core(&t.album), album_core(&r.album));
        if !ta.is_empty() && (ta == ra || similarity(&ta, &ra) >= 0.85) {
            s += 0.5;
        }
    }
    if r.video {
        s -= 0.4;
    }
    // YouTube Music lists the original first; later rows are more often other versions
    s += match r.rank {
        0 => 0.3,
        1 => 0.15,
        _ => 0.0,
    };
    s
}

/// Points off (a positive number) for words in a result's title that mark another version.
fn word_penalty(t: &Track, lr: &str, clean: bool) -> f64 {
    let lt = format!("{} {} {}", t.title, t.album, t.artist).to_lowercase();
    let mut s = 0.0;
    for w in BAD_WORDS {
        if clean && (*w == "clean" || *w == "censored" || *w == "radio edit") {
            continue;
        }
        if contains_word(lr, w) && !contains_word(&lt, w) {
            s += if HEAVY_WORDS.contains(w) { 3.0 } else { 1.5 };
        }
    }
    // "Song (432Hz)": retuned
    if RE_HZ.is_match(lr) && !RE_HZ.is_match(&lt) {
        s += 3.0;
    }
    // "Song (David R. Fuller Mix)": someone's remix ("Original Mix" is the song itself)
    if contains_word(lr, "mix") && !contains_word(&lt, "mix") && !lr.contains("original mix") {
        s += 1.0;
    }
    s
}

/// The channel is the artist's own ("Billy Ocean", "PhilCollinsVEVO", "Adele - Topic").
fn own_channel(artist: &str, channel: &str) -> bool {
    if artist_match(artist, channel) >= 0.8 {
        return true;
    }
    let w = tokens(&first_artist(artist)).join("");
    let g = tokens(channel).join("");
    !w.is_empty() && g.contains(&w)
}

/// "Currents (Deluxe Edition)" → "currents"
fn album_core(a: &str) -> String {
    let x = strip_parens(a);
    let mut a = if x.is_empty() { a.to_lowercase() } else { x.to_lowercase() };
    for w in [" - single", " - ep", " (deluxe)", " deluxe edition", " deluxe", " (remastered)", " remastered", " expanded edition"] {
        if let Some(i) = a.find(w) {
            a.truncate(i);
        }
    }
    a.trim().to_string()
}

/// The version of the song search: songs found by an older one are looked at again once.
pub const MATCHER: i64 = 3;

pub fn match_youtube(t: &Track) -> Result<YtResult, String> {
    match_scored(t).map(|m| m.best)
}

/// The best result, its score, and the score of every result seen.
pub struct Matched {
    pub best: YtResult,
    pub score: f64,
    pub seen: HashMap<String, f64>,
}

pub fn match_scored(t: &Track) -> Result<Matched, String> {
    let clean = cur().clean;
    let q = format!("{} {}", first_artist(&t.artist), core_title(&t.title));
    let mut m = Matched { best: YtResult::default(), score: -99.0, seen: HashMap::new() };
    fn try_q(t: &Track, clean: bool, q: &str, params: &str, m: &mut Matched) -> Result<(), String> {
        for r in ytm_search(q, params)? {
            let sc = score_result(t, &r, clean);
            if std::env::var_os("MP3MKR_DEBUG_MATCH").is_some() {
                eprintln!("    {sc:5.2}  [{}] {:?} by {:?} · {:?} · {}s{}{} ({q})", if params == YTM_SONGS { "song" } else { "video" }, r.title, r.artist, r.album, r.dur, if r.explicit { " E" } else { "" }, if r.rank < 2 { format!(" #{}", r.rank) } else { String::new() });
            }
            let e = m.seen.entry(r.id.clone()).or_insert(sc);
            *e = e.max(sc);
            if sc > m.score {
                m.best = r;
                m.score = sc;
            }
        }
        Ok(())
    }
    try_q(t, clean, &q, YTM_SONGS, &mut m)?;
    // the top results can miss the right version (e.g. only the short edit of a
    // 6-minute original); naming the album usually brings it up
    let alb = album_hint(&t.album, &t.title);
    if m.score < 3.5 && !alb.is_empty() {
        let _ = try_q(t, clean, &format!("{q} {alb}"), YTM_SONGS, &mut m);
    }
    if m.score < 3.5 {
        let _ = try_q(t, clean, &q, YTM_VIDEOS, &mut m);
    }
    if m.best.id.is_empty() || m.score < 1.5 {
        return Err("no matching song found on YouTube".into());
    }
    Ok(m)
}

impl Matched {
    /// Other results nearly as good, best first (for when YouTube refuses the best one).
    pub fn alternatives(&self) -> Vec<String> {
        let mut v: Vec<(&String, &f64)> = self.seen.iter().filter(|(id, sc)| **id != self.best.id && **sc >= (self.score - 2.0).max(2.5)).collect();
        v.sort_by(|a, b| b.1.total_cmp(a.1));
        v.into_iter().take(3).map(|(id, _)| id.clone()).collect()
    }
}

/// Whether a song found by an older search should be swapped for the new best one.
pub fn better_than_old(m: &Matched, old: &str) -> bool {
    if m.best.id == old {
        return false;
    }
    match m.seen.get(old) {
        Some(o) => m.score - o >= 1.0,
        None => m.score >= 3.5, // not even among the results any more: only for a good match
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services() {
        assert_eq!(detect_service("https://music.apple.com/at/playlist/x/pl.u-1"), "apple");
        assert_eq!(detect_service("https://open.spotify.com/playlist/37i9"), "spotify");
        assert_eq!(detect_service("https://music.youtube.com/playlist?list=PL1"), "youtube");
        assert_eq!(detect_service("https://youtu.be/abc"), "youtube");
        assert_eq!(detect_service("hello"), "");
        assert_eq!(apple_storefront("https://music.apple.com/at/playlist/x"), "at");
        assert_eq!(apple_storefront("https://music.apple.com/playlist/x"), "us");
    }

    #[test]
    fn score_prefers_explicit_original() {
        let t = Track { title: "Lose Yourself".into(), artist: "Eminem".into(), dur_ms: 326_000, explicit: true, ..Default::default() };
        let orig = YtResult { id: "a".into(), title: "Lose Yourself".into(), artist: "Eminem".into(), dur: 327, explicit: true, ..Default::default() };
        let cleanv = YtResult { explicit: false, ..orig.clone() };
        let live = YtResult { title: "Lose Yourself (Live)".into(), ..orig.clone() };
        let other = YtResult { title: "Without Me".into(), ..orig.clone() };
        let so = score_result(&t, &orig, false);
        assert!(so > score_result(&t, &cleanv, false));
        assert!(so > score_result(&t, &live, false));
        assert!(so > score_result(&t, &other, false));
        // asked for clean versions: the clean one wins
        assert!(score_result(&t, &cleanv, true) > score_result(&t, &orig, true));
    }

    #[test]
    fn score_avoids_other_versions() {
        let yr = |title: &str, artist: &str, album: &str, dur: i64, video: bool, rank: usize| YtResult {
            id: title.into(),
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            dur,
            video,
            rank,
            ..Default::default()
        };
        let best = |t: &Track, rs: &[YtResult]| -> String {
            rs.iter().max_by(|a, b| score_result(t, a, false).total_cmp(&score_result(t, b, false))).unwrap().title.clone()
        };
        // a party video of a remix vs the artist's song in another length
        let t = Track { title: "Music Sounds Better With You - 12\" Club Mix".into(), artist: "Stardust".into(), dur_ms: 235_000, ..Default::default() };
        let rs = [
            yr("Music Sounds Better With You", "Stardust", "Music Sounds Better With You", 404, false, 0),
            yr("Stardust - Music Sounds Better With You (Remix)", "Good Vibes Event Co", "", 241, true, 3),
            yr("Stardust - Music Sounds Better With You (Live at Tomorrowland)", "Tomorrowland", "", 236, true, 4),
        ];
        assert_eq!(best(&t, &rs), "Music Sounds Better With You");
        // a cover with the same length vs the artist's longer album version
        let t = Track { title: "Lady (Hear Me Tonight)".into(), artist: "Modjo".into(), dur_ms: 274_000, ..Default::default() };
        let rs = [
            yr("Lady (Hear Me Tonight)", "Sunscreen", "Summer Hits, Vol. 1", 276, false, 3),
            yr("Lady (Hear Me Tonight)", "Modjo", "Modjo", 308, false, 0),
            yr("modjo - Lady [hear me tonight] (INSTRUMENTAL VERSION)", "William Jones", "", 275, true, 1),
            yr("Modjo - Lady (Hear Me Tonight) (432Hz)", "x", "", 274, true, 2),
        ];
        assert_eq!(best(&t, &rs), "Lady (Hear Me Tonight)");
        assert!(score_result(&t, &rs[1], false) > score_result(&t, &rs[0], false));
        // a tribute album and a live album
        let t = Track { title: "New Sensation".into(), artist: "INXS".into(), album: "Kick".into(), dur_ms: 219_000, ..Default::default() };
        let rs = [
            yr("New Sensation", "Pop Beatz", "New Sensation - Tribute to INXS", 218, false, 0),
            yr("New Sensation", "INXS", "Live Baby Live", 221, false, 1),
            yr("New Sensation", "INXS", "Kick", 220, false, 2),
        ];
        assert_eq!(best(&t, &rs), "New Sensation");
        assert_eq!(rs.iter().max_by(|a, b| score_result(&t, a, false).total_cmp(&score_result(&t, b, false))).unwrap().album, "Kick");
        // the same words in the playlist's own song are fine
        let t = Track { title: "Moves Like Jagger - Studio Recording From \"The Voice\" Performance".into(), artist: "Maroon 5".into(), dur_ms: 201_000, ..Default::default() };
        let r = yr("Moves Like Jagger (Studio Recording From \"The Voice\" Performance)", "Maroon 5", "Hands All Over", 202, false, 0);
        assert!(score_result(&t, &r, false) > 4.0);
        // a singer "in the style of" the artist, a drum cover, the official video
        let t = Track { title: "Summer Of '69".into(), artist: "Bryan Adams".into(), album: "Reckless".into(), dur_ms: 216_000, ..Default::default() };
        let rs = [
            yr("Summer of 69 (Classic Version)", "Bryan Adams", "Classic", 249, false, 0),
            yr("Summer Of '69", "Done Again (In The Style of Bryan Adams)", "Hits Doctor Music in the style of Bryan Adams - Vol. 1", 214, false, 3),
            yr("Summer of '69 – Bryan Adams | Drum Cover by Hansika | Rhythm Story Studios", "The Rhythm Story", "", 213, true, 4),
            yr("Bryan Adams - Summer Of 69 - Drum Play-Along", "Groove Warehouse", "", 215, true, 5),
            yr("Bryan Adams - Summer Of 69 (Official Music Video)", "Bryan Adams", "", 208, true, 0),
        ];
        assert_eq!(best(&t, &rs), "Bryan Adams - Summer Of 69 (Official Music Video)");
        // a stranger's lyrics video vs the artist's own
        let t = Track { title: "Against All Odds (Take a Look at Me Now) - 2016 Remaster".into(), artist: "Phil Collins".into(), dur_ms: 206_000, ..Default::default() };
        let rs = [
            yr("Phil Collins - Against All Odds (Lyrics)", "Young Pilgrim Music", "", 206, true, 1),
            yr("Against All Odds - Phil Collins (Visualizer) | Catchy Music Studio", "CATCHY MUSIC STUDIO", "", 205, true, 2),
            yr("Against All Odds", "Phil Collins", "", 208, true, 3),
        ];
        assert_eq!(best(&t, &rs), "Against All Odds");
        // the artist's 8-minute album version vs the single on a compilation
        let t = Track { title: "Caribbean Queen (No More Love On the Run)".into(), artist: "Billy Ocean".into(), dur_ms: 244_000, ..Default::default() };
        let rs = [
            yr("Caribbean Queen (No More Love On the Run)", "Billy Ocean", "Suddenly (Expanded Edition)", 476, false, 0),
            yr("Caribbean Queen (No More Love On the Run)", "Billy Ocean", "Mother's Day Songs", 222, false, 1),
            yr("Billy ocean - Caribbean queen [Letra en español]", "dooblsftlxh", "", 242, true, 0),
        ];
        assert_eq!(rs.iter().max_by(|a, b| score_result(&t, a, false).total_cmp(&score_result(&t, b, false))).unwrap().album, "Mother's Day Songs");
    }

    #[test]
    fn yt_thumbnails() {
        assert_eq!(yt_cover("https://i.ytimg.com/vi/CvBfHwUxHIk/hqdefault.jpg"), "https://i.ytimg.com/vi/CvBfHwUxHIk/hq720.jpg");
        assert_eq!(yt_cover("https://lh3.googleusercontent.com/x"), "https://lh3.googleusercontent.com/x");
    }
}
#[cfg(test)]
mod one_song {
    /// MP3MKR_ONE="Artist|Title|seconds|album" cargo test one_song -- --ignored --nocapture
    #[test]
    #[ignore]
    fn one_song() {
        let v = std::env::var("MP3MKR_ONE").unwrap();
        let p: Vec<&str> = v.split('|').collect();
        let t = crate::state::Track { artist: p[0].into(), title: p[1].into(), dur_ms: p[2].parse::<i64>().unwrap() * 1000, album: p.get(3).unwrap_or(&"").to_string(), ..Default::default() };
        std::env::set_var("MP3MKR_DEBUG_MATCH", "1");
        let m = super::match_scored(&t).unwrap();
        eprintln!("BEST {:.2} {} {:?} by {:?}", m.score, m.best.id, m.best.title, m.best.artist);
    }
}

#[cfg(test)]
mod cover_tests {
    use super::*;

    #[test]
    fn youtube_music_rows() {
        let album = r#"{"runs":[{"text":"Selena Gomez & The Scene"},{"text":" • "},{"text":"1999","navigationEndpoint":{"browseEndpoint":{"browseEndpointContextSupportedConfigs":{"browseEndpointContextMusicConfig":{"pageType":"MUSIC_PAGE_TYPE_ALBUM"}}}}},{"text":" • "},{"text":"2011"}]}"#;
        let row = |line: &str, pic: &str| {
            serde_json::from_str::<Value>(&format!(
                r#"{{"videoId":"aBcDeFgHiJk","title":{{"runs":[{{"text":"Love"}}]}},"longBylineText":{line},"thumbnail":{{"thumbnails":[{{"url":"x"}},{{"url":"{pic}"}}]}}}}"#
            ))
            .unwrap()
        };
        let (id, x) = ytm_song(&row(album, "https://yt3.googleusercontent.com/ab=w544-h544-l90-rj")).unwrap();
        assert_eq!((id.as_str(), x.artist.as_str(), x.album.as_str(), x.year.as_str()), ("aBcDeFgHiJk", "Selena Gomez & The Scene", "1999", "2011"));
        assert_eq!(x.cover, "https://yt3.googleusercontent.com/ab=w1000-h1000-l90-rj");
        let mut t = Track { title: "Love".into(), artist: "SelenaVEVO".into(), cover: "thumb".into(), ..Default::default() };
        apply_ytm(&x, &mut t);
        assert!(t.exact && t.cover == x.cover && t.album == "1999" && t.artist == x.artist);
        // a video keeps its preview picture and its names
        let (_, v) = ytm_song(&row(r#"{"runs":[{"text":"Someone"},{"text":" • "},{"text":"1.3M views"}]}"#, "https://i.ytimg.com/vi/a/hq720.jpg")).unwrap();
        let mut t = Track { title: "Love".into(), artist: "Me".into(), cover: "thumb".into(), ..Default::default() };
        apply_ytm(&v, &mut t);
        assert!(t.exact && t.cover == "thumb" && t.artist == "Me" && v.album.is_empty());
    }

    /// Reads public lists of the services that have no yt-dlp behind them.
    #[test]
    #[ignore]
    fn live_new_services() {
        for (svc, u) in [
            ("deezer", "https://www.deezer.com/en/playlist/3155776842"),
            ("deezer", "https://www.deezer.com/album/302127"),
            ("tidal", "https://tidal.com/browse/playlist/b0d95b5e-7c4f-4dae-b042-b8c6228c2ba4"),
        ] {
            assert_eq!(detect_service(u), svc);
            let f = fetch_playlist(svc, u).unwrap();
            let t = &f.tracks[0];
            println!("{svc}: {} ({} songs, cover {}) first: {} - {} [{}] {} s, {}", f.name, f.tracks.len(), !f.cover.is_empty(), t.artist, t.title, t.album, t.dur_ms / 1000, t.cover);
            assert!(!f.name.is_empty() && f.tracks.len() > 5 && f.tracks.iter().all(|t| !t.title.is_empty() && !t.artist.is_empty() && t.dur_ms > 0));
            let mut t = f.tracks[1].clone();
            enrich(&mut t, svc);
            println!("  enriched: {:?}", (&t.title, &t.artist, &t.album, &t.album_artist, t.track_no, t.track_count, &t.year, &t.genre, t.explicit));
        }
    }

    #[test]
    fn songs_in_a_list_twice() {
        let mut ids: Vec<String> = ["a", "b", "a", "c", "a", "b"].map(String::from).to_vec();
        number_repeats(&mut ids.iter_mut().collect::<Vec<_>>());
        assert_eq!(ids, ["a", "b", "a#2", "c", "a#3", "b#2"]);
        assert_eq!((base_id("a#3"), base_id("a")), ("a", "a"));
    }

    #[test]
    fn mixed_records() {
        for a in ["Pop Party", "Toddler and Children Singalong Vol. 2", "00s Middle School Dance", "Party Hits", "Indie Hits", "Reflections - A Retrospective", "2001 Instrumental"] {
            assert!(looks_mixed(a), "{a}");
        }
        for a in ["When the Sun Goes Down", "The Fame Monster (Deluxe Edition)", "2001", "No More Drama", "Get Rich Or Die Tryin'"] {
            assert!(!looks_mixed(a), "{a}");
        }
        assert!(is_various("Various Artists") && !is_various("Varg"));
        assert!(same_album("Meteora", "Meteora (Bonus Edition)") && !same_album("2001", "Party Hits") && !same_album("2001", "2001 Instrumental"));
    }

    #[test]
    fn spotify_song_page() {
        let e: Value = serde_json::from_str(r#"{"releaseDate":{"isoString":"1987-11-12T00:00:00Z"},"visualIdentity":{"image":[{"url":"m","maxWidth":300},{"url":"l","maxWidth":640},{"url":"s","maxWidth":64}]}}"#).unwrap();
        let mut t = Track { cover: "list".into(), ..Default::default() };
        spotify_apply(&e, &mut t);
        assert!(t.exact && t.cover == "l" && t.year == "1987");
    }
}
