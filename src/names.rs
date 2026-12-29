//! File names from a pattern the user types, like date formats: "ar - t"
//! gives "Artist - Title.mp3". Codes are whole words; any other text stays,
//! and text in 'single quotes' is never replaced.

use crate::state::*;
use crate::text::*;
use regex::Regex;
use serde::Serialize;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

#[derive(Serialize)]
pub struct Code {
    pub code: &'static str,
    pub desc: &'static str,
}

/// The codes, in the order the settings window shows them.
pub const NAME_CODES: [Code; 11] = [
    Code { code: "t", desc: "title" },
    Code { code: "ar", desc: "artist" },
    Code { code: "fa", desc: "main artist" },
    Code { code: "a", desc: "album" },
    Code { code: "aa", desc: "album artist" },
    Code { code: "n", desc: "playlist position" },
    Code { code: "tn", desc: "track number" },
    Code { code: "d", desc: "disc" },
    Code { code: "y", desc: "year" },
    Code { code: "g", desc: "genre" },
    Code { code: "p", desc: "playlist" },
];

/// What a file name can be made of.
#[derive(Default, Clone, Debug)]
pub struct NameInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub year: String,
    pub genre: String,
    pub playlist: String,
    pub track_no: i64,
    pub disc_no: i64,
    pub pos: i64,
    pub total: i64,
}

/// Older settings ("", "artist", "number") as patterns.
pub fn name_template(s: &str) -> String {
    match s.trim() {
        "" => "t".into(),
        "artist" => "ar - t".into(),
        "number" => "n t".into(),
        _ => s.to_string(),
    }
}

fn is_code(w: &str) -> bool {
    NAME_CODES.iter().any(|c| c.code == w)
}

pub fn check_template(tpl: &str) -> Result<(), String> {
    let tpl = name_template(tpl);
    if tpl.chars().count() > 120 {
        return Err("file name pattern is too long".into());
    }
    let mut found = false;
    scan_template(&tpl, |_, code| found |= !code.is_empty());
    if !found {
        return Err("use at least one code, like t for the title".into());
    }
    Ok(())
}

/// Calls f for every piece: (literal text, "") or ("", code).
pub fn scan_template(tpl: &str, mut f: impl FnMut(&str, &str)) {
    let rs: Vec<char> = tpl.chars().collect();
    let mut i = 0;
    while i < rs.len() {
        if rs[i] == '\'' {
            let mut j = i + 1;
            while j < rs.len() && rs[j] != '\'' {
                j += 1;
            }
            if j == i + 1 && j < rs.len() {
                f("'", ""); // '' is a quote mark
            } else {
                f(&rs[i + 1..j.min(rs.len())].iter().collect::<String>(), "");
            }
            i = j + 1;
        } else if rs[i].is_alphabetic() {
            let mut j = i;
            while j < rs.len() && (rs[j].is_alphabetic() || rs[j].is_numeric()) {
                j += 1;
            }
            let w: String = rs[i..j].iter().collect();
            if is_code(&w) {
                f("", &w);
            } else {
                f(&w, "");
            }
            i = j;
        } else {
            f(&rs[i].to_string(), "");
            i += 1;
        }
    }
}

static RE_EMPTY_PAIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\s*\)|\[\s*\]|\{\s*\}").unwrap());
static RE_DASH_RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*[-–—]\s*(?:[-–—]\s*)+").unwrap());
static RE_SEP_EDGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\s\-–—_.,·|]+|[\s\-–—_,·|]+$").unwrap());

/// Fills in a pattern; pieces around missing values are tidied up
/// ("ar - t" without an artist is just "Title").
pub fn expand_name(tpl: &str, i: &NameInfo) -> String {
    let pad = |n: i64, w: usize| if n <= 0 { String::new() } else { format!("{n:0w$}") };
    let pos_w = 2.max(i.total.to_string().len());
    let mut b = String::new();
    scan_template(&name_template(tpl), |lit, code| {
        if code.is_empty() {
            b.push_str(lit);
            return;
        }
        let v = match code {
            "t" => i.title.clone(),
            "ar" => file_artist(&i.artist, &i.title),
            "fa" => first_artist(&i.artist),
            "a" => i.album.clone(),
            "aa" => {
                if i.album_artist.is_empty() {
                    first_artist(&i.artist)
                } else {
                    i.album_artist.clone()
                }
            }
            "n" => pad(i.pos, pos_w),
            "tn" => pad(i.track_no, 2),
            "d" => pad(i.disc_no, 1),
            "y" => {
                if i.year.len() >= 4 {
                    i.year[..4].to_string()
                } else {
                    String::new()
                }
            }
            "g" => i.genre.clone(),
            "p" => i.playlist.clone(),
            _ => String::new(),
        };
        b.push_str(&v.replace(['/', '\\'], "-"));
    });
    let mut s = b;
    for _ in 0..3 {
        s = RE_EMPTY_PAIR.replace_all(&s, "").into_owned();
        s = RE_DASH_RUN.replace_all(&s, " - ").into_owned();
        s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        s = RE_SEP_EDGE.replace_all(&s, "").into_owned();
    }
    if s.is_empty() {
        s = i.title.clone();
    }
    s
}

/// Avoids "A, B - Song (feat. B)": when the title credits featured artists,
/// only the main artist goes in front.
pub fn file_artist(artist: &str, title: &str) -> String {
    if RE_FEAT.is_match(title) || RE_FEAT_END.is_match(title) || title.to_lowercase().contains("(ft. ") {
        first_artist(artist)
    } else {
        artist.to_string()
    }
}

/// A song's file name (without .mp3) from the chosen pattern.
pub fn file_base(i: &NameInfo) -> String {
    let s = cur();
    if s.plain {
        let mut i = i.clone();
        // the featured artists go with the brackets, as they would with them
        i.artist = file_artist(&i.artist, &i.title);
        i.title = plain_title(&i.title);
        return expand_name(&s.naming, &i);
    }
    expand_name(&s.naming, i)
}

/// A song's title as files, tags and lists show it: with or without its (…) and […].
pub fn shown_title(title: &str) -> String {
    if cur().plain {
        plain_title(title)
    } else {
        title.to_string()
    }
}

/// Makes a name safe for FAT32/exFAT/NTFS and every system.
pub fn sanitize(s: &str) -> String {
    let mut b = String::new();
    for r in s.chars() {
        match r {
            c if (c as u32) < 32 || c as u32 == 0x7f => {}
            ':' | '/' | '\\' | '|' => b.push('-'),
            '<' | '>' | '"' | '?' | '*' => {}
            c => b.push(c),
        }
    }
    let mut out = b.split_whitespace().collect::<Vec<_>>().join(" ");
    while out.len() > 120 {
        out.pop();
    }
    let out = out.trim_end_matches(['.', ' ']).to_string();
    if is_reserved(&out) {
        format!("_{out}")
    } else {
        out
    }
}

pub fn unique_name(base: &str, used: &std::collections::HashSet<String>) -> String {
    let base = if base.is_empty() { "Unknown" } else { base };
    let mut name = format!("{base}.mp3");
    let mut i = 2;
    // "Song 2.mp3" when names are to be without brackets
    let plain = cur().plain;
    while used.contains(&name.to_lowercase()) {
        name = if plain { format!("{base} {i}.mp3") } else { format!("{base} ({i}).mp3") };
        i += 1;
    }
    name
}

// ---------------------------------------------------------------- tags of older files

/// The text tags of an MP3 (ID3v2.3/2.4), so files from older versions can
/// be renamed by album, year and so on.
pub fn read_id3(path: &Path) -> Option<BTreeMap<String, String>> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut hdr = [0u8; 10];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[..3] != b"ID3" {
        return None;
    }
    let ver = hdr[3];
    let size = ((hdr[6] as usize) << 21 | (hdr[7] as usize) << 14 | (hdr[8] as usize) << 7 | hdr[9] as usize).min(4 << 20);
    let mut body = Vec::with_capacity(size);
    f.take(size as u64).read_to_end(&mut body).ok()?;
    let mut out = BTreeMap::new();
    let mut i = 0;
    while i + 10 <= body.len() {
        let id = &body[i..i + 4];
        if id[0] == 0 {
            break;
        }
        let fs = if ver >= 4 {
            (body[i + 4] as usize) << 21 | (body[i + 5] as usize) << 14 | (body[i + 6] as usize) << 7 | body[i + 7] as usize
        } else {
            u32::from_be_bytes([body[i + 4], body[i + 5], body[i + 6], body[i + 7]]) as usize
        };
        i += 10;
        if fs == 0 || i + fs > body.len() {
            break;
        }
        let id = String::from_utf8_lossy(id).into_owned();
        if id.starts_with('T') && id != "TXXX" {
            out.insert(id, id3_text(&body[i..i + fs]));
        }
        i += fs;
    }
    Some(out)
}

fn id3_text(b: &[u8]) -> String {
    if b.is_empty() {
        return String::new();
    }
    let (enc, mut b) = (b[0], &b[1..]);
    let s = match enc {
        1 | 2 => {
            let mut be = enc == 2;
            if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
                be = true;
                b = &b[2..];
            } else if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
                be = false;
                b = &b[2..];
            }
            let u: Vec<u16> = b
                .chunks_exact(2)
                .map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) })
                .collect();
            String::from_utf16_lossy(&u)
        }
        0 => b.iter().map(|&c| c as char).collect(),
        _ => String::from_utf8_lossy(b).into_owned(),
    };
    s.split('\0').next().unwrap_or("").trim().to_string()
}

/// Completes an entry made by an older version from its file's tags.
pub fn fill_from_tags(e: &mut MEntry, path: &Path) {
    if !e.album.is_empty() || !e.year.is_empty() || e.tagged {
        return;
    }
    e.tagged = true;
    let Some(t) = read_id3(path) else { return };
    let g = |k: &str| t.get(k).cloned().unwrap_or_default();
    e.album = g("TALB");
    e.album_artist = g("TPE2");
    e.genre = g("TCON");
    e.year = g("TYER");
    if e.year.is_empty() {
        e.year = g("TDRC");
    }
    let num = |s: String| s.split('/').next().unwrap_or("").trim().parse::<i64>().unwrap_or(0);
    e.track_no = num(g("TRCK"));
    e.disc_no = num(g("TPOS"));
}

/// Copies what a fresh playlist read knows into an entry.
pub fn merge_meta(e: &mut MEntry, t: &Track) {
    let set = |d: &mut String, v: &str| {
        if !v.is_empty() {
            *d = v.to_string()
        }
    };
    set(&mut e.title, &t.title);
    set(&mut e.artist, &t.artist);
    set(&mut e.album, &t.album);
    set(&mut e.album_artist, &t.album_artist);
    set(&mut e.year, &t.year);
    set(&mut e.genre, &t.genre);
    if t.track_no > 0 {
        e.track_no = t.track_no;
    }
    if t.disc_no > 0 {
        e.disc_no = t.disc_no;
    }
}

pub fn entry_info(e: &MEntry, pos: i64, total: i64, playlist: &str) -> NameInfo {
    let title = if e.title.is_empty() { e.file.trim_end_matches(".mp3").to_string() } else { e.title.clone() };
    NameInfo {
        title,
        artist: e.artist.clone(),
        album: e.album.clone(),
        album_artist: e.album_artist.clone(),
        year: e.year.clone(),
        genre: e.genre.clone(),
        playlist: playlist.to_string(),
        track_no: e.track_no,
        disc_no: e.disc_no,
        pos,
        total,
    }
}

pub fn track_info(t: &Track, total: i64, playlist: &str) -> NameInfo {
    NameInfo {
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        album_artist: t.album_artist.clone(),
        year: t.year.clone(),
        genre: t.genre.clone(),
        playlist: playlist.to_string(),
        track_no: t.track_no,
        disc_no: t.disc_no,
        pos: t.index as i64 + 1,
        total,
    }
}
