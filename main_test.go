package main

import (
	"archive/zip"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestSanitize(t *testing.T) {
	cases := map[string]string{
		`AC/DC: "Back" in <Black>?. `: "AC-DC- Back in Black",
		"CON":                         "_CON",
		"  many    spaces  ":          "many spaces",
		"tab\there":                   "tabhere",
		"Beyoncé – Halo":              "Beyoncé – Halo",
		"trailing...":                 "trailing",
	}
	for in, want := range cases {
		if got := sanitize(in); got != want {
			t.Errorf("sanitize(%q) = %q, want %q", in, got, want)
		}
	}
	long := strings.Repeat("ä", 300)
	if got := sanitize(long); len(got) > 120 || !strings.HasPrefix(long, got) {
		t.Errorf("long name not cut safely: %d bytes", len(got))
	}
}

func TestUniqueName(t *testing.T) {
	used := map[string]bool{"a - b.mp3": true, "a - b (2).mp3": true}
	if got := uniqueName("A - B", used); got != "A - B (3).mp3" {
		t.Errorf("got %q", got)
	}
	if got := uniqueName("", map[string]bool{}); got != "Unknown.mp3" {
		t.Errorf("got %q", got)
	}
}

func TestTitleHelpers(t *testing.T) {
	if got := coreTitle("Umbrella (feat. JAY-Z)"); got != "Umbrella" {
		t.Errorf("coreTitle = %q", got)
	}
	if got := coreTitle("The Sign - 2015 Remastered Version"); got != "The Sign" {
		t.Errorf("coreTitle remaster = %q", got)
	}
	if got := firstArtist("Kygo & Selena Gomez"); got != "Kygo" {
		t.Errorf("firstArtist = %q", got)
	}
	if similarity("HUMBLE.", "humble") != 1 {
		t.Error("punctuation/case should not matter")
	}
	if s := similarity("Lose Yourself", "Lose Control"); s >= 0.5 {
		t.Errorf("different songs too similar: %v", s)
	}
	if got := cleanVideoTitle("Umbrella (Official Music Video)"); got != "Umbrella" {
		t.Errorf("cleanVideoTitle = %q", got)
	}
	if !containsWord("song (radio edit)", "radio edit") || containsWord("cleaner", "clean") {
		t.Error("containsWord word boundaries wrong")
	}
	if parseDur("3:45") != 225 || parseDur("1:02:03") != 3723 || parseDur("abc") != 0 {
		t.Error("parseDur wrong")
	}
}

func TestScorePrefersExplicitOriginal(t *testing.T) {
	tr := &Track{Title: "HUMBLE.", Artist: "Kendrick Lamar", DurMs: 177000, Explicit: true}
	explicit := ytResult{ID: "a", Title: "HUMBLE.", Artist: "Kendrick Lamar", Dur: 177, Explicit: true}
	clean := ytResult{ID: "b", Title: "HUMBLE. (Clean)", Artist: "Kendrick Lamar", Dur: 177}
	cleanNoLabel := ytResult{ID: "c", Title: "HUMBLE.", Artist: "Kendrick Lamar", Dur: 177}
	remix := ytResult{ID: "d", Title: "HUMBLE. (Remix)", Artist: "Kendrick Lamar", Dur: 180, Explicit: true}
	cover := ytResult{ID: "e", Title: "HUMBLE.", Artist: "Some Karaoke Band", Dur: 177}
	best := scoreResult(tr, explicit)
	for _, r := range []ytResult{clean, cleanNoLabel, remix, cover} {
		if s := scoreResult(tr, r); s >= best {
			t.Errorf("%q by %q scored %.2f >= explicit original %.2f", r.Title, r.Artist, s, best)
		}
	}
	// a song that has no explicit version still matches fine
	plain := &Track{Title: "Choosin' Texas", Artist: "Ella Langley", DurMs: 232000}
	if s := scoreResult(plain, ytResult{Title: "Choosin' Texas", Artist: "Ella Langley", Dur: 232}); s < 3.5 {
		t.Errorf("good match scored only %.2f", s)
	}
	// wrong length should lose
	if s := scoreResult(plain, ytResult{Title: "Choosin' Texas", Artist: "Ella Langley", Dur: 400}); s >= 3.5 {
		t.Errorf("wrong-length match scored %.2f", s)
	}
}

func TestDetectService(t *testing.T) {
	cases := map[string]string{
		"https://music.apple.com/us/playlist/x/pl.123": "apple",
		"https://open.spotify.com/playlist/37i9?si=1":  "spotify",
		"https://music.youtube.com/playlist?list=PL1":  "youtube",
		"https://www.youtube.com/playlist?list=PL1":    "youtube",
		"https://youtu.be/abc":                         "youtube",
		"https://example.com/playlist":                 "",
		"not a url":                                    "",
	}
	for in, want := range cases {
		if got := detectService(in); got != want {
			t.Errorf("detectService(%q) = %q, want %q", in, got, want)
		}
	}
}

func TestAppleHelpers(t *testing.T) {
	if got := amArt("https://x/{w}x{h}bb.{f}"); got != "https://x/1000x1000bb.jpg" {
		t.Errorf("amArt = %q", got)
	}
	if appleStorefront("https://music.apple.com/de/playlist/x/pl.1") != "de" {
		t.Error("storefront")
	}
	if m := reSongs.FindStringSubmatch("1,250 songs, 3 hours"); m == nil || m[1] != "1,250" {
		t.Errorf("song count parse: %v", m)
	}
}

func TestDiffAndM3U(t *testing.T) {
	dir := t.TempDir()
	os.WriteFile(filepath.Join(dir, "A - One.mp3"), make([]byte, 20<<10), 0o644)
	os.WriteFile(filepath.Join(dir, "A - Cut.mp3"), []byte("x"), 0o644) // a download cut off
	// "Two" is in the manifest but its file was deleted by the user
	man := &Manifest{Tracks: map[string]MEntry{
		"1":   {File: "A - One.mp3", Title: "One", Artist: "A", Dur: 100},
		"2":   {File: "A - Two.mp3", Title: "Two", Artist: "A", Dur: 120},
		"4":   {File: "A - Cut.mp3", Title: "Cut", Artist: "A", Dur: 120},
		"old": {File: "B - Old.mp3", Title: "Old", Artist: "B"},
	}}
	tracks := []Track{{ID: "2"}, {ID: "1"}, {ID: "3"}, {ID: "4"}}
	added, removed := diff(dir, tracks, man)
	ids := []string{}
	for _, a := range added {
		ids = append(ids, a.ID)
	}
	if strings.Join(ids, ",") != "2,3,4" {
		t.Errorf("added = %v, want 2,3,4", ids)
	}
	if len(removed) != 1 || removed[0] != "old" {
		t.Errorf("removed = %v", removed)
	}
}

func TestRenameToTitlesAndManifestOutsideFolder(t *testing.T) {
	dir := t.TempDir()
	manDir = t.TempDir()
	for _, f := range []string{"A - One.mp3", "B - One.mp3", "C - Two.mp3", "Two.mp3", "notes.txt"} {
		os.WriteFile(filepath.Join(dir, f), []byte(f), 0o644)
	}
	// old versions kept the manifest in the folder
	os.WriteFile(filepath.Join(dir, ".mp3mkr.json"), []byte(`{"tracks":{
		"1":{"file":"A - One.mp3","title":"One","artist":"A"},
		"2":{"file":"B - One.mp3","title":"One","artist":"B"},
		"3":{"file":"C - Two.mp3","title":"Two","artist":"C"}}}`), 0o644)
	man := loadManifest(dir)
	if len(man.Tracks) != 3 {
		t.Fatalf("old manifest not read: %v", man.Tracks)
	}
	used := renameToTitles(dir, []Track{{ID: "2"}, {ID: "1"}, {ID: "3"}}, man, nil, "")
	saveManifest(dir, man)
	want := map[string]string{"2": "One.mp3", "1": "One (2).mp3", "3": "Two (2).mp3"} // "Two.mp3" is not ours
	for id, f := range want {
		if man.Tracks[id].File != f {
			t.Errorf("track %s -> %q, want %q", id, man.Tracks[id].File, f)
		}
	}
	if b, _ := os.ReadFile(filepath.Join(dir, "One.mp3")); string(b) != "B - One.mp3" {
		t.Errorf("One.mp3 holds %q", b)
	}
	if b, _ := os.ReadFile(filepath.Join(dir, "Two.mp3")); string(b) != "Two.mp3" {
		t.Error("a file mp3mkr did not make was overwritten")
	}
	if !used["one.mp3"] || !used["notes.txt"] {
		t.Errorf("used set incomplete: %v", used)
	}
	ents, _ := os.ReadDir(dir)
	for _, e := range ents {
		if !strings.HasSuffix(e.Name(), ".mp3") && e.Name() != "notes.txt" {
			t.Errorf("unexpected file left in music folder: %s", e.Name())
		}
	}
	if m2 := loadManifest(dir); m2.Tracks["2"].File != "One.mp3" {
		t.Error("manifest not saved in config folder")
	}
}

func TestUnzipRejectsPathEscape(t *testing.T) {
	dir := t.TempDir()
	zp := filepath.Join(dir, "evil.zip")
	f, _ := os.Create(zp)
	w := zip.NewWriter(f)
	fw, _ := w.Create("../escaped.txt")
	fw.Write([]byte("nope"))
	w.Close()
	f.Close()
	if err := unzipAll(zp, filepath.Join(dir, "out")); err == nil {
		t.Error("expected error for ../ path")
	}
	if _, err := os.Stat(filepath.Join(dir, "escaped.txt")); err == nil {
		t.Error("file escaped the target folder")
	}
}

func TestGuard(t *testing.T) {
	h := guard(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { w.WriteHeader(200) }), 47823)
	try := func(host, origin, ctype string) int {
		r := httptest.NewRequest("POST", "http://"+host+"/api/sync", strings.NewReader("{}"))
		r.Host = host
		if origin != "" {
			r.Header.Set("Origin", origin)
		}
		r.Header.Set("Content-Type", ctype)
		rec := httptest.NewRecorder()
		h.ServeHTTP(rec, r)
		return rec.Code
	}
	if c := try("127.0.0.1:47823", "http://127.0.0.1:47823", "application/json"); c != 200 {
		t.Errorf("own page blocked: %d", c)
	}
	if c := try("evil.com", "", "application/json"); c != 403 {
		t.Errorf("DNS rebinding not blocked: %d", c)
	}
	if c := try("127.0.0.1:47823", "http://evil.com", "application/json"); c != 403 {
		t.Errorf("foreign origin not blocked: %d", c)
	}
	if c := try("127.0.0.1:47823", "", "text/plain"); c != 400 {
		t.Errorf("form post not blocked: %d", c)
	}
}

func TestFileArtist(t *testing.T) {
	cases := []struct{ artist, title, want string }{
		{"ANOTR, 54 Ultra", "Talk To You (ft. 54 Ultra)", "ANOTR"},
		{"Rihanna, JAY-Z", "Umbrella (feat. JAY-Z)", "Rihanna"},
		{"Kygo & Selena Gomez", "It Ain't Me", "Kygo & Selena Gomez"},
		{"Simon & Garfunkel", "The Boxer", "Simon & Garfunkel"},
	}
	for _, c := range cases {
		if got := fileArtist(&Track{Artist: c.artist, Title: c.title}); got != c.want {
			t.Errorf("fileArtist(%q, %q) = %q, want %q", c.artist, c.title, got, c.want)
		}
	}
}

func TestYouTubeTitleCleanup(t *testing.T) {
	a, ti, ok := cutDash("Queen – Bohemian Rhapsody (Official Video Remastered)")
	if !ok || a != "Queen" || cleanVideoTitle(ti) != "Bohemian Rhapsody" {
		t.Errorf("got %q / %q", a, cleanVideoTitle(ti))
	}
	for in, want := range map[string]string{
		"Umbrella (Official Music Video)": "Umbrella",
		"Song [Official Lyric Video]":     "Song",
		"Song (Lyrics)":                   "Song",
		"Song (Visualizer)":               "Song",
		"Song (Live at Wembley)":          "Song (Live at Wembley)",
		"Song (feat. X)":                  "Song (feat. X)",
	} {
		if got := cleanVideoTitle(in); got != want {
			t.Errorf("cleanVideoTitle(%q) = %q, want %q", in, got, want)
		}
	}
	if got := stripParens("Umbrella (Orange Version) [HD]"); got != "Umbrella" {
		t.Errorf("stripParens = %q", got)
	}
}
