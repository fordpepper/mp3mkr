package main

import (
	"os"
	"path/filepath"
	"strings"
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
	if got := fileBase("X", "", 7, 120); got != "X" {
		t.Errorf("title style: %q", got)
	}
	cfg.Settings.Naming = "number"
	if got := fileBase("X", "", 7, 120); got != "007 X" {
		t.Errorf("3-digit numbering: %q", got)
	}
}

func TestQualityAndCoverArgs(t *testing.T) {
	cfg = Config{Settings: defaultSettings()}
	for _, bad := range []map[string]any{{"quality": "999"}, {"coverPx": 123}, {"workers": 9}, {"naming": "x"}} {
		if _, err := apiSettings(bad); err == nil {
			t.Errorf("accepted %v", bad)
		}
	}
	if s := cur(); s.workers() != 4 || s.coverPx() != 500 {
		t.Errorf("defaults: workers %d cover %d", s.workers(), s.coverPx())
	}
}
