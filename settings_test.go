package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestSettingsValidationAndAutostart(t *testing.T) {
	tmp := t.TempDir()
	cfgPath = filepath.Join(tmp, "config.json")
	t.Setenv("XDG_CONFIG_HOME", tmp)
	t.Setenv("XDG_DATA_HOME", tmp)
	cfg = Config{}
	if s := settings(); s.EveryMin != 10 || s.Background {
		t.Fatalf("defaults: %+v", s)
	}
	for _, bad := range []map[string]any{{"dailyAt": "7:30"}, {"dailyAt": "24:00"}, {"everyMin": -1}, {"everyMin": 99999}} {
		if _, err := apiSettings(bad); err == nil {
			t.Errorf("accepted %v", bad)
		}
	}
	if _, err := apiSettings(map[string]any{"theme": "dark", "dailyAt": "07:30", "wifiOnly": true, "background": true, "startAtLogin": true}); err != nil {
		t.Fatal(err)
	}
	s := *settings()
	if s.Theme != "dark" || s.DailyAt != "07:30" || !s.WifiOnly || !s.Background || s.EveryMin != 10 {
		t.Errorf("not saved: %+v", s)
	}
	desk := filepath.Join(tmp, "autostart", "mp3mkr.desktop")
	b, err := os.ReadFile(desk)
	if err != nil || !strings.Contains(string(b), "-background") {
		t.Errorf("autostart entry: %v %s", err, b)
	}
	apiSettings(map[string]any{"startAtLogin": false, "theme": "purple"})
	if _, err := os.Stat(desk); err == nil {
		t.Error("autostart entry not removed")
	}
	if settings().Theme != "" {
		t.Error("unknown theme kept")
	}
	// a daily time already past today starts tomorrow; a later one runs today
	now := time.Now()
	if now.Hour() > 0 && now.Hour() < 23 {
		apiSettings(map[string]any{"dailyAt": "00:00"})
		if cfg.LastDaily != now.Format("2006-01-02") {
			t.Errorf("past time should wait for tomorrow, lastDaily=%q", cfg.LastDaily)
		}
		apiSettings(map[string]any{"dailyAt": "23:55"})
		if cfg.LastDaily != "" {
			t.Errorf("later time should run today, lastDaily=%q", cfg.LastDaily)
		}
	}
	if ok, _ := onWifi(); !ok {
		t.Log("this machine is not on Wi-Fi/cable according to nmcli")
	}
}

func TestNamingStyles(t *testing.T) {
	cfg = Config{Settings: defaultSettings()}
	manDir = t.TempDir()
	dir := t.TempDir()
	for _, f := range []string{"One.mp3", "Two.mp3", "Three.mp3"} {
		os.WriteFile(filepath.Join(dir, f), []byte(f), 0o644)
	}
	man := &Manifest{Tracks: map[string]MEntry{
		"a": {File: "One.mp3", Title: "One", Artist: "Ann, Bob"},
		"b": {File: "Two.mp3", Title: "Two", Artist: "Cid"},
		"c": {File: "Three.mp3", Title: "Three", Artist: "Dee"},
	}, Order: []string{"c", "a", "b"}}
	saveManifest(dir, man)
	cfg.Playlists = []*Playlist{{ID: "x", Root: filepath.Dir(dir), Dir: filepath.Base(dir)}}

	check := func(naming string, want map[string]string) {
		t.Helper()
		cfg.Settings.Naming = naming
		renameAll()
		m := loadManifest(dir)
		for id, f := range want {
			if m.Tracks[id].File != f {
				t.Errorf("%s: %s -> %q, want %q", naming, id, m.Tracks[id].File, f)
			}
			if b, _ := os.ReadFile(filepath.Join(dir, f)); len(b) == 0 {
				t.Errorf("%s: %s missing on disk", naming, f)
			}
		}
	}
	check("number", map[string]string{"c": "01 Three.mp3", "a": "02 One.mp3", "b": "03 Two.mp3"})
	check("artist", map[string]string{"a": "Ann, Bob - One.mp3", "b": "Cid - Two.mp3"})
	check("", map[string]string{"a": "One.mp3", "b": "Two.mp3", "c": "Three.mp3"})
	ents, _ := os.ReadDir(dir)
	if len(ents) != 3 {
		t.Errorf("expected 3 files after renames, got %d", len(ents))
	}
	if got := fileBase(nameInfo{Title: "X", Pos: 7, Total: 120}); got != "X" {
		t.Errorf("title style: %q", got)
	}
	cfg.Settings.Naming = "number"
	if got := fileBase(nameInfo{Title: "X", Pos: 7, Total: 120}); got != "007 X" {
		t.Errorf("3-digit numbering: %q", got)
	}
	check("tn. t (y)", map[string]string{"a": "One.mp3"}) // nothing known: tidied up to the title
}

func TestNamePatterns(t *testing.T) {
	in := nameInfo{Title: "Song Name", Artist: "Artist, Guest", Album: "Album Name", Year: "2024-05-01",
		Genre: "Pop", TrackNo: 3, DiscNo: 1, Pos: 7, Total: 24, Playlist: "Mix"}
	for tpl, want := range map[string]string{
		"t":          "Song Name",
		"ar - t":     "Artist, Guest - Song Name",
		"fa - t":     "Artist - Song Name",
		"n t":        "07 Song Name",
		"a - tn - t": "Album Name - 03 - Song Name",
		"d-tn t":     "1-03 Song Name",
		"t (y)":      "Song Name (2024)",
		"p n - t":    "Mix 07 - Song Name",
		"aa - t":     "Artist - Song Name",
		"'a' t g":    "a Song Name Pop",
		"t by ar":    "Song Name by Artist, Guest",
		"t [a] {x}":  "Song Name [Album Name] {x}",
		"ta":         "ta", // not a code
	} {
		if got := expandName(tpl, in); got != want {
			t.Errorf("%q: got %q, want %q", tpl, got, want)
		}
	}
	empty := nameInfo{Title: "Song Name"}
	for tpl, want := range map[string]string{"ar - t": "Song Name", "t (y)": "Song Name", "a - tn - t": "Song Name",
		"t - a - ar": "Song Name", "[g] t": "Song Name", "n. t": "Song Name"} {
		if got := expandName(tpl, empty); got != want {
			t.Errorf("empty %q: got %q, want %q", tpl, got, want)
		}
	}
	for _, bad := range []string{"hello", "'t'", "  -  "} {
		if checkTemplate(bad) == nil {
			t.Errorf("accepted %q", bad)
		}
	}
	for _, ok := range []string{"", "artist", "number", "ar - t"} {
		if err := checkTemplate(ok); err != nil {
			t.Errorf("rejected %q: %v", ok, err)
		}
	}
}

func TestQualityAndCoverArgs(t *testing.T) {
	cfg = Config{Settings: defaultSettings()}
	for _, bad := range []map[string]any{{"quality": "999"}, {"coverPx": 123}, {"workers": 9}, {"naming": "xyz"}} {
		if _, err := apiSettings(bad); err == nil {
			t.Errorf("accepted %v", bad)
		}
	}
	if s := cur(); s.workers() != 4 || s.coverPx() != 500 {
		t.Errorf("defaults: workers %d cover %d", s.workers(), s.coverPx())
	}
}

// Changing the pattern quickly (while typing) must never lose track of files.
func TestRenameAllConcurrent(t *testing.T) {
	cfg = Config{Settings: defaultSettings()}
	manDir = t.TempDir()
	dir := t.TempDir()
	man := &Manifest{Tracks: map[string]MEntry{}}
	for i := 0; i < 40; i++ {
		id := fmt.Sprint("id", i)
		f := fmt.Sprintf("Song %d.mp3", i)
		os.WriteFile(filepath.Join(dir, f), []byte(f), 0o644)
		man.Tracks[id] = MEntry{File: f, Title: fmt.Sprintf("Song %d", i), Artist: fmt.Sprint("Artist ", i%7), Album: "Album"}
		man.Order = append(man.Order, id)
	}
	saveManifest(dir, man)
	cfg.Playlists = []*Playlist{{ID: "x", Name: "List", Root: filepath.Dir(dir), Dir: filepath.Base(dir)}}
	pats := []string{"ar - t", "n t", "a - tn t", "t", "n ar - t", "p n t"}
	var wg sync.WaitGroup
	for i := 0; i < 30; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			mu.Lock()
			cfg.Settings.Naming = pats[i%len(pats)]
			mu.Unlock()
			renameAll()
		}(i)
	}
	wg.Wait()
	mu.Lock()
	cfg.Settings.Naming = "n ar - t"
	mu.Unlock()
	renameAll()
	m := loadManifest(dir)
	for id, e := range m.Tracks {
		if _, err := os.Stat(filepath.Join(dir, e.File)); err != nil {
			t.Errorf("%s: %q missing", id, e.File)
		}
	}
	if ents, _ := os.ReadDir(dir); len(ents) != 40 {
		t.Errorf("want 40 files, got %d", len(ents))
	}
	if e := m.Tracks["id3"]; e.File != "04 Artist 3 - Song 3.mp3" {
		t.Errorf("final name %q", e.File)
	}
}
