package main

// Android support. The Android app (android/ folder) starts this program as
// a background process and shows its page in a WebView. Python, yt-dlp,
// QuickJS and ffmpeg ship inside the app as native libraries; this file
// unpacks them and talks to the app through simple lines on stdout.

import (
	"archive/zip"
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
)

const phoneStorage = "/storage/emulated/0"

// androidYtdlpTag is the yt-dlp version inside the app (set by build.sh).
var androidYtdlpTag string

// appMode: running inside the Android app.
func appMode() bool { return os.Getenv("MP3MKR_APP") == "android" }

// isAndroid: the app is built as a static Linux program (Go's own Android
// target needs the C toolchain), so ask the app, not runtime.GOOS.
func isAndroid() bool { return appMode() || runtime.GOOS == "android" }

var appOut sync.Mutex

// appMsg sends a request to the Android app (notification, media scan, wake lock).
func appMsg(kind string, args ...string) {
	if !appMode() {
		return
	}
	for i, a := range args {
		args[i] = strings.NewReplacer("\t", " ", "\n", " · ", "\r", "").Replace(a)
	}
	appOut.Lock()
	fmt.Fprintf(os.Stdout, "@mp3mkr\t%s\t%s\n", kind, strings.Join(args, "\t"))
	appOut.Unlock()
}

// holdAwake asks the app to keep the phone awake while something runs.
var held bool

func holdAwake(busy bool) {
	if busy != held {
		held = busy
		if busy {
			appMsg("HOLD", "1")
		} else {
			appMsg("HOLD", "0")
		}
	}
}

func defaultRoot() string {
	if isAndroid() {
		return phoneStorage + "/Music"
	}
	h, _ := os.UserHomeDir()
	return filepath.Join(h, "Music")
}

// Android has no /etc/resolv.conf, so Go's own DNS lookups would go to
// localhost and fail. Use public DNS servers instead.
func init() {
	if !isAndroid() {
		return
	}
	// Go's Linux build doesn't know where Android keeps trusted certificates
	if os.Getenv("SSL_CERT_DIR") == "" {
		os.Setenv("SSL_CERT_DIR", "/apex/com.android.conscrypt/cacerts:/system/etc/security/cacerts")
	}
	if _, err := os.Stat("/etc/resolv.conf"); err == nil {
		return
	}
	servers := []string{"1.1.1.1:53", "8.8.8.8:53", "9.9.9.9:53"}
	net.DefaultResolver = &net.Resolver{PreferGo: true, Dial: func(ctx context.Context, network, _ string) (net.Conn, error) {
		var d net.Dialer
		var err error
		for _, s := range servers {
			var c net.Conn
			if c, err = d.DialContext(ctx, network, s); err == nil {
				return c, nil
			}
		}
		return nil, err
	}}
}

// appEnv: what Python and ffmpeg need to find their files.
var appEnv []string

func setupApp() error {
	native, data := os.Getenv("MP3MKR_NATIVE"), os.Getenv("MP3MKR_DATA")
	if native == "" || data == "" {
		return errors.New("started without the Android app")
	}
	for _, pk := range []string{"python", "ffmpeg"} {
		src := filepath.Join(native, "lib"+pk+".txz.so") // xz: the smallest
		st, err := os.Stat(src)
		if err != nil {
			src = filepath.Join(native, "lib"+pk+".zip.so")
			if st, err = os.Stat(src); err != nil {
				return fmt.Errorf("%s is missing from the app", pk)
			}
		}
		dir := filepath.Join(data, pk)
		mark := filepath.Join(dir, ".version")
		want := fmt.Sprint(st.Size(), st.ModTime().Unix())
		if b, _ := os.ReadFile(mark); string(b) != want {
			setToolStatus("First start: unpacking " + pk + "…")
			os.RemoveAll(dir)
			unpack := unzipWithLinks
			if strings.HasSuffix(src, ".txz.so") {
				unpack = func(src, dir string) error {
					f, err := os.Open(src)
					if err != nil {
						return err
					}
					defer f.Close()
					return extractTarXz(f, dir)
				}
			}
			if err := unpack(src, dir); err != nil {
				return fmt.Errorf("unpack %s: %v", pk, err)
			}
			os.WriteFile(mark, []byte(want), 0o644)
		}
	}
	py := filepath.Join(data, "python", "usr")
	appEnv = []string{
		"LD_LIBRARY_PATH=" + filepath.Join(py, "lib") + ":" + filepath.Join(data, "ffmpeg", "usr", "lib"),
		"SSL_CERT_FILE=" + filepath.Join(py, "etc", "tls", "cert.pem"),
		"PYTHONHOME=" + py,
		"XDG_CACHE_HOME=" + filepath.Join(data, "cache"),
	}
	ytdlp := filepath.Join(native, "libytdlp.so")
	if newer := newerAppYtdlp(data); newer != "" {
		ytdlp = newer
	}
	ytdlpPre = []string{ytdlp, "--js-runtimes", "quickjs:" + filepath.Join(native, "libqjs.so"),
		"--ffmpeg-location", filepath.Join(native, "libffmpeg.so")}
	toolsMu.Lock()
	tools.ytdlp, tools.ffmpeg, tools.ready, tools.status = filepath.Join(native, "libpython.so"), filepath.Join(native, "libffmpeg.so"), true, ""
	toolsMu.Unlock()
	pushState()
	return nil
}

// newerAppYtdlp keeps yt-dlp current: once a day it downloads a newer
// release (a single Python file) next to the app's own copy.
func newerAppYtdlp(data string) string {
	dir := filepath.Join(data, "yt-dlp")
	mu.Lock()
	stale, cur := time.Since(cfg.YtdlpUpd) > 24*time.Hour, cfg.YtdlpVer
	mu.Unlock()
	if stale {
		if tag := latestYtdlpTag(); tag != "" && tag > androidYtdlpTag && tag != cur {
			setToolStatus("Updating yt-dlp to " + tag + "…")
			os.MkdirAll(dir, 0o755)
			tmp := filepath.Join(dir, "yt-dlp.new")
			if err := download("https://github.com/yt-dlp/yt-dlp/releases/download/"+tag+"/yt-dlp", tmp, "yt-dlp"); err == nil {
				os.Rename(tmp, filepath.Join(dir, "yt-dlp"))
				cur = tag
			} else {
				logf("yt-dlp update failed: %v", err)
			}
		}
		mu.Lock()
		cfg.YtdlpVer, cfg.YtdlpUpd = cur, time.Now()
		saveConfig()
		mu.Unlock()
	}
	if p := filepath.Join(dir, "yt-dlp"); cur > androidYtdlpTag {
		if _, err := os.Stat(p); err == nil {
			return p
		}
	}
	return ""
}

// unzipWithLinks unpacks a zip, recreating symbolic links (the Python and
// ffmpeg packages use them for library names).
func unzipWithLinks(archive, dest string) error {
	zr, err := zip.OpenReader(archive)
	if err != nil {
		return err
	}
	defer zr.Close()
	for _, f := range zr.File {
		p := filepath.Join(dest, f.Name)
		if !strings.HasPrefix(p, filepath.Clean(dest)+string(os.PathSeparator)) {
			continue
		}
		if f.FileInfo().IsDir() {
			os.MkdirAll(p, 0o755)
			continue
		}
		os.MkdirAll(filepath.Dir(p), 0o755)
		rc, err := f.Open()
		if err != nil {
			return err
		}
		if f.Mode()&os.ModeSymlink != 0 {
			b, _ := io.ReadAll(rc)
			rc.Close()
			os.Remove(p)
			if err := os.Symlink(string(b), p); err != nil {
				return err
			}
			continue
		}
		out, err := os.OpenFile(p, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, f.Mode().Perm()|0o600)
		if err != nil {
			rc.Close()
			return err
		}
		_, err = io.Copy(out, rc)
		rc.Close()
		out.Close()
		if err != nil {
			return err
		}
	}
	return nil
}

// appOnWifi reads the network type the app writes whenever it changes.
func appOnWifi() (bool, string) {
	f, err := os.Open(os.Getenv("MP3MKR_NET"))
	if err != nil {
		return true, "network"
	}
	defer f.Close()
	sc := bufio.NewScanner(f)
	sc.Scan()
	switch t := strings.TrimSpace(sc.Text()); t {
	case "wifi", "ethernet":
		return true, "Wi-Fi"
	case "":
		return true, "network"
	default:
		return false, t
	}
}

// mediaScan makes new songs show up in the phone's music apps right away.
func mediaScan(dir string) {
	if appMode() {
		appMsg("SCAN", dir)
	}
}
