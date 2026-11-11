package main

// Makes mp3mkr a normal app on the computer: the first start copies it to the
// user's programs folder and adds it to the app menu (Linux) or the Start
// menu (Windows), with its icon, so it can be found by searching "mp3mkr".

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/color"
	"image/png"
	"math"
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
	case "linux":
		installLinux(dir, dest)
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

func installLinux(dir, bin string) {
	data := filepath.Dir(dir)
	icon := filepath.Join(data, "icons", "hicolor", "256x256", "apps", "mp3mkr.png")
	writeIfChanged(icon, iconPNG(256))
	writeIfChanged(filepath.Join(data, "applications", "mp3mkr.desktop"), []byte("[Desktop Entry]\n"+
		"Type=Application\nName=mp3mkr\nGenericName=Playlist to MP3\n"+
		"Comment=Keep playlists as MP3s on your music player\n"+
		"Exec=\""+bin+"\"\nIcon=mp3mkr\nTerminal=false\nCategories=AudioVideo;Audio;\n"+
		"Keywords=music;mp3;playlist;sync;apple;spotify;youtube;\nStartupNotify=false\n"))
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

// iconPNG draws the mp3mkr logo: three white bars on a dark rounded square.
func iconPNG(size int) []byte {
	img := image.NewNRGBA(image.Rect(0, 0, size, size))
	s := float64(size)
	inRound := func(x, y, x0, y0, x1, y1, r float64) float64 {
		// coverage (0..1) of point in a rounded rectangle, 1px soft edge
		cx := math.Max(x0+r, math.Min(x, x1-r))
		cy := math.Max(y0+r, math.Min(y, y1-r))
		d := math.Hypot(x-cx, y-cy) - r
		return math.Max(0, math.Min(1, 0.5-d))
	}
	m := s * 0.06
	bars := [][2]float64{{0.34, 0.30}, {0.50, 0.46}, {0.66, 0.36}} // centre x, height
	bw := s * 0.105
	for py := 0; py < size; py++ {
		for px := 0; px < size; px++ {
			x, y := float64(px)+0.5, float64(py)+0.5
			a := inRound(x, y, m, m, s-m, s-m, s*0.23)
			if a == 0 {
				continue
			}
			w := 0.0
			for _, b := range bars {
				cx := s * b[0]
				w = math.Max(w, inRound(x, y, cx-bw/2, s*0.73-s*b[1], cx+bw/2, s*0.73, bw/2))
			}
			c := 18 + w*(255-18) // #121214 to white
			img.SetNRGBA(px, py, color.NRGBA{uint8(c), uint8(c), uint8(c + 2*(1-w)), uint8(255 * a)})
		}
	}
	var buf bytes.Buffer
	png.Encode(&buf, img)
	return buf.Bytes()
}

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
