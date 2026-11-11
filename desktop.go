package main

// Makes mp3mkr a normal app on Windows: the first start copies it to the
// user's programs folder and adds it to the Start menu, with its icon, so it
// can be found by searching "mp3mkr". On Linux it is just a file you
// double-click; older versions added an app menu entry, which is removed.

import (
	"bytes"
	"encoding/binary"
	"mp3mkr/internal/appicon"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

// installDir is where the app copy lives.
func installDir() string {
	switch runtime.GOOS {
	case "linux":
		d := os.Getenv("XDG_DATA_HOME")
		if d == "" {
			h, _ := os.UserHomeDir()
			d = filepath.Join(h, ".local", "share")
		}
		return filepath.Join(d, appName)
	case "windows":
		if d := os.Getenv("LOCALAPPDATA"); d != "" {
			return filepath.Join(d, "Programs", appName)
		}
	}
	return ""
}

// installedExe is the copy the app menu starts (or this file when there is none).
func installedExe() string {
	self, _ := os.Executable()
	self, _ = filepath.EvalSymlinks(self)
	if d := installDir(); d != "" {
		p := filepath.Join(d, exe(appName))
		if _, err := os.Stat(p); err == nil {
			return p
		}
	}
	return self
}

// installApp copies this program into the programs folder (when it is a
// different build) and adds the menu entry. Safe to call on every start.
func installApp() {
	if runtime.GOOS == "linux" {
		uninstallLinux()
		if cur().StartAtLogin {
			setAutostart(true) // point it at this file
		}
		return
	}
	dir := installDir()
	if dir == "" || os.Getenv("MP3MKR_NO_INSTALL") != "" {
		return
	}
	self, err := os.Executable()
	if err != nil {
		return
	}
	self, _ = filepath.EvalSymlinks(self)
	dest := filepath.Join(dir, exe(appName))
	if !strings.EqualFold(filepath.Clean(self), filepath.Clean(dest)) {
		src, err1 := os.Stat(self)
		dst, err2 := os.Stat(dest)
		if err1 == nil && (err2 != nil || src.Size() != dst.Size() || !src.ModTime().Equal(dst.ModTime())) {
			os.MkdirAll(dir, 0o755)
			tmp := dest + ".new"
			if err := copyFile(self, tmp); err != nil {
				os.Remove(tmp)
				logf("could not add mp3mkr to your apps: %v", err)
				return
			}
			os.Chmod(tmp, 0o755)
			os.Chtimes(tmp, src.ModTime(), src.ModTime()) // same build = same version tag
			if err := os.Rename(tmp, dest); err != nil {
				os.Remove(tmp) // the installed copy is running (Windows); try next time
			} else if err2 != nil {
				logf("added mp3mkr to your apps")
			}
		}
	}
	switch runtime.GOOS {
	case "windows":
		installWindows(dir, dest)
	}
	// keep start-at-login pointing at the installed copy
	mu.Lock()
	login := settings().StartAtLogin
	mu.Unlock()
	if login {
		setAutostart(true)
	}
}

// uninstallLinux removes the app menu entry and program copy of mp3mkr 1.x.
func uninstallLinux() {
	dir := installDir()
	if dir == "" {
		return
	}
	data := filepath.Dir(dir)
	entry := filepath.Join(data, "applications", "mp3mkr.desktop")
	if b, err := os.ReadFile(entry); err == nil && bytes.Contains(b, []byte(dir)) {
		os.Remove(entry)
		os.Remove(filepath.Join(data, "icons", "hicolor", "256x256", "apps", "mp3mkr.png"))
		logf("removed the app menu entry of an older version")
	}
	self, _ := os.Executable()
	self, _ = filepath.EvalSymlinks(self)
	copy := filepath.Join(dir, appName)
	if filepath.Clean(self) != filepath.Clean(copy) {
		if err := os.Remove(copy); err == nil {
			os.Remove(dir) // only if empty
		}
	}
}

func installWindows(dir, bin string) {
	ico := filepath.Join(dir, "mp3mkr.ico")
	writeIfChanged(ico, iconICO())
	start := os.Getenv("APPDATA")
	if start == "" {
		return
	}
	lnk := filepath.Join(start, "Microsoft", "Windows", "Start Menu", "Programs", "mp3mkr.lnk")
	if _, err := os.Stat(lnk); err == nil {
		return
	}
	q := func(s string) string { return "'" + strings.ReplaceAll(s, "'", "''") + "'" }
	ps := `$s = (New-Object -ComObject WScript.Shell).CreateShortcut(` + q(lnk) + `); $s.TargetPath = ` + q(bin) +
		`; $s.IconLocation = ` + q(ico) + `; $s.Description = 'Keep playlists as MP3s'; $s.Save()`
	c := exec.Command("powershell", "-NoProfile", "-Command", ps)
	hideWindow(c)
	c.Run()
}

func writeIfChanged(p string, b []byte) {
	if old, err := os.ReadFile(p); err == nil && bytes.Equal(old, b) {
		return
	}
	os.MkdirAll(filepath.Dir(p), 0o755)
	os.WriteFile(p, b, 0o644)
}

// ---------------------------------------------------------------- icon

func iconPNG(size int) []byte { return appicon.PNG(size) }

// iconICO wraps PNG icons in an .ico file (Windows Vista and later read PNG inside ICO).
func iconICO() []byte {
	sizes := []int{256, 48, 32, 16}
	var imgs [][]byte
	for _, n := range sizes {
		imgs = append(imgs, iconPNG(n))
	}
	var b bytes.Buffer
	w := func(v any) { binary.Write(&b, binary.LittleEndian, v) }
	w(uint16(0))
	w(uint16(1))
	w(uint16(len(sizes)))
	off := 6 + 16*len(sizes)
	for i, n := range sizes {
		d := uint8(n)
		if n >= 256 {
			d = 0
		}
		w(d)
		w(d)
		w(uint8(0))
		w(uint8(0))
		w(uint16(1))
		w(uint16(32))
		w(uint32(len(imgs[i])))
		w(uint32(off))
		off += len(imgs[i])
	}
	for _, im := range imgs {
		b.Write(im)
	}
	return b.Bytes()
}
