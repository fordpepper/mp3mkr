package main

// Settings from the ⋯ menu: theme, running in the background and automatic
// checks (every N minutes, at a time of day, only on Wi-Fi).

import (
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"runtime"
	"strings"
	"time"
)

type Settings struct {
	Theme string `json:"theme"` // "", "light" or "dark" ("" follows the system)

	// schedule
	EveryMin int    `json:"everyMin"` // check every N minutes (0 = off)
	DailyAt  string `json:"dailyAt"`  // also check at this time of day, "HH:MM" ("" = off)
	WifiOnly bool   `json:"wifiOnly"` // automatic checks only on Wi-Fi / cable
	AutoSync bool   `json:"autoSync"` // sync right away when an automatic check finds changes

	// downloads (zero values are the defaults, so older configs keep working)
	Quality string `json:"quality"` // "" (= V0, best), "320", "192", "128"
	Clean   bool   `json:"clean"`   // prefer clean versions over explicit ones
	CoverPx int    `json:"coverPx"` // 0 (= 500), 600, 1000
	Workers int    `json:"workers"` // songs downloaded at once, 0 (= 4)

	// files
	Naming      string `json:"naming"`      // "" (Title), "artist" (Artist - Title), "number" (01 Title)
	KeepRemoved bool   `json:"keepRemoved"` // leave songs on disk when they leave the playlist

	// app
	Background   bool `json:"background"`   // keep running when the window closes
	StartAtLogin bool `json:"startAtLogin"` // start quietly when you log in / the phone starts
	Quiet        bool `json:"quiet"`        // no notifications
}

func defaultSettings() *Settings {
	return &Settings{EveryMin: 10, Background: isAndroid()}
}

var (
	reHHMM   = regexp.MustCompile(`^([01]\d|2[0-3]):[0-5]\d$`)
	lastAuto time.Time // last automatic check (any reason)
	lastWifi = true    // last Wi-Fi answer, to log a change only once
)

// settings must be called with mu held.
func settings() *Settings {
	if cfg.Settings == nil {
		cfg.Settings = defaultSettings()
	}
	return cfg.Settings
}

// cur returns a copy of the settings (takes mu).
func cur() Settings {
	mu.Lock()
	defer mu.Unlock()
	return *settings()
}

func (s Settings) workers() int {
	if s.Workers < 1 {
		return 4
	}
	return s.Workers
}

func (s Settings) coverPx() int {
	if s.CoverPx < 100 {
		return 500
	}
	return s.CoverPx
}

func apiSettings(b map[string]any) (any, error) {
	raw, _ := json.Marshal(b)
	old := cur()
	s := old
	if err := json.Unmarshal(raw, &s); err != nil {
		return nil, err
	}
	if s.Theme != "light" && s.Theme != "dark" {
		s.Theme = ""
	}
	if s.EveryMin < 0 || s.EveryMin > 24*60 {
		return nil, errors.New("pick between 1 and 1440 minutes")
	}
	if s.DailyAt != "" && !reHHMM.MatchString(s.DailyAt) {
		return nil, errors.New("time of day must look like 07:30")
	}
	switch s.Quality {
	case "", "320", "192", "128":
	default:
		return nil, errors.New("unknown quality")
	}
	switch s.CoverPx {
	case 0, 500, 600, 1000:
	default:
		return nil, errors.New("unknown cover size")
	}
	if s.Workers < 0 || s.Workers > 8 {
		return nil, errors.New("pick 1 to 8 downloads at once")
	}
	switch s.Naming {
	case "", "artist", "number":
	default:
		return nil, errors.New("unknown file name style")
	}
	if s.StartAtLogin != old.StartAtLogin {
		if err := setAutostart(s.StartAtLogin); err != nil {
			logf("could not change start at login: %v", err)
			s.StartAtLogin = false
			defer hub.send("toast", "Could not turn on start at login here")
		}
	}
	mu.Lock()
	*cfg.Settings = s
	if s.DailyAt != old.DailyAt {
		cfg.LastDaily = "" // a new time today still counts
		if s.DailyAt != "" && time.Now().Format("15:04") >= s.DailyAt {
			cfg.LastDaily = time.Now().Format("2006-01-02") // already past: start tomorrow
		}
	}
	saveConfig()
	mu.Unlock()
	if s.Naming != old.Naming {
		go renameAll()
	}
	pushState()
	return nil, nil
}

// ---------------------------------------------------------------- scheduler

// scheduler runs the automatic checks, also while no window is open.
func scheduler() {
	lastAuto = time.Now() // the page checks on open; count that as the first
	for {
		select {
		case <-quit:
			return
		case <-time.After(20 * time.Second):
		}
		mu.Lock()
		s := *settings()
		today := time.Now().Format("2006-01-02")
		daily := s.DailyAt != "" && cfg.LastDaily != today && time.Now().Format("15:04") >= s.DailyAt
		every := s.EveryMin > 0 && time.Since(lastAuto) >= time.Duration(s.EveryMin)*time.Minute
		mu.Unlock()
		if !daily && !every {
			continue
		}
		if s.WifiOnly {
			ok, how := onWifi()
			if ok != lastWifi {
				if ok {
					logf("back on %s, automatic checks resume", how)
				} else {
					logf("not on Wi-Fi, skipping automatic checks until it is")
				}
				lastWifi = ok
			}
			if !ok {
				continue // try again on the next tick, so it runs as soon as Wi-Fi is back
			}
		}
		lastAuto = time.Now()
		if daily {
			mu.Lock()
			cfg.LastDaily = today
			saveConfig()
			mu.Unlock()
		}
		autoCheck(s.AutoSync)
	}
}

// autoCheck checks every idle playlist, then syncs or notifies.
func autoCheck(autoSync bool) {
	mu.Lock()
	var list []*Playlist
	for _, p := range cfg.Playlists {
		if p.State == "" {
			list = append(list, p)
		}
	}
	mu.Unlock()
	var changed []*Playlist
	for _, p := range list {
		checkPlaylist(p)
		mu.Lock()
		if p.State == "" && p.Error == "" && p.Added+p.Removed > 0 {
			changed = append(changed, p)
		}
		mu.Unlock()
	}
	if len(changed) == 0 {
		return
	}
	if !autoSync {
		var parts []string
		for _, p := range changed {
			parts = append(parts, fmt.Sprintf("%s: %s", p.Name, changeText(p.Added, p.Removed)))
		}
		if !windowOpen() {
			notify("Playlists changed", strings.Join(parts, "\n"))
		}
		return
	}
	for _, p := range changed {
		mu.Lock()
		add, rm, name := p.Added, p.Removed, p.Name
		busy := p.State != ""
		if !busy {
			p.State = "syncing" // claim it, like the Sync button does
		}
		mu.Unlock()
		if busy {
			continue
		}
		logf("automatic sync of %s (%s)", name, changeText(add, rm))
		syncPlaylist(p)
		mu.Lock()
		failed := len(p.Failed)
		mu.Unlock()
		if !windowOpen() {
			msg := name + " is up to date (" + changeText(add, rm) + ")"
			if failed > 0 {
				msg = fmt.Sprintf("%s synced, %d song(s) failed", name, failed)
			}
			notify("Synced", msg)
		}
	}
}

func changeText(add, rm int) string {
	var s []string
	if add > 0 {
		s = append(s, fmt.Sprintf("%d new", add))
	}
	if rm > 0 {
		s = append(s, fmt.Sprintf("%d removed", rm))
	}
	return strings.Join(s, ", ")
}

func windowOpen() bool {
	hub.mu.Lock()
	defer hub.mu.Unlock()
	return len(hub.subs) > 0
}

// ---------------------------------------------------------------- Wi-Fi

// onWifi reports whether we are on Wi-Fi or cable rather than mobile data.
// When it cannot tell, it says yes (checks are small; downloads are not
// started without the user's say unless auto-sync is on).
func onWifi() (bool, string) {
	if appMode() {
		return appOnWifi()
	}
	switch runtime.GOOS {
	case "android":
		return ifaceUp(func(n string) bool { return strings.HasPrefix(n, "wlan") }), "Wi-Fi"
	case "linux":
		if p, err := exec.LookPath("nmcli"); err == nil {
			if out, err := runQuiet(5*time.Second, p, "-t", "-f", "TYPE,STATE", "device"); err == nil {
				any := false
				for _, l := range strings.Split(string(out), "\n") {
					typ, st, _ := strings.Cut(strings.TrimSpace(l), ":")
					if !strings.HasPrefix(st, "connected") || typ == "loopback" || typ == "bridge" || typ == "tun" || typ == "wireguard" {
						continue
					}
					any = true
					if typ == "wifi" || typ == "ethernet" {
						return true, typ
					}
				}
				if any {
					return false, ""
				}
			}
		}
		return true, "network"
	case "windows":
		return ifaceUp(func(n string) bool {
			n = strings.ToLower(n)
			return !strings.Contains(n, "cellular") && !strings.Contains(n, "mobile") && !strings.Contains(n, "wwan") && !strings.Contains(n, "loopback")
		}), "Wi-Fi or cable"
	}
	return true, "network"
}

// ifaceUp: is an interface matching want up with an IPv4 address?
func ifaceUp(want func(string) bool) bool {
	ifs, err := net.Interfaces()
	if err != nil {
		// Android may refuse the netlink call; fall back to sysfs
		ents, err := os.ReadDir("/sys/class/net")
		if err != nil {
			return true // cannot tell
		}
		for _, e := range ents {
			if want(e.Name()) {
				st, _ := os.ReadFile("/sys/class/net/" + e.Name() + "/operstate")
				if strings.TrimSpace(string(st)) == "up" {
					return true
				}
			}
		}
		return false
	}
	for _, i := range ifs {
		if i.Flags&net.FlagUp == 0 || i.Flags&net.FlagLoopback != 0 || !want(i.Name) {
			continue
		}
		addrs, _ := i.Addrs()
		for _, a := range addrs {
			if n, ok := a.(*net.IPNet); ok && n.IP.To4() != nil && !n.IP.IsLinkLocalUnicast() {
				return true
			}
		}
	}
	return false
}

func runQuiet(limit time.Duration, bin string, args ...string) ([]byte, error) {
	cmd := exec.Command(bin, args...)
	hideWindow(cmd)
	done := make(chan struct{})
	var out []byte
	var err error
	go func() { out, err = cmd.Output(); close(done) }()
	select {
	case <-done:
		return out, err
	case <-time.After(limit):
		if cmd.Process != nil {
			cmd.Process.Kill()
		}
		return nil, errors.New("timed out")
	}
}

// ---------------------------------------------------------------- notifications

func notify(title, body string) {
	log.Printf("notify: %s: %s", title, body)
	if cur().Quiet {
		return
	}
	if appMode() {
		appMsg("NOTIFY", title, body)
		return
	}
	switch runtime.GOOS {
	case "linux":
		if p, err := exec.LookPath("notify-send"); err == nil {
			exec.Command(p, "-a", appName, "-i", "audio-x-generic", "mp3mkr: "+title, body).Start()
		}
	case "windows":
		q := func(s string) string { return "'" + strings.ReplaceAll(s, "'", "''") + "'" }
		ps := `Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; ` +
			`$n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; ` +
			`$n.ShowBalloonTip(8000, ` + q("mp3mkr: "+title) + `, ` + q(body) + `, 'Info'); Start-Sleep 9; $n.Dispose()`
		c := exec.Command("powershell", "-NoProfile", "-Command", ps)
		hideWindow(c)
		c.Start()
	case "darwin":
		exec.Command("osascript", "-e", fmt.Sprintf("display notification %q with title %q", body, "mp3mkr: "+title)).Start()
	}
}

// ---------------------------------------------------------------- start at login

func setAutostart(on bool) error {
	if appMode() {
		return nil // the Android app reads the setting when the phone starts
	}
	self := installedExe()
	home, _ := os.UserHomeDir()
	switch runtime.GOOS {
	case "linux":
		dir := os.Getenv("XDG_CONFIG_HOME")
		if dir == "" {
			dir = filepath.Join(home, ".config")
		}
		f := filepath.Join(dir, "autostart", "mp3mkr.desktop")
		if !on {
			os.Remove(f)
			return nil
		}
		os.MkdirAll(filepath.Dir(f), 0o755)
		return os.WriteFile(f, []byte("[Desktop Entry]\nType=Application\nName=mp3mkr\nComment=Keeps your playlists synced\n"+
			"Exec=\""+self+"\" -background\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"), 0o644)
	case "windows":
		key := `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
		var c *exec.Cmd
		if on {
			c = exec.Command("reg", "add", key, "/v", appName, "/t", "REG_SZ", "/d", `"`+self+`" -background`, "/f")
		} else {
			c = exec.Command("reg", "delete", key, "/v", appName, "/f")
		}
		hideWindow(c)
		out, err := c.CombinedOutput()
		if err != nil && on {
			return fmt.Errorf("%v %s", err, out)
		}
		return nil
	}
	return errors.New("not supported on " + runtime.GOOS)
}
