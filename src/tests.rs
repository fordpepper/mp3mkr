//! The Go version's tests, for the Rust version.

use crate::names::*;
use crate::sources::*;
use crate::state::*;
use crate::sync::*;
use crate::text::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

static LOCK: Mutex<()> = Mutex::new(());

/// Tests share the global settings: one at a time, in a temporary folder.
pub fn setup() -> MutexGuard<'static, ()> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    let base = BASE.get_or_init(|| {
        let b = std::env::temp_dir().join(format!("mp3mkr-tests-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&b);
        std::fs::create_dir_all(b.join("folders")).unwrap();
        let _ = PATHS.set(Paths { cfg: b.join("config.json"), man_dir: b.join("folders"), bin_dir: b.join("bin"), cdir: b.clone() });
        b
    });
    let _ = base;
    *cfg() = Config::default();
    g
}

fn tmpdir(name: &str) -> PathBuf {
    let d = paths().cdir.join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn sanitize_names() {
    for (i, w) in [
        (r#"AC/DC: "Back" in <Black>?. "#, "AC-DC- Back in Black"),
        ("CON", "_CON"),
        ("  many    spaces  ", "many spaces"),
        ("tab\there", "tabhere"),
        ("Beyoncé – Halo", "Beyoncé – Halo"),
        ("trailing...", "trailing"),
    ] {
        assert_eq!(sanitize(i), w, "{i:?}");
    }
    let long = "ä".repeat(300);
    let got = sanitize(&long);
    assert!(got.len() <= 120 && long.starts_with(&got));
}

#[test]
fn unique_names() {
    let used: HashSet<String> = ["a - b.mp3", "a - b (2).mp3"].map(String::from).into();
    assert_eq!(unique_name("A - B", &used), "A - B (3).mp3");
    assert_eq!(unique_name("", &HashSet::new()), "Unknown.mp3");
}

/// "brackets: remove": names without (…) and […], the featured artists gone with them,
/// and a second copy of a song as "Name 2".
#[test]
fn plain_names() {
    let _g = setup();
    let i = NameInfo { title: "Paper Hearts (feat. Mira Holt)".into(), artist: "The Lanterns, Mira Holt".into(), ..Default::default() };
    cfg().settings().naming = "ar - t".into();
    assert_eq!(file_base(&i), "The Lanterns - Paper Hearts (feat. Mira Holt)");
    cfg().settings().plain = true;
    assert_eq!(file_base(&i), "The Lanterns - Paper Hearts");
    cfg().settings().naming = "t".into();
    assert_eq!(file_base(&i), "Paper Hearts");
    assert_eq!(crate::names::shown_title(&i.title), "Paper Hearts");
    let used: HashSet<String> = ["night motel.mp3"].map(String::from).into();
    assert_eq!(unique_name("Night Motel", &used), "Night Motel 2.mp3");
    cfg().settings().plain = false;
    assert_eq!(unique_name("Night Motel", &used), "Night Motel (2).mp3");
}

#[test]
fn title_helpers() {
    assert_eq!(core_title("Umbrella (feat. JAY-Z)"), "Umbrella");
    assert_eq!(core_title("The Sign - 2015 Remastered Version"), "The Sign");
    assert_eq!(first_artist("Kygo & Selena Gomez"), "Kygo");
    assert_eq!(similarity("HUMBLE.", "humble"), 1.0);
    assert!(similarity("Lose Yourself", "Lose Control") < 0.5);
    assert_eq!(clean_video_title("Umbrella (Official Music Video)"), "Umbrella");
    assert!(contains_word("song (radio edit)", "radio edit") && !contains_word("cleaner", "clean"));
}

#[test]
fn score_prefers_explicit_original() {
    let _g = setup();
    let tr = Track { title: "HUMBLE.".into(), artist: "Kendrick Lamar".into(), dur_ms: 177000, explicit: true, ..Default::default() };
    let r = |id: &str, title: &str, artist: &str, dur: i64, explicit: bool| YtResult {
        id: id.into(),
        title: title.into(),
        artist: artist.into(),
        dur,
        explicit,
        ..Default::default()
    };
    let best = score_result(&tr, &r("a", "HUMBLE.", "Kendrick Lamar", 177, true), false);
    for x in [
        r("b", "HUMBLE. (Clean)", "Kendrick Lamar", 177, false),
        r("c", "HUMBLE.", "Kendrick Lamar", 177, false),
        r("d", "HUMBLE. (Remix)", "Kendrick Lamar", 180, true),
        r("e", "HUMBLE.", "Some Karaoke Band", 177, false),
    ] {
        assert!(score_result(&tr, &x, false) < best, "{x:?}");
    }
    let plain = Track { title: "Choosin' Texas".into(), artist: "Ella Langley".into(), dur_ms: 232000, ..Default::default() };
    assert!(score_result(&plain, &r("", "Choosin' Texas", "Ella Langley", 232, false), false) >= 3.5);
    assert!(score_result(&plain, &r("", "Choosin' Texas", "Ella Langley", 400, false), false) < 3.5);
}

#[test]
fn services_and_apple() {
    for (u, w) in [
        ("https://music.apple.com/us/playlist/x/pl.123", "apple"),
        ("https://open.spotify.com/playlist/37i9?si=1", "spotify"),
        ("https://music.youtube.com/playlist?list=PL1", "youtube"),
        ("https://www.youtube.com/playlist?list=PL1", "youtube"),
        ("https://youtu.be/abc", "youtube"),
        ("https://example.com/playlist", ""),
        ("not a url", ""),
    ] {
        assert_eq!(detect_service(u), w, "{u}");
    }
    assert_eq!(apple_storefront("https://music.apple.com/de/playlist/x/pl.1"), "de");
}

#[test]
fn diff_finds_missing_and_cut_off() {
    let _g = setup();
    let dir = tmpdir("diff");
    std::fs::write(dir.join("A - One.mp3"), vec![0u8; 20 << 10]).unwrap();
    std::fs::write(dir.join("A - Cut.mp3"), b"x").unwrap(); // a download cut off
    let mut man = Manifest::default();
    for (id, f) in [("1", "A - One.mp3"), ("2", "A - Two.mp3"), ("old", "B - Old.mp3"), ("4", "A - Cut.mp3")] {
        man.tracks.insert(id.into(), MEntry { file: f.into(), ..Default::default() });
    }
    let tracks: Vec<Track> = ["2", "1", "3", "4"].iter().map(|id| Track { id: id.to_string(), ..Default::default() }).collect();
    let (added, removed) = diff(&dir, &tracks, &man);
    assert_eq!(added.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["2", "3", "4"]);
    assert_eq!(removed, ["old"]);
}

#[test]
fn rename_and_manifest_outside_folder() {
    let _g = setup();
    let dir = tmpdir("rename");
    for f in ["A - One.mp3", "B - One.mp3", "C - Two.mp3", "Two.mp3", "notes.txt"] {
        std::fs::write(dir.join(f), f).unwrap();
    }
    // old versions kept the manifest in the folder
    std::fs::write(
        dir.join(".mp3mkr.json"),
        r#"{"tracks":{"1":{"file":"A - One.mp3","title":"One","artist":"A"},"2":{"file":"B - One.mp3","title":"One","artist":"B"},"3":{"file":"C - Two.mp3","title":"Two","artist":"C"}}}"#,
    )
    .unwrap();
    let mut man = load_manifest(&dir);
    assert_eq!(man.tracks.len(), 3);
    let tracks: Vec<Track> = ["2", "1", "3"].iter().map(|id| Track { id: id.to_string(), ..Default::default() }).collect();
    let used = rename_to_titles(&dir, &tracks, &mut man, &HashSet::new(), "");
    save_manifest(&dir, &mut man);
    for (id, f) in [("2", "One.mp3"), ("1", "One (2).mp3"), ("3", "Two (2).mp3")] {
        assert_eq!(man.tracks[id].file, f, "track {id}");
    }
    assert_eq!(std::fs::read_to_string(dir.join("One.mp3")).unwrap(), "B - One.mp3");
    assert_eq!(std::fs::read_to_string(dir.join("Two.mp3")).unwrap(), "Two.mp3", "a file mp3mkr did not make was overwritten");
    assert!(used.contains("one.mp3") && used.contains("notes.txt"));
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        assert!(n.ends_with(".mp3") || n == "notes.txt", "left in the music folder: {n}");
    }
    assert_eq!(load_manifest(&dir).tracks["2"].file, "One.mp3");
}

#[test]
fn file_artist_names() {
    for (a, t, w) in [
        ("ANOTR, 54 Ultra", "Talk To You (ft. 54 Ultra)", "ANOTR"),
        ("Rihanna, JAY-Z", "Umbrella (feat. JAY-Z)", "Rihanna"),
        ("Kygo & Selena Gomez", "It Ain't Me", "Kygo & Selena Gomez"),
        ("Simon & Garfunkel", "The Boxer", "Simon & Garfunkel"),
    ] {
        assert_eq!(file_artist(a, t), w);
    }
}

#[test]
fn youtube_title_cleanup() {
    let (a, t) = cut_dash("Queen – Bohemian Rhapsody (Official Video Remastered)").unwrap();
    assert_eq!((a.as_str(), clean_video_title(&t).as_str()), ("Queen", "Bohemian Rhapsody"));
    for (i, w) in [
        ("Umbrella (Official Music Video)", "Umbrella"),
        ("Song [Official Lyric Video]", "Song"),
        ("Song (Lyrics)", "Song"),
        ("Song (Visualizer)", "Song"),
        ("Song (Live at Wembley)", "Song (Live at Wembley)"),
        ("Song (feat. X)", "Song (feat. X)"),
        ("I Should Be So Lucky - Official Video", "I Should Be So Lucky"),
    ] {
        assert_eq!(clean_video_title(i), w);
    }
    assert_eq!(strip_parens("Umbrella (Orange Version) [HD]"), "Umbrella");
    // the other way round, on the artist's own channel
    for (t, ch, w) in [
        ("(JUST LIKE) STARTING OVER. (Ultimate Mix, 2020) - John Lennon (official music video HD)", "johnlennon", ("John Lennon", "(JUST LIKE) STARTING OVER. (Ultimate Mix, 2020)")),
        ("Shaddap You Face - Joe Dolce", "JoeDolceVEVO", ("Joe Dolce", "Shaddap You Face")),
        ("Blondie - Call me", "BlondieMusicOfficial", ("Blondie", "Call me")),
        ("Dead Or Alive - You Spin Me Round (Like A Record) [Official 4K Video]", "deadoralivetv", ("Dead Or Alive", "You Spin Me Round (Like A Record) [Official 4K Video]")),
        ("Queen and David Bowie - Under Pressure (Official Video)", "Queen Official", ("Queen and David Bowie", "Under Pressure (Official Video)")),
    ] {
        let (a, b) = video_names(t, ch).unwrap();
        assert_eq!((a.as_str(), b.as_str()), w);
    }
}

fn set(v: serde_json::Value) -> Result<Option<serde_json::Value>, String> {
    let b: Body = serde_json::from_value(v).unwrap();
    crate::api::post("/api/settings", &b)
}

#[test]
fn settings_validation_and_autostart() {
    let _g = setup();
    let tmp = tmpdir("xdg");
    std::env::set_var("XDG_CONFIG_HOME", &tmp);
    std::env::set_var("XDG_DATA_HOME", &tmp);
    let s = cur();
    assert!(s.every_min == 10 && !s.background, "defaults: {s:?}");
    for bad in [
        serde_json::json!({"dailyAt": "7:30"}),
        serde_json::json!({"dailyAt": "24:00"}),
        serde_json::json!({"everyMin": -1}),
        serde_json::json!({"everyMin": 99999}),
        serde_json::json!({"quality": "999"}),
        serde_json::json!({"coverPx": 123}),
        serde_json::json!({"workers": 9}),
        serde_json::json!({"naming": "xyz"}),
    ] {
        assert!(set(bad.clone()).is_err(), "accepted {bad}");
    }
    set(serde_json::json!({"theme": "dark", "dailyAt": "07:30", "wifiOnly": true, "background": true, "startAtLogin": true})).unwrap();
    let s = cur();
    assert!(s.theme == "dark" && s.daily_at == "07:30" && s.wifi_only && s.background && s.every_min == 10, "{s:?}");
    #[cfg(target_os = "linux")]
    {
        let desk = tmp.join("autostart/mp3mkr.desktop");
        assert!(std::fs::read_to_string(&desk).unwrap().contains("-background"));
        set(serde_json::json!({"startAtLogin": false, "theme": "purple"})).unwrap();
        assert!(!desk.exists(), "autostart entry not removed");
    }
    assert_eq!(cur().theme, "");
    let h: i32 = hhmm_now()[..2].parse().unwrap();
    if h > 0 && h < 23 {
        set(serde_json::json!({"dailyAt": "00:00"})).unwrap();
        assert_eq!(cfg().last_daily, today(), "a time already past waits for tomorrow");
        set(serde_json::json!({"dailyAt": "23:55"})).unwrap();
        assert_eq!(cfg().last_daily, "", "a later time runs today");
    }
    let s = cur();
    assert_eq!((s.workers(), s.cover_px()), (4, 500));
}

#[test]
fn name_patterns() {
    let _g = setup();
    let i = NameInfo {
        title: "Song Name".into(),
        artist: "Artist, Guest".into(),
        album: "Album Name".into(),
        year: "2024-05-01".into(),
        genre: "Pop".into(),
        track_no: 3,
        disc_no: 1,
        pos: 7,
        total: 24,
        playlist: "Mix".into(),
        ..Default::default()
    };
    for (t, w) in [
        ("t", "Song Name"),
        ("ar - t", "Artist, Guest - Song Name"),
        ("fa - t", "Artist - Song Name"),
        ("n t", "07 Song Name"),
        ("a - tn - t", "Album Name - 03 - Song Name"),
        ("d-tn t", "1-03 Song Name"),
        ("t (y)", "Song Name (2024)"),
        ("p n - t", "Mix 07 - Song Name"),
        ("aa - t", "Artist - Song Name"),
        ("'a' t g", "a Song Name Pop"),
        ("t by ar", "Song Name by Artist, Guest"),
        ("t [a] {x}", "Song Name [Album Name] {x}"),
        ("ta", "ta"),
    ] {
        assert_eq!(expand_name(t, &i), w, "{t:?}");
    }
    let empty = NameInfo { title: "Song Name".into(), ..Default::default() };
    for t in ["ar - t", "t (y)", "a - tn - t", "t - a - ar", "[g] t", "n. t"] {
        assert_eq!(expand_name(t, &empty), "Song Name", "empty {t:?}");
    }
    for bad in ["hello", "'t'", "  -  "] {
        assert!(check_template(bad).is_err(), "accepted {bad:?}");
    }
    for ok in ["", "artist", "number", "ar - t"] {
        assert!(check_template(ok).is_ok(), "rejected {ok:?}");
    }
    // 3-digit numbers for long playlists
    let big = NameInfo { title: "X".into(), pos: 7, total: 120, ..Default::default() };
    assert_eq!(expand_name("n t", &big), "007 X");
}

/// Renaming styles on files of a playlist, and quick pattern changes from
/// several places at once (that lost files in 1.2).
#[test]
fn naming_styles_and_concurrent_renames() {
    let _g = setup();
    let dir = tmpdir("styles");
    let mut man = Manifest::default();
    for (id, f, t, a) in [("a", "One.mp3", "One", "Ann, Bob"), ("b", "Two.mp3", "Two", "Cid"), ("c", "Three.mp3", "Three", "Dee")] {
        std::fs::write(dir.join(f), f).unwrap();
        man.tracks.insert(id.into(), MEntry { file: f.into(), title: t.into(), artist: a.into(), ..Default::default() });
    }
    man.order = vec!["c".into(), "a".into(), "b".into()];
    save_manifest(&dir, &mut man);
    cfg().playlists = vec![Playlist {
        id: "x".into(),
        root: dir.parent().unwrap().to_string_lossy().into_owned(),
        dir: dir.file_name().unwrap().to_string_lossy().into_owned(),
        ..Default::default()
    }];
    let check = |naming: &str, want: &[(&str, &str)]| {
        cfg().settings().naming = naming.into();
        rename_all();
        let m = load_manifest(&dir);
        for (id, f) in want {
            assert_eq!(&m.tracks[*id].file, f, "{naming}: {id}");
            assert!(!std::fs::read(dir.join(f)).unwrap().is_empty(), "{naming}: {f} missing");
        }
    };
    check("number", &[("c", "01 Three.mp3"), ("a", "02 One.mp3"), ("b", "03 Two.mp3")]);
    check("artist", &[("a", "Ann, Bob - One.mp3"), ("b", "Cid - Two.mp3")]);
    check("", &[("a", "One.mp3"), ("b", "Two.mp3"), ("c", "Three.mp3")]);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 3);
    check("tn. t (y)", &[("a", "One.mp3")]); // nothing known: tidied up to the title

    // 40 songs, 30 pattern changes at once
    let dir = tmpdir("concurrent");
    let mut man = Manifest::default();
    for i in 0..40 {
        let f = format!("Song {i}.mp3");
        std::fs::write(dir.join(&f), &f).unwrap();
        man.tracks.insert(format!("id{i}"), MEntry { file: f, title: format!("Song {i}"), artist: format!("Artist {}", i % 7), album: "Album".into(), ..Default::default() });
        man.order.push(format!("id{i}"));
    }
    save_manifest(&dir, &mut man);
    cfg().playlists = vec![Playlist {
        id: "y".into(),
        name: "List".into(),
        root: dir.parent().unwrap().to_string_lossy().into_owned(),
        dir: dir.file_name().unwrap().to_string_lossy().into_owned(),
        ..Default::default()
    }];
    let pats = ["ar - t", "n t", "a - tn t", "t", "n ar - t", "p n t"];
    let hs: Vec<_> = (0..30)
        .map(|i| {
            std::thread::spawn(move || {
                cfg().settings().naming = pats[i % pats.len()].into();
                rename_all();
            })
        })
        .collect();
    for h in hs {
        h.join().unwrap();
    }
    cfg().settings().naming = "n ar - t".into();
    rename_all();
    let m = load_manifest(&dir);
    for (id, e) in &m.tracks {
        assert!(dir.join(&e.file).exists(), "{id}: {} missing", e.file);
    }
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 40);
    assert_eq!(m.tracks["id3"].file, "04 Artist 3 - Song 3.mp3");
}

#[test]
fn id3_reading() {
    let _g = setup();
    let dir = tmpdir("id3");
    // a minimal ID3v2.3 tag: TALB (Latin-1) and TYER
    let frame = |id: &str, text: &str| {
        let mut f = id.as_bytes().to_vec();
        f.extend(((text.len() + 1) as u32).to_be_bytes());
        f.extend([0, 0, 0]);
        f.extend(text.as_bytes());
        f
    };
    let mut body = frame("TALB", "Album X");
    body.extend(frame("TYER", "1999"));
    body.extend(frame("TRCK", "4/12"));
    let n = body.len();
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend([(n >> 21 & 0x7f) as u8, (n >> 14 & 0x7f) as u8, (n >> 7 & 0x7f) as u8, (n & 0x7f) as u8]);
    tag.extend(body);
    let p = dir.join("x.mp3");
    std::fs::write(&p, &tag).unwrap();
    let mut e = MEntry::default();
    fill_from_tags(&mut e, Path::new(&p));
    assert_eq!((e.album.as_str(), e.year.as_str(), e.track_no, e.tagged), ("Album X", "1999", 4, true));
}

#[test]
fn config_keeps_go_format() {
    let _g = setup();
    // a config written by the Go version
    let go = r#"{"playlists":[{"id":"dmrsaih05lt8","url":"https://music.apple.com/at/playlist/x/pl.u-1","service":"apple","name":"Top Songs","cover":"","root":"/home/me/Music","dir":"Top Songs","total":77,"synced":77,"added":0,"removed":0,"checked":"2026-11-11T18:04:53.971876943+01:00","lastSync":"0001-01-01T00:00:00Z","error":"","warning":"","failed":null,"pending":null,"gone":null,"state":"","phase":"","speed":0,"eta":0,"finishAt":0,"done":9,"todo":9,"progress":""}],"lastRoot":"/home/me/Music","ytdlpUpdated":"0001-01-01T00:00:00Z","ytdlpVersion":"","settings":{"theme":"","everyMin":0,"dailyAt":"","wifiOnly":false,"autoSync":false,"quality":"","clean":false,"coverPx":0,"workers":0,"naming":"","keepRemoved":false,"background":false,"startAtLogin":false,"quiet":false},"lastAuto":"2026-11-11T18:00:00+01:00"}"#;
    let c: Config = serde_json::from_str(go).unwrap();
    assert_eq!(c.playlists[0].name, "Top Songs");
    assert!(!c.playlists[0].checked.is_zero());
    assert!(c.playlists[0].last_sync.is_zero());
    assert_eq!(c.settings.as_ref().unwrap().every_min, 0);
    let back = serde_json::to_string(&c).unwrap();
    assert!(back.contains(r#""lastSync":"0001-01-01T00:00:00Z""#));
    let again: Config = serde_json::from_str(&back).unwrap();
    assert_eq!(again.playlists[0].checked, c.playlists[0].checked);
    // the manifest path is the same as the Go version's (sha256 of the folder)
    let p = manifest_path(Path::new("/home/me/Music/Top Songs"));
    assert_eq!(p.file_name().unwrap(), "86b070aa3100049f.json");
}

/// The page's scripts must at least parse (skipped without node).
#[test]
fn ui_scripts_parse() {
    let Some(node) = crate::platform::look_path("node") else { return };
    let html = include_str!("../ui.html");
    let mut rest = html;
    let mut n = 0;
    while let Some(i) = rest.find("<script>") {
        let after = &rest[i + 8..];
        let end = after.find("</script>").expect("script not closed");
        let p = std::env::temp_dir().join(format!("mp3mkr-ui-{}-{n}.js", std::process::id()));
        std::fs::write(&p, &after[..end]).unwrap();
        let out = std::process::Command::new(&node).arg("--check").arg(&p).output().unwrap();
        let _ = std::fs::remove_file(&p);
        assert!(out.status.success(), "script {n}: {}", String::from_utf8_lossy(&out.stderr));
        rest = &after[end..];
        n += 1;
    }
    assert!(n >= 1);
}

#[test]
fn loud_songs_are_turned_down() {
    use crate::sync::turn_down;
    assert_eq!(turn_down(2.0), 3.5);
    assert_eq!(turn_down(-1.5), 0.0);
    assert_eq!(turn_down(-20.0), 0.0); // quiet songs stay as they are
    assert_eq!(turn_down(f64::NEG_INFINITY), 0.0); // silence
}
