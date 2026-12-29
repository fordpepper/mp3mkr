//! Comparing song titles and artists, cleaning up names.

use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        pub static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}

re!(RE_FEAT, r"(?i)\s*[\(\[]\s*(feat\.?|ft\.?|featuring|with)\s[^\)\]]*[\)\]]");
re!(RE_FEAT_END, r"(?i)\s+(feat\.?|ft\.?|featuring)\s.*$");
re!(RE_REMAST, r"(?i)\s*([\(\[][^\)\]]*remaster[^\)\]]*[\)\]]|\s-\s.*remaster.*$)");
re!(RE_NON_WORD, r"[^\p{L}\p{N}]+");
re!(RE_PARENS, r"\s*[\(\[][^\)\]]*[\)\]]");
re!(RE_VIDEO_JUNK, r"(?i)\s*[\(\[](official[^\)\]]*|[^\)\]]*lyrics?( video)?|audio|[^\)\]]*\b(?:hd|hq|4k|8k)\b[^\)\]]*|mv|m/v|visuali[sz]er|video|clip officiel|videoclip)[\)\]]|\s+[-–]\s+official (music )?video$");
re!(RE_ALBUM_KIND, r"(?i)\s+-\s+(single|ep)$");

/// "Song (feat. X) - 2015 Remaster" -> "Song"
pub fn core_title(s: &str) -> String {
    let s = RE_FEAT.replace_all(s, "");
    let s = RE_FEAT_END.replace_all(&s, "");
    let s = RE_REMAST.replace_all(&s, "");
    s.trim().to_string()
}

/// "A, B & C" -> "A"
pub fn first_artist(s: &str) -> String {
    let mut s = s.to_string();
    for sep in [", ", " & ", " x ", " feat. ", " ft. ", " and "] {
        if let Some(i) = s.find(sep) {
            s.truncate(i);
        }
    }
    s.trim().to_string()
}

pub fn tokens(s: &str) -> Vec<String> {
    RE_NON_WORD.replace_all(&s.to_lowercase(), " ").split_whitespace().map(String::from).collect()
}

/// 0..1: how many words of the core titles they share.
pub fn similarity(a: &str, b: &str) -> f64 {
    let (ta, tb) = (tokens(&core_title(a)), tokens(&core_title(b)));
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    if ta.join(" ") == tb.join(" ") {
        return 1.0;
    }
    let mut set: BTreeMap<&str, u8> = BTreeMap::new();
    for t in &ta {
        *set.entry(t).or_default() |= 1;
    }
    for t in &tb {
        *set.entry(t).or_default() |= 2;
    }
    let both = set.values().filter(|v| **v == 3).count();
    both as f64 / set.len() as f64
}

pub fn artist_match(want: &str, got: &str) -> f64 {
    let w = tokens(&first_artist(want)).join(" ");
    let g = tokens(got).join(" ");
    if w.is_empty() || g.is_empty() {
        return 0.0;
    }
    if format!(" {g} ").contains(&format!(" {w} ")) {
        return 1.0;
    }
    similarity(want, got) * 0.8
}

/// "Umbrella (Orange Version)" -> "Umbrella"
pub fn strip_parens(s: &str) -> String {
    RE_PARENS.replace_all(s, "").trim().to_string()
}

/// A song's name without its (…) and […] parts, for the "brackets: remove" setting:
/// "Paper Hearts (feat. Mira Holt)" → "Paper Hearts". A name that is
/// nothing but brackets stays as it is.
pub fn plain_title(s: &str) -> String {
    let p = strip_parens(s).split_whitespace().collect::<Vec<_>>().join(" ");
    let p = p.trim_matches(|c: char| c == '-' || c == '–' || c == ' ').to_string();
    if p.is_empty() {
        s.to_string()
    } else {
        p
    }
}

pub fn clean_video_title(s: &str) -> String {
    RE_VIDEO_JUNK.replace_all(s, "").trim().to_string()
}

/// The artist and title of a video called "Artist - Title", or "Title - Artist"
/// when it is on the artist's own channel.
pub fn video_names(title: &str, channel: &str) -> Option<(String, String)> {
    let (a, t) = cut_dash(title)?;
    let key = |x: &str| x.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let ch = key(channel);
    let owns = |name: &str| !key(name).is_empty() && ch.starts_with(&key(name));
    let right = clean_video_title(&t);
    if owns(&right) && !owns(&a) {
        return Some((right, a));
    }
    Some((a, t))
}

/// Splits "Artist - Title" on a hyphen, en dash or em dash.
pub fn cut_dash(s: &str) -> Option<(String, String)> {
    for d in [" - ", " – ", " — "] {
        if let Some((a, t)) = s.split_once(d) {
            if !a.trim().is_empty() && !t.trim().is_empty() {
                return Some((a.trim().to_string(), t.trim().to_string()));
            }
        }
    }
    None
}

fn is_alnum_byte(b: u8) -> bool {
    // like Go's unicode.IsLetter/IsDigit on a single byte (Latin-1)
    let c = b as char;
    c.is_alphanumeric() && !(b >= 0x80 && c.is_numeric() && !c.is_ascii_digit())
}

/// Whether w appears in s as a whole word.
pub fn contains_word(s: &str, w: &str) -> bool {
    let (sb, wb) = (s.as_bytes(), w.as_bytes());
    if wb.is_empty() {
        return false;
    }
    let mut start = 0;
    while let Some(off) = s[start..].find(w) {
        let i = start + off;
        let before = i == 0 || !is_alnum_byte(sb[i - 1]);
        let after = i + wb.len() >= sb.len() || !is_alnum_byte(sb[i + wb.len()]);
        if before && after {
            return true;
        }
        start = i + 1;
        while start < s.len() && !s.is_char_boundary(start) {
            start += 1;
        }
        if start >= s.len() {
            break;
        }
    }
    false
}

/// The album name worth adding to a search, or "".
pub fn album_hint(album: &str, title: &str) -> String {
    let a = RE_ALBUM_KIND.replace_all(album, "").trim().to_string();
    if a.is_empty() || (similarity(&a, title) == 1.0 && !album.to_lowercase().contains("single")) {
        return String::new();
    }
    a
}

/// "3:45" or "1:02:03" -> seconds (0 when it is not a duration).
pub fn parse_dur(s: &str) -> i64 {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return 0;
    }
    let mut t = 0i64;
    for p in parts {
        match p.parse::<i64>() {
            Ok(n) if !p.starts_with('+') && !p.starts_with('-') => t = t * 60 + n,
            _ => return 0,
        }
    }
    t
}

const RESERVED: [&str; 11] = ["CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "LPT1", "LPT2", "LPT3"];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helpers() {
        assert_eq!(core_title("Hold On (feat. X) - 2015 Remaster"), "Hold On");
        assert_eq!(first_artist("A, B & C"), "A");
        assert_eq!(similarity("Lose Yourself", "lose yourself"), 1.0);
        assert!(contains_word("radio edit version", "edit"));
        assert!(!contains_word("credited", "edit"));
        assert_eq!(parse_dur("3:45"), 225);
        assert_eq!(parse_dur("1:02:03"), 3723);
        assert_eq!(parse_dur("abc"), 0);
        assert_eq!(cut_dash("A – B"), Some(("A".into(), "B".into())));
        assert_eq!(strip_parens("Umbrella (Orange Version)"), "Umbrella");
        assert_eq!(plain_title("Paper Hearts (feat. Mira Holt)"), "Paper Hearts");
        assert_eq!(plain_title("(Don't Wait) Silver Lights [Radio Version]"), "Silver Lights");
        assert_eq!(plain_title("[Intro] Neon River (Edit)"), "Neon River");
        assert_eq!(plain_title("Golden Engine [From The Film- Original Score] (feat. Low Harbor & The Tides)"), "Golden Engine");
        assert_eq!(plain_title("Song (Live) - Remix"), "Song - Remix");
        assert_eq!(plain_title("[Untitled]"), "[Untitled]");
        assert_eq!(plain_title("Song"), "Song");
        assert_eq!(clean_video_title("Song (Official Music Video)"), "Song");
        assert_eq!(clean_video_title("Never Gonna Give You Up (Official Video) (4K Remaster)"), "Never Gonna Give You Up");
        assert_eq!(clean_video_title("Numb [4K UPGRADE]"), "Numb");
        assert_eq!(clean_video_title("Wonderwall (Remastered)"), "Wonderwall (Remastered)");
    }
}

pub fn is_reserved(s: &str) -> bool {
    RESERVED.contains(&s.to_uppercase().as_str())
}
