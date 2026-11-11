// mp3mkr - mirror Apple Music / Spotify / YouTube Music playlists into a
// folder of fully tagged MP3 files. Single binary, local web UI.
package main

import (
	"archive/tar"
	"archive/zip"
	"bufio"
	"bytes"
	"context"
	"crypto/sha256"
	"embed"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"github.com/ulikunitz/xz"
	"html"
	"io"
	"io/fs"
	"log"
	"math"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"regexp"
	"runtime"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
	"unicode"
)

//go:embed ui.html
var uiHTML []byte

//go:embed fonts/*.woff2
var fontFS embed.FS

var (
	noBrowser bool
	uiURL     string
)

// Set by bundle_<os>_<arch>.go when helper programs are built into the binary.
var (
	bundleFS  fs.FS
	bundleDir string
	toolDirs  []string // folders put first on PATH for yt-dlp (deno lives here)
	ytdlpPre  []string // arguments before yt-dlp's own (Android: the yt-dlp script for Python)
)

const (
	appName     = "mp3mkr"
	defaultPort = 47823
	userAgent   = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36"
	coverSize   = "1000x1000" // source size; the file gets the size chosen in settings
)

// ---------------------------------------------------------------- data types

type Playlist struct {
	ID       string    `json:"id"`
	URL      string    `json:"url"`
	Service  string    `json:"service"`
	Name     string    `json:"name"`
	Cover    string    `json:"cover"`
	Root     string    `json:"root"` // folder chosen by the user
	Dir      string    `json:"dir"`  // subfolder inside root
	Total    int       `json:"total"`
	Synced   int       `json:"synced"`
	Added    int       `json:"added"`
	Removed  int       `json:"removed"`
	Checked  time.Time `json:"checked"`
	LastSync time.Time `json:"lastSync"`
	Error    string    `json:"error"`
	Warning  string    `json:"warning"`
	Failed   []string  `json:"failed"`
	Pending  []string  `json:"pending"` // names of songs waiting to be added
	Gone     []string  `json:"gone"`    // names of songs waiting to be removed
	// runtime only
	State    string  `json:"state"` // "", "checking", "syncing"
	Phase    string  `json:"phase"`
	Speed    float64 `json:"speed"`    // bytes per second
	ETA      int     `json:"eta"`      // seconds left
	FinishAt int64   `json:"finishAt"` // unix ms
	Done     int     `json:"done"`
	Todo     int     `json:"todo"`
	Progress string  `json:"progress"`
}

type Config struct {
	Playlists []*Playlist `json:"playlists"`
	LastRoot  string      `json:"lastRoot"`
	ServerKey string      `json:"serverKey,omitempty"` // server mode: the key in the link
	YtdlpUpd  time.Time   `json:"ytdlpUpdated"`
	YtdlpVer  string      `json:"ytdlpVersion"`
	Settings  *Settings   `json:"settings,omitempty"`
	LastDaily string      `json:"lastDaily,omitempty"` // date of the last daily check
	LastAuto  time.Time   `json:"lastAuto,omitempty"`  // last automatic check
}

type Track struct {
	ID          string
	Title       string
	Artist      string
	Album       string
	AlbumArtist string
	TrackNo     int
	TrackCount  int
	DiscNo      int
	DiscCount   int
	Year        string
	Genre       string
	DurMs       int
	Explicit    bool
	Cover       string
	YTID        string // known video id (YouTube sources)
	Index       int    // position in playlist
	ok          bool   // sync bookkeeping
	err         string
}

type Manifest struct {
	URL    string            `json:"url"`
	Folder string            `json:"folder,omitempty"`
	Order  []string          `json:"order,omitempty"` // track IDs in playlist order
	Tracks map[string]MEntry `json:"tracks"`
}

type MEntry struct {
	File        string `json:"file"`
	Title       string `json:"title"`
	Artist      string `json:"artist"`
	Dur         int    `json:"dur"`
	YT          string `json:"yt"`
	Album       string `json:"album,omitempty"` // the rest is for file name patterns
	AlbumArtist string `json:"albumArtist,omitempty"`
	TrackNo     int    `json:"trackNo,omitempty"`
	DiscNo      int    `json:"discNo,omitempty"`
	Year        string `json:"year,omitempty"`
	Genre       string `json:"genre,omitempty"`
	Tagged      bool   `json:"tagged,omitempty"` // tags of an older file were read
}

// ---------------------------------------------------------------- globals

var (
	mu      sync.Mutex
	cfg     Config
	cfgPath string
	manDir  string // per-folder bookkeeping lives here, not in the music folder
	binDir  string
	tools   = struct {
		ytdlp, ffmpeg, status string
		ready                 bool
		err                   string
	}{}
	toolsMu  sync.Mutex
	toolsRdy = make(chan struct{})
	hub      = &Hub{subs: map[chan []byte]bool{}}
	client   = &http.Client{Timeout: 60 * time.Second}
	quit     = make(chan struct{})
	quitOnce sync.Once
)

func stopApp() { quitOnce.Do(func() { close(quit) }) }

// ---------------------------------------------------------------- main

func main() {
	port := flag.Int("port", defaultPort, "port for the local web UI")
	flag.BoolVar(&noBrowser, "no-browser", false, "do not open the browser")
	bg := flag.Bool("background", false, "start without opening a window (used for start at login)")
	serve := flag.Bool("serve", serverMode, "share mp3mkr with every device in the local network (needs the key it prints)")
	newKey := flag.Bool("new-key", false, "server: make a new key, so old links stop working")
	args := os.Args[:1] // macOS Finder may add a "-psn_…" argument
	for _, a := range os.Args[1:] {
		if !strings.HasPrefix(a, "-psn_") {
			args = append(args, a)
		}
	}
	os.Args = args
	flag.Parse()
	serverMode = *serve
	if *bg || serverMode {
		noBrowser = true
	}

	cdir, err := os.UserConfigDir()
	if err != nil {
		cdir = os.TempDir()
	}
	cdir = filepath.Join(cdir, appName)
	os.MkdirAll(cdir, 0o755)
	cfgPath = filepath.Join(cdir, "config.json")
	manDir = filepath.Join(cdir, "folders")
	os.MkdirAll(manDir, 0o755)
	if lf, err := os.OpenFile(filepath.Join(cdir, "mp3mkr.log"), os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644); err == nil {
		log.SetOutput(io.MultiWriter(os.Stderr, lf))
	}
	cache, err := os.UserCacheDir()
	if err != nil {
		cache = cdir
	}
	binDir = filepath.Join(cache, appName, "bin")
	if liteMode {
		binDir = filepath.Join(os.TempDir(), fmt.Sprintf("%s-tools-%d", appName, os.Getuid()))
	}
	os.MkdirAll(binDir, 0o755)

	addr := fmt.Sprintf("127.0.0.1:%d", *port)
	uiURL = "http://" + addr + "/"
	listen := addr
	if serverMode {
		listen = fmt.Sprintf(":%d", *port) // every network interface
	}
	ln, err := net.Listen("tcp", listen)
	if err != nil {
		ln, err = takeOver(addr, uiURL)
		if ln == nil {
			if err != nil {
				log.Fatalf("cannot listen on %s: %v", addr, err)
			}
			return
		}
	}

	loadConfig()
	if *newKey {
		cfg.ServerKey = ""
	}
	logf("mp3mkr %s (%s) started on %s/%s, %s, settings in %s", version, buildTag(), osName(), runtime.GOARCH, time.Now().Format("2 Jan 2006"), cdir)
	go setupTools()
	go scheduler()
	go idleQuit()
	if !appMode() && !serverMode {
		go installApp()
	}

	mux := http.NewServeMux()
	routes(mux)
	handler := guard(mux, *port)
	if serverMode {
		handler = serverGuard(mux, *port)
	}
	srv := &http.Server{Handler: handler}
	go func() {
		<-quit
		ctx, c := context.WithTimeout(context.Background(), 2*time.Second)
		defer c()
		srv.Shutdown(ctx)
	}()
	if serverMode {
		announce(*port)
	} else {
		fmt.Println("mp3mkr running at", uiURL, "(Ctrl+C to quit)")
	}
	if !noBrowser {
		go func() { time.Sleep(300 * time.Millisecond); openBrowser(uiURL) }()
	}
	if err := srv.Serve(ln); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatal(err)
	}
}

// guard rejects requests that do not come from our own page (DNS rebinding / CSRF).
func guard(h http.Handler, port int) http.Handler {
	okHost := map[string]bool{
		fmt.Sprintf("127.0.0.1:%d", port): true,
		fmt.Sprintf("localhost:%d", port): true,
	}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !okHost[r.Host] {
			http.Error(w, "forbidden", 403)
			return
		}
		if o := r.Header.Get("Origin"); o != "" && !okHost[strings.TrimPrefix(o, "http://")] {
			http.Error(w, "forbidden", 403)
			return
		}
		if r.Method == http.MethodPost && !strings.HasPrefix(r.Header.Get("Content-Type"), "application/json") {
			http.Error(w, "bad content type", 400)
			return
		}
		h.ServeHTTP(w, r)
	})
}

// ---------------------------------------------------------------- config

func loadConfig() {
	b, err := os.ReadFile(cfgPath)
	if err == nil {
		json.Unmarshal(b, &cfg)
	}
	for _, p := range cfg.Playlists {
		p.State, p.Phase, p.Progress, p.Done, p.Todo = "", "", "", 0, 0
		p.Speed, p.ETA, p.FinishAt = 0, 0, 0
	}
}

// saveConfig must be called with mu held.
func saveConfig() {
	b, _ := json.MarshalIndent(cfg, "", "  ")
	writeAtomic(cfgPath, b)
}

func writeAtomic(path string, b []byte) error {
	tmp := path + ".tmp"
	if err := os.WriteFile(tmp, b, 0o644); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}

func findPlaylist(id string) *Playlist {
	for _, p := range cfg.Playlists {
		if p.ID == id {
			return p
		}
	}
	return nil
}

// ---------------------------------------------------------------- events (SSE)

type Hub struct {
	mu   sync.Mutex
	subs map[chan []byte]bool
}

func (h *Hub) send(event string, v any) {
	b, _ := json.Marshal(v)
	msg := []byte("event: " + event + "\ndata: " + string(b) + "\n\n")
	h.mu.Lock()
	for c := range h.subs {
		select {
		case c <- msg:
		default:
		}
	}
	h.mu.Unlock()
}

// The last lines of the log, for the Logs section of a window opened later.
var (
	logMu   sync.Mutex
	logRing []map[string]string
)

const logKeep = 3000

func logf(format string, a ...any) {
	s := fmt.Sprintf(format, a...)
	log.Print(s)
	e := map[string]string{"t": time.Now().Format("15:04:05"), "msg": s}
	logMu.Lock()
	logRing = append(logRing, e)
	if len(logRing) > logKeep {
		logRing = append([]map[string]string(nil), logRing[len(logRing)-logKeep*9/10:]...)
	}
	hub.send("log", e)
	logMu.Unlock()
}

var pushPending = make(chan struct{}, 1)

func init() {
	// coalesce state pushes to at most ~5 per second
	go func() {
		for range pushPending {
			hub.send("state", snapshot())
			holdAwake(busyNow() && !pausedAll.Load())
			time.Sleep(200 * time.Millisecond)
		}
	}()
}

func osName() string {
	if isAndroid() {
		return "android"
	}
	return runtime.GOOS
}

func busyNow() bool {
	mu.Lock()
	defer mu.Unlock()
	for _, p := range cfg.Playlists {
		if p.State != "" {
			return true
		}
	}
	return false
}

func pushState() {
	select {
	case pushPending <- struct{}{}:
	default:
	}
}

func snapshot() any {
	mu.Lock()
	defer mu.Unlock()
	toolsMu.Lock()
	t := map[string]any{"ready": tools.ready, "status": tools.status, "error": tools.err}
	toolsMu.Unlock()
	pls := make([]Playlist, len(cfg.Playlists))
	for i, p := range cfg.Playlists {
		pls[i] = *p
	}
	return map[string]any{"tools": t, "playlists": pls, "lastRoot": cfg.LastRoot, "defaultRoot": defaultRoot(),
		"os": osName(), "settings": *settings(), "paused": pausedAll.Load(), "codes": nameCodes, "home": homeDir(), "version": version, "server": serverMode}
}

// ---------------------------------------------------------------- HTTP API

func routes(m *http.ServeMux) {
	m.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/" {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		w.Write(uiHTML)
	})
	m.HandleFunc("/fonts/", func(w http.ResponseWriter, r *http.Request) {
		b, err := fontFS.ReadFile(strings.TrimPrefix(r.URL.Path, "/"))
		if err != nil {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "font/woff2")
		w.Header().Set("Cache-Control", "max-age=31536000, immutable")
		w.Write(b)
	})
	m.HandleFunc("/api/ping", func(w http.ResponseWriter, r *http.Request) { io.WriteString(w, appName) })
	m.HandleFunc("/api/version", func(w http.ResponseWriter, r *http.Request) { io.WriteString(w, buildTag()) })
	m.HandleFunc("/api/state", func(w http.ResponseWriter, r *http.Request) { writeJSON(w, snapshot()) })
	m.HandleFunc("/api/events", func(w http.ResponseWriter, r *http.Request) {
		fl, ok := w.(http.Flusher)
		if !ok {
			http.Error(w, "no streaming", 500)
			return
		}
		w.Header().Set("Content-Type", "text/event-stream")
		w.Header().Set("Cache-Control", "no-cache")
		c := make(chan []byte, 1024)
		logMu.Lock() // no line missed or shown twice between the backlog and new lines
		hub.mu.Lock()
		hub.subs[c] = true
		hub.mu.Unlock()
		backlog, _ := json.Marshal(logRing)
		logMu.Unlock()
		hadWindow.Store(true)
		defer func() { hub.mu.Lock(); delete(hub.subs, c); hub.mu.Unlock() }()
		b, _ := json.Marshal(snapshot())
		fmt.Fprintf(w, "event: state\ndata: %s\n\n", b)
		fmt.Fprintf(w, "event: logs\ndata: %s\n\n", backlog)
		fl.Flush()
		ping := time.NewTicker(25 * time.Second)
		defer ping.Stop()
		for {
			select {
			case msg := <-c:
				w.Write(msg)
				fl.Flush()
			case <-ping.C:
				io.WriteString(w, ": ping\n\n")
				fl.Flush()
			case <-r.Context().Done():
				return
			case <-quit:
				return
			}
		}
	})
	post := func(path string, fn func(body map[string]any) (any, error)) {
		m.HandleFunc(path, func(w http.ResponseWriter, r *http.Request) {
			if r.Method != http.MethodPost {
				http.Error(w, "POST only", 405)
				return
			}
			var body map[string]any
			json.NewDecoder(io.LimitReader(r.Body, 1<<20)).Decode(&body)
			res, err := fn(body)
			if err != nil {
				w.WriteHeader(400)
				writeJSON(w, map[string]string{"error": err.Error()})
				return
			}
			if res == nil {
				res = map[string]bool{"ok": true}
			}
			writeJSON(w, res)
		})
	}
	post("/api/add", apiAdd)
	post("/api/settings", apiSettings)
	post("/api/tracks", apiTracks)
	post("/api/remove", apiRemove)
	post("/api/check", func(b map[string]any) (any, error) {
		id, _ := b["id"].(string)
		force, _ := b["force"].(bool)
		mu.Lock()
		var list []*Playlist
		for _, p := range cfg.Playlists {
			if id == "" || p.ID == id {
				if force || time.Since(p.Checked) > 60*time.Second {
					list = append(list, p)
				}
			}
		}
		mu.Unlock()
		go func() {
			for _, p := range list {
				checkPlaylist(p)
			}
		}()
		return nil, nil
	})
	post("/api/sync", func(b map[string]any) (any, error) {
		id, _ := b["id"].(string)
		mu.Lock()
		var list []*Playlist
		for _, p := range cfg.Playlists {
			if (id == "" || p.ID == id) && p.State == "" {
				p.State = "syncing"
				p.Progress = "Waiting…"
				list = append(list, p)
			}
		}
		mu.Unlock()
		pushState()
		go func() {
			for _, p := range list {
				syncPlaylist(p)
			}
		}()
		return nil, nil
	})
	post("/api/pickdir", func(b map[string]any) (any, error) {
		start, _ := b["start"].(string)
		if serverMode {
			return map[string]any{"ok": false}, nil // no window on the server: use the page's folder browser
		}
		dir, ok := nativePickDir(start)
		return map[string]any{"ok": ok, "path": dir}, nil
	})
	post("/api/ls", func(b map[string]any) (any, error) {
		p, _ := b["path"].(string)
		return listDir(p)
	})
	post("/api/open", func(b map[string]any) (any, error) {
		id, _ := b["id"].(string)
		mu.Lock()
		p := findPlaylist(id)
		var dir string
		if p != nil {
			dir = filepath.Join(p.Root, p.Dir)
		}
		mu.Unlock()
		if dir == "" {
			return nil, errors.New("unknown playlist")
		}
		if serverMode {
			return nil, errors.New("the folder is on the computer mp3mkr runs on")
		}
		os.MkdirAll(dir, 0o755)
		openPath(dir)
		return nil, nil
	})
	post("/api/pause", apiPause)
	post("/api/move", apiMove)
	pileRoutes(m)
	post("/api/quit", func(b map[string]any) (any, error) {
		if serverMode {
			return nil, errors.New("stop the server where it runs (Ctrl+C)")
		}
		noWake.Store(true) // quit means quit: no checks until mp3mkr is opened again
		appMsg("NEXT", "0")
		go func() { time.Sleep(200 * time.Millisecond); stopApp() }()
		return nil, nil
	})
}

func writeJSON(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	json.NewEncoder(w).Encode(v)
}

func apiAdd(b map[string]any) (any, error) {
	raw, _ := b["url"].(string)
	root, _ := b["root"].(string)
	raw = strings.TrimSpace(raw)
	root = strings.TrimSpace(root)
	svc := detectService(raw)
	if svc == "" {
		return nil, errors.New("not an Apple Music, Spotify or YouTube (Music) playlist link")
	}
	if root == "" {
		return nil, errors.New("choose a folder first")
	}
	if strings.HasPrefix(root, "~") {
		if h, err := os.UserHomeDir(); err == nil {
			root = filepath.Join(h, root[1:])
		}
	}
	root, _ = filepath.Abs(root)
	if err := os.MkdirAll(root, 0o755); err != nil {
		return nil, fmt.Errorf("cannot use folder: %v", err)
	}
	flat, _ := b["flat"].(bool) // songs straight into root, no folder of its own
	mu.Lock()
	for _, p := range cfg.Playlists {
		if p.URL == raw && p.Root == root {
			mu.Unlock()
			return nil, errors.New("this playlist is already synced to that folder")
		}
		if flat && p.Dir != "" && filepath.Join(p.Root, p.Dir) == root {
			mu.Unlock()
			return nil, fmt.Errorf("%s already uses that folder. Pick another one or turn on Own folder", p.Name)
		}
	}
	p := &Playlist{ID: strconv.FormatInt(time.Now().UnixNano(), 36), URL: raw, Service: svc, Root: root, Name: "Loading…"}
	if flat {
		p.Dir = "."
	}
	cfg.Playlists = append(cfg.Playlists, p)
	logf("Added %s playlist %s → %s", svcName(p.Service), p.URL, p.Root)
	cfg.LastRoot = root
	saveConfig()
	mu.Unlock()
	pushState()
	go checkPlaylist(p)
	return map[string]string{"id": p.ID}, nil
}

func apiRemove(b map[string]any) (any, error) {
	id, _ := b["id"].(string)
	del, _ := b["deleteFiles"].(bool)
	mu.Lock()
	p := findPlaylist(id)
	if p == nil {
		mu.Unlock()
		return nil, errors.New("unknown playlist")
	}
	if p.State == "syncing" {
		mu.Unlock()
		return nil, errors.New("wait until the sync has finished")
	}
	out := cfg.Playlists[:0]
	for _, q := range cfg.Playlists {
		if q != p {
			out = append(out, q)
		}
	}
	cfg.Playlists = out
	saveConfig()
	dir := ""
	if p.Dir != "" {
		dir = filepath.Join(p.Root, p.Dir)
	}
	mu.Unlock()
	if del && dir != "" {
		// only delete files we created
		man := loadManifest(dir)
		for _, e := range man.Tracks {
			os.Remove(filepath.Join(dir, e.File))
		}
		deleteManifest(dir)
		if p.Dir != "." {
			os.Remove(filepath.Join(dir, sanitize(p.Dir)+".m3u8")) // left by older versions
			os.Remove(dir)                                         // only succeeds if empty
		}
		logf("Removed %s and its files", p.Name)
	}
	pushState()
	return nil, nil
}

// ---------------------------------------------------------------- folder picking

func nativePickDir(start string) (string, bool) {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "linux", "freebsd", "openbsd":
		if p, err := exec.LookPath("zenity"); err == nil {
			args := []string{"--file-selection", "--directory", "--title=Choose music folder"}
			if start != "" {
				args = append(args, "--filename="+strings.TrimSuffix(start, "/")+"/")
			}
			cmd = exec.Command(p, args...)
		} else if p, err := exec.LookPath("kdialog"); err == nil {
			if start == "" {
				start, _ = os.UserHomeDir()
			}
			cmd = exec.Command(p, "--getexistingdirectory", start, "--title", "Choose music folder")
		} else if p, err := exec.LookPath("yad"); err == nil {
			cmd = exec.Command(p, "--file", "--directory", "--title=Choose music folder")
		}
	case "darwin":
		cmd = exec.Command("osascript", "-e", `POSIX path of (choose folder with prompt "Choose music folder")`)
	case "windows":
		ps := `Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.FolderBrowserDialog; $f.Description = 'Choose music folder'; $f.ShowNewFolderButton = $true; if ($f.ShowDialog((New-Object System.Windows.Forms.Form -Property @{TopMost = $true})) -eq 'OK') { [Console]::OutputEncoding = [Text.Encoding]::UTF8; Write-Output $f.SelectedPath }`
		cmd = exec.Command("powershell", "-NoProfile", "-STA", "-Command", ps)
		hideWindow(cmd)
	}
	if cmd == nil {
		return "", false
	}
	out, err := cmd.Output()
	if err != nil {
		return "", true // dialog existed but was cancelled
	}
	p := strings.TrimSpace(string(out))
	if p == "" {
		return "", true
	}
	return filepath.Clean(p), true
}

func listDir(p string) (any, error) {
	if p == "" {
		p, _ = os.UserHomeDir()
		if isAndroid() {
			p = phoneStorage
		}
	}
	p = filepath.Clean(p)
	ents, err := os.ReadDir(p)
	if err != nil {
		return nil, err
	}
	var dirs []string
	for _, e := range ents {
		if e.IsDir() && !strings.HasPrefix(e.Name(), ".") {
			dirs = append(dirs, e.Name())
		}
	}
	sort.Slice(dirs, func(i, j int) bool { return strings.ToLower(dirs[i]) < strings.ToLower(dirs[j]) })
	return map[string]any{"path": p, "parent": filepath.Dir(p), "dirs": dirs, "sep": string(filepath.Separator)}, nil
}

func openBrowser(u string) {
	if appMode() {
		return // the app shows the page itself
	}
	switch runtime.GOOS {
	case "windows":
		c := exec.Command("rundll32", "url.dll,FileProtocolHandler", u)
		c.Start()
	case "darwin":
		exec.Command("open", u).Start()
	default:
		exec.Command("xdg-open", u).Start()
	}
}

func openPath(p string) {
	switch runtime.GOOS {
	case "windows":
		exec.Command("explorer", p).Start()
	case "darwin":
		exec.Command("open", p).Start()
	default:
		exec.Command("xdg-open", p).Start()
	}
}

// ---------------------------------------------------------------- HTTP helpers

func urlExists(u string) bool {
	req, _ := http.NewRequest("HEAD", u, nil)
	req.Header.Set("User-Agent", userAgent)
	resp, err := client.Do(req)
	if err != nil {
		return true // offline: keep it, the picture shows once there is a connection
	}
	resp.Body.Close()
	return resp.StatusCode == 200
}

func httpGet(u string, hdr map[string]string) ([]byte, error) {
	var last error
	for attempt := 0; attempt < 3; attempt++ {
		req, _ := http.NewRequest("GET", u, nil)
		req.Header.Set("User-Agent", userAgent)
		req.Header.Set("Accept-Language", "en-US,en;q=0.9")
		for k, v := range hdr {
			req.Header.Set(k, v)
		}
		resp, err := client.Do(req)
		if err != nil {
			last = err
			time.Sleep(time.Duration(attempt+1) * time.Second)
			continue
		}
		b, err := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode == 429 || resp.StatusCode >= 500 {
			last = fmt.Errorf("HTTP %d", resp.StatusCode)
			time.Sleep(time.Duration(attempt+1) * 3 * time.Second)
			continue
		}
		if resp.StatusCode != 200 {
			return nil, fmt.Errorf("HTTP %d from %s", resp.StatusCode, hostOf(u))
		}
		return b, err
	}
	return nil, last
}

func hostOf(u string) string {
	if p, err := url.Parse(u); err == nil {
		return p.Host
	}
	return u
}

func extractScript(page []byte, id string) ([]byte, error) {
	re := regexp.MustCompile(`(?s)<script[^>]*id="` + regexp.QuoteMeta(id) + `"[^>]*>(.*?)</script>`)
	m := re.FindSubmatch(page)
	if m == nil {
		return nil, fmt.Errorf("page format changed (no %s)", id)
	}
	return m[1], nil
}

// ---------------------------------------------------------------- services

func detectService(u string) string {
	p, err := url.Parse(strings.TrimSpace(u))
	if err != nil || p.Host == "" {
		return ""
	}
	h := strings.ToLower(p.Host)
	switch {
	case strings.HasSuffix(h, "music.apple.com") || strings.HasSuffix(h, "itunes.apple.com"):
		return "apple"
	case strings.HasSuffix(h, "spotify.com"):
		return "spotify"
	case strings.HasSuffix(h, "youtube.com") || h == "youtu.be":
		return "youtube"
	}
	return ""
}

type fetched struct {
	Name, Cover, Warning string
	Tracks               []Track
}

func fetchPlaylist(p *Playlist) (*fetched, error) {
	switch p.Service {
	case "apple":
		return fetchApple(p.URL)
	case "spotify":
		return fetchSpotify(p.URL)
	case "youtube":
		return fetchYouTube(p.URL)
	}
	return nil, errors.New("unknown service")
}

// --- Apple Music: public web page data + iTunes lookup API

type amItem struct {
	Title             string
	ArtistName        string
	Duration          int
	ShowExplicitBadge bool
	Description       string
	Artwork           struct{ Dictionary struct{ URL string } }
	ContentDescriptor struct {
		Kind        string
		Identifiers struct{ StoreAdamID string }
	}
	TertiaryLinks []struct{ Title string }
}

type amPage struct {
	Data []struct {
		Data struct {
			Sections []struct {
				ItemKind string
				Items    []amItem
			}
		}
	}
}

func amArt(u string) string {
	if u == "" {
		return ""
	}
	r := strings.NewReplacer("{w}", "1000", "{h}", "1000", "{f}", "jpg", "{c}", "bb")
	return r.Replace(u)
}

func appleStorefront(u string) string {
	if p, err := url.Parse(u); err == nil {
		parts := strings.Split(strings.Trim(p.Path, "/"), "/")
		if len(parts) > 0 && len(parts[0]) == 2 {
			return parts[0]
		}
	}
	return "us"
}

var reSongs = regexp.MustCompile(`^([\d.,]+)\s+songs?`)

func fetchApple(u string) (*fetched, error) {
	page, err := httpGet(u, nil)
	if err != nil {
		return nil, err
	}
	js, err := extractScript(page, "serialized-server-data")
	if err != nil {
		return nil, err
	}
	var d amPage
	if err := json.Unmarshal(js, &d); err != nil {
		return nil, fmt.Errorf("apple page: %v", err)
	}
	if len(d.Data) == 0 {
		return nil, errors.New("apple page: no data (is the playlist public?)")
	}
	f := &fetched{}
	expected := 0
	seen := map[string]bool{}
	for _, s := range d.Data[0].Data.Sections {
		switch s.ItemKind {
		case "containerDetailHeaderLockup":
			if len(s.Items) > 0 {
				f.Name = s.Items[0].Title
				f.Cover = amArt(s.Items[0].Artwork.Dictionary.URL)
			}
		case "containerDetailTracklistFooterLockup":
			if len(s.Items) > 0 {
				if m := reSongs.FindStringSubmatch(s.Items[0].Description); m != nil {
					expected, _ = strconv.Atoi(strings.NewReplacer(",", "", ".", "").Replace(m[1]))
				}
			}
		case "trackLockup":
			for _, it := range s.Items {
				id := it.ContentDescriptor.Identifiers.StoreAdamID
				if id == "" || seen[id] || (it.ContentDescriptor.Kind != "" && it.ContentDescriptor.Kind != "song") {
					continue
				}
				seen[id] = true
				t := Track{ID: id, Title: it.Title, Artist: it.ArtistName, DurMs: it.Duration,
					Explicit: it.ShowExplicitBadge, Cover: amArt(it.Artwork.Dictionary.URL), Index: len(f.Tracks)}
				if len(it.TertiaryLinks) > 0 {
					t.Album = it.TertiaryLinks[0].Title
				}
				f.Tracks = append(f.Tracks, t)
			}
		}
	}
	if f.Name == "" {
		f.Name = "Apple Music playlist"
	}
	if len(f.Tracks) == 0 {
		return nil, errors.New("no songs found (is the playlist public / shared?)")
	}
	if expected > len(f.Tracks) {
		f.Warning = fmt.Sprintf("Apple Music only shows %d of %d songs publicly; the rest cannot be synced.", len(f.Tracks), expected)
	}
	return f, nil
}

type itunesResult struct {
	WrapperType          string
	Kind                 string
	TrackID              int64 `json:"trackId"`
	TrackName            string
	ArtistName           string
	CollectionName       string
	CollectionArtistName string
	ArtworkURL100        string `json:"artworkUrl100"`
	ReleaseDate          string
	TrackExplicitness    string
	DiscCount            int
	DiscNumber           int
	TrackCount           int
	TrackNumber          int
	TrackTimeMillis      int
	PrimaryGenreName     string
}

func (r itunesResult) apply(t *Track, overwriteNames bool) {
	if overwriteNames || t.Title == "" {
		t.Title = r.TrackName
		t.Artist = r.ArtistName
	}
	t.Album = r.CollectionName
	t.AlbumArtist = r.CollectionArtistName
	if t.AlbumArtist == "" {
		t.AlbumArtist = r.ArtistName
	}
	t.TrackNo, t.TrackCount = r.TrackNumber, r.TrackCount
	t.DiscNo, t.DiscCount = r.DiscNumber, r.DiscCount
	if len(r.ReleaseDate) >= 4 {
		t.Year = r.ReleaseDate[:4]
	}
	t.Genre = r.PrimaryGenreName
	if r.ArtworkURL100 != "" {
		t.Cover = strings.Replace(r.ArtworkURL100, "100x100bb", coverSize+"bb", 1)
	}
	if r.TrackExplicitness == "explicit" {
		t.Explicit = true
	}
	if t.DurMs == 0 {
		t.DurMs = r.TrackTimeMillis
	}
}

// iTunes allows roughly 20 requests per minute.
var itunesTick = time.NewTicker(3100 * time.Millisecond)

func itunesGet(u string) ([]itunesResult, error) {
	for attempt := 0; attempt < 4; attempt++ {
		<-itunesTick.C
		req, _ := http.NewRequest("GET", u, nil)
		req.Header.Set("User-Agent", userAgent)
		resp, err := client.Do(req)
		if err != nil {
			time.Sleep(3 * time.Second)
			continue
		}
		b, _ := io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode == 403 || resp.StatusCode == 429 || resp.StatusCode >= 500 {
			time.Sleep(time.Duration(15*(attempt+1)) * time.Second)
			continue
		}
		var res struct{ Results []itunesResult }
		if err := json.Unmarshal(b, &res); err != nil {
			return nil, err
		}
		return res.Results, nil
	}
	return nil, errors.New("iTunes API unavailable")
}

func enrichApple(ts []*Track, storefront string) {
	for i := 0; i < len(ts); i += 150 {
		end := min(i+150, len(ts))
		ids := make([]string, 0, end-i)
		for _, t := range ts[i:end] {
			ids = append(ids, t.ID)
		}
		res, err := itunesGet("https://itunes.apple.com/lookup?entity=song&country=" + storefront + "&id=" + strings.Join(ids, ","))
		if err != nil {
			logf("metadata lookup failed: %v", err)
			continue
		}
		byID := map[string]itunesResult{}
		for _, r := range res {
			if r.WrapperType == "track" {
				byID[strconv.FormatInt(r.TrackID, 10)] = r
			}
		}
		for _, t := range ts[i:end] {
			if r, ok := byID[t.ID]; ok {
				r.apply(t, false)
			}
		}
	}
}

// enrichSearch finds album/track number/year/genre/cover for tracks from
// Spotify or YouTube via the public iTunes search API.
func enrichSearch(t *Track, fromYouTube bool) {
	q := firstArtist(t.Artist) + " " + coreTitle(t.Title)
	res, err := itunesGet("https://itunes.apple.com/search?entity=song&limit=15&country=us&term=" + url.QueryEscape(q))
	if err != nil || len(res) == 0 {
		return
	}
	best, bestScore := -1, 0.0
	for i, r := range res {
		if r.Kind != "song" {
			continue
		}
		s := 2*similarity(t.Title, r.TrackName) + 1.5*artistMatch(t.Artist, r.ArtistName)
		if t.DurMs > 0 && r.TrackTimeMillis > 0 {
			d := math.Abs(float64(t.DurMs-r.TrackTimeMillis)) / 1000
			switch {
			case d <= 3:
				s += 1.5
			case d <= 8:
				s += 0.8
			case d > 25:
				s -= 1.5
			}
		}
		if t.Explicit == (r.TrackExplicitness == "explicit") {
			s += 0.3
		}
		if r.TrackExplicitness == "explicit" {
			s += 0.1
		}
		if strings.Contains(strings.ToLower(r.CollectionName), "karaoke") || strings.Contains(strings.ToLower(r.ArtistName), "karaoke") {
			s -= 3
		}
		if s > bestScore {
			best, bestScore = i, s
		}
	}
	if best < 0 || bestScore < 3.4 {
		return
	}
	res[best].apply(t, fromYouTube)
}

// --- Deezer: fast public metadata API (no key, parallel friendly)

type dzTrack struct {
	ID             int64
	Title          string
	Duration       int
	ExplicitLyrics bool   `json:"explicit_lyrics"`
	TrackPosition  int    `json:"track_position"`
	DiskNumber     int    `json:"disk_number"`
	ReleaseDate    string `json:"release_date"`
	Artist         struct{ Name string }
	Contributors   []struct{ Name string }
	Album          struct {
		ID       int64
		Title    string
		CoverBig string `json:"cover_big"`
	}
}

type dzAlbum struct {
	NbTracks    int    `json:"nb_tracks"`
	ReleaseDate string `json:"release_date"`
	Artist      struct{ Name string }
	Genres      struct{ Data []struct{ Name string } }
}

var (
	deezerTick = time.NewTicker(110 * time.Millisecond) // Deezer allows 50 requests / 5 s
	dzAlbums   = map[int64]*dzAlbum{}
	dzMu       sync.Mutex
)

func deezerGet(path string, v any) error {
	<-deezerTick.C
	b, err := httpGet("https://api.deezer.com"+path, nil)
	if err != nil {
		return err
	}
	var e struct{ Error *struct{ Message string } }
	if json.Unmarshal(b, &e) == nil && e.Error != nil {
		return errors.New("deezer: " + e.Error.Message)
	}
	return json.Unmarshal(b, v)
}

func deezerAlbum(id int64) *dzAlbum {
	dzMu.Lock()
	a, ok := dzAlbums[id]
	dzMu.Unlock()
	if ok {
		return a
	}
	a = &dzAlbum{}
	if deezerGet(fmt.Sprintf("/album/%d", id), a) != nil {
		a = &dzAlbum{}
	}
	dzMu.Lock()
	dzAlbums[id] = a
	dzMu.Unlock()
	return a
}

// enrichDeezer fills album, track number, year, genre and a 500x500 cover.
func enrichDeezer(t *Track, fromYouTube bool) bool {
	var res struct{ Data []dzTrack }
	titles := []string{coreTitle(t.Title)}
	if st := stripParens(titles[0]); st != titles[0] && st != "" {
		titles = append(titles, st)
	}
	for _, title := range titles {
		res.Data = nil
		if deezerGet("/search?limit=15&q="+url.QueryEscape(firstArtist(t.Artist)+" "+title), &res) == nil && len(res.Data) > 0 {
			if ok := pickDeezer(t, res.Data, fromYouTube); ok {
				return true
			}
		}
	}
	return false
}

func pickDeezer(t *Track, cands []dzTrack, fromYouTube bool) bool {
	res := struct{ Data []dzTrack }{cands}
	best, bestScore := -1, 0.0
	for i, r := range res.Data {
		sim := max(similarity(t.Title, r.Title), similarity(stripParens(t.Title), stripParens(r.Title)))
		s := 2*sim + 1.5*artistMatch(t.Artist, r.Artist.Name)
		if t.DurMs > 0 && r.Duration > 0 {
			d := math.Abs(float64(t.DurMs)/1000 - float64(r.Duration))
			switch {
			case d <= 3:
				s += 1.5
			case d <= 8:
				s += 0.8
			case d > 25:
				s -= 1.5
			}
		}
		if t.Explicit == r.ExplicitLyrics {
			s += 0.3
		}
		if r.ExplicitLyrics {
			s += 0.1
		}
		if containsWord(strings.ToLower(r.Album.Title+" "+r.Artist.Name), "karaoke") {
			s -= 3
		}
		if s > bestScore {
			best, bestScore = i, s
		}
	}
	if best < 0 || bestScore < 3.4 {
		return false
	}
	tr := res.Data[best]
	var full dzTrack
	if deezerGet(fmt.Sprintf("/track/%d", tr.ID), &full) == nil && full.ID != 0 {
		tr = full
	}
	al := deezerAlbum(tr.Album.ID)
	if fromYouTube || t.Title == "" {
		t.Title = tr.Title
		t.Artist = tr.Artist.Name
		if len(tr.Contributors) > 1 {
			names := make([]string, 0, len(tr.Contributors))
			for _, c := range tr.Contributors {
				names = append(names, c.Name)
			}
			t.Artist = strings.Join(names, ", ")
		}
	}
	t.Album = tr.Album.Title
	t.AlbumArtist = al.Artist.Name
	if t.AlbumArtist == "" {
		t.AlbumArtist = tr.Artist.Name
	}
	t.TrackNo, t.TrackCount, t.DiscNo = tr.TrackPosition, al.NbTracks, tr.DiskNumber
	date := tr.ReleaseDate
	if date == "" {
		date = al.ReleaseDate
	}
	if len(date) >= 4 {
		t.Year = date[:4]
	}
	if len(al.Genres.Data) > 0 {
		t.Genre = al.Genres.Data[0].Name
	}
	if tr.Album.CoverBig != "" {
		t.Cover = tr.Album.CoverBig
	}
	if tr.ExplicitLyrics {
		t.Explicit = true
	}
	if t.DurMs == 0 {
		t.DurMs = tr.Duration * 1000
	}
	return true
}

// --- Spotify: public embed page

func fetchSpotify(u string) (*fetched, error) {
	p, err := url.Parse(u)
	if err != nil {
		return nil, err
	}
	parts := strings.Split(strings.Trim(p.Path, "/"), "/")
	kind, id := "", ""
	for i := 0; i+1 < len(parts); i++ {
		if parts[i] == "playlist" || parts[i] == "album" {
			kind, id = parts[i], parts[i+1]
		}
	}
	if id == "" {
		return nil, errors.New("not a Spotify playlist or album link")
	}
	page, err := httpGet("https://open.spotify.com/embed/"+kind+"/"+id, nil)
	if err != nil {
		return nil, err
	}
	js, err := extractScript(page, "__NEXT_DATA__")
	if err != nil {
		return nil, err
	}
	var d struct {
		Props struct {
			PageProps struct {
				State struct {
					Data struct {
						Entity struct {
							Name      string
							CoverArt  struct{ Sources []struct{ URL string } }
							TrackList []struct {
								URI        string
								Title      string
								Subtitle   string
								IsExplicit bool
								Duration   int
							}
						}
					}
				}
			}
		}
	}
	if err := json.Unmarshal(js, &d); err != nil {
		return nil, fmt.Errorf("spotify page: %v", err)
	}
	e := d.Props.PageProps.State.Data.Entity
	f := &fetched{Name: e.Name}
	if len(e.CoverArt.Sources) > 0 {
		f.Cover = e.CoverArt.Sources[0].URL
	}
	seen := map[string]bool{}
	for _, t := range e.TrackList {
		tid := strings.TrimPrefix(t.URI, "spotify:track:")
		if tid == "" || seen[tid] || !strings.HasPrefix(t.URI, "spotify:track:") {
			continue
		}
		seen[tid] = true
		artist := strings.ReplaceAll(t.Subtitle, " ", " ")
		f.Tracks = append(f.Tracks, Track{ID: tid, Title: t.Title, Artist: artist, DurMs: t.Duration,
			Explicit: t.IsExplicit, Cover: f.Cover, Index: len(f.Tracks)})
	}
	if len(f.Tracks) == 0 {
		return nil, errors.New("no songs found (is the playlist public?)")
	}
	if len(f.Tracks) >= 100 && kind == "playlist" {
		f.Warning = "Spotify only shares the first 100 songs of a playlist publicly; songs after that are not synced."
	}
	return f, nil
}

// --- YouTube / YouTube Music: yt-dlp flat playlist

func fetchYouTube(u string) (*fetched, error) {
	if err := waitTools(); err != nil {
		return nil, err
	}
	out, err := runTool(tools.ytdlp, append(append([]string{}, ytdlpPre...), "--flat-playlist", "-J", "--no-warnings", "--", u)...)
	if err != nil {
		return nil, fmt.Errorf("yt-dlp: %v", err)
	}
	var d struct {
		Title      string
		Thumbnails []struct{ URL string }
		Entries    []struct {
			ID         string
			Title      string
			Channel    string
			Uploader   string
			Duration   float64
			Thumbnails []struct{ URL string }
		}
	}
	if err := json.Unmarshal(out, &d); err != nil {
		return nil, fmt.Errorf("yt-dlp output: %v", err)
	}
	f := &fetched{Name: d.Title}
	if n := len(d.Thumbnails); n > 0 {
		f.Cover = ytCover(d.Thumbnails[n-1].URL)
	}
	seen := map[string]bool{}
	for _, e := range d.Entries {
		if e.ID == "" || seen[e.ID] || e.Title == "[Deleted video]" || e.Title == "[Private video]" {
			continue
		}
		seen[e.ID] = true
		artist := e.Channel
		if artist == "" {
			artist = e.Uploader
		}
		title := e.Title
		if strings.HasSuffix(artist, " - Topic") {
			artist = strings.TrimSuffix(artist, " - Topic")
		} else if a, t, ok := cutDash(title); ok {
			artist, title = a, t
		}
		title = cleanVideoTitle(title)
		t := Track{ID: e.ID, YTID: e.ID, Title: title, Artist: artist, DurMs: int(e.Duration * 1000), Index: len(f.Tracks)}
		t.Cover = "https://i.ytimg.com/vi/" + e.ID + "/hq720.jpg"
		if f.Cover == "" {
			f.Cover = t.Cover
		}
		f.Tracks = append(f.Tracks, t)
	}
	if len(f.Tracks) == 0 {
		return nil, errors.New("no videos found in playlist")
	}
	if strings.HasSuffix(f.Cover, "/hq720.jpg") && !urlExists(f.Cover) {
		f.Cover = strings.TrimSuffix(f.Cover, "hq720.jpg") + "mqdefault.jpg"
	}
	return f, nil
}

var reYTThumb = regexp.MustCompile(`^https://i\d?\.ytimg\.com/vi(?:_webp)?/([\w-]{11})/`)

// ytCover swaps YouTube's 4:3 preview images (black bars, often squeezed) for
// the widescreen one, which crops cleanly to a square.
func ytCover(u string) string {
	if m := reYTThumb.FindStringSubmatch(u); m != nil {
		return "https://i.ytimg.com/vi/" + m[1] + "/hq720.jpg"
	}
	return u
}

var reVideoJunk = regexp.MustCompile(`(?i)\s*[\(\[](official[^\)\]]*|[^\)\]]*lyrics?( video)?|audio|hd|hq|4k|mv|m/v|visuali[sz]er|video|clip officiel|videoclip)[\)\]]`)

// cutDash splits "Artist - Title" on a hyphen, en dash or em dash.
func cutDash(s string) (string, string, bool) {
	for _, d := range []string{" - ", " – ", " — "} {
		if a, t, ok := strings.Cut(s, d); ok && strings.TrimSpace(a) != "" && strings.TrimSpace(t) != "" {
			return strings.TrimSpace(a), strings.TrimSpace(t), true
		}
	}
	return "", "", false
}

var reParens = regexp.MustCompile(`\s*[\(\[][^\)\]]*[\)\]]`)

// stripParens removes every (…) and […] part: "Umbrella (Orange Version)" -> "Umbrella".
func stripParens(s string) string { return strings.TrimSpace(reParens.ReplaceAllString(s, "")) }

func cleanVideoTitle(s string) string { return strings.TrimSpace(reVideoJunk.ReplaceAllString(s, "")) }

// ---------------------------------------------------------------- YouTube Music search & matching

type ytResult struct {
	ID       string
	Title    string
	Artist   string
	Album    string
	Dur      int // seconds
	Explicit bool
	Video    bool
}

const (
	ytmSongs  = "EgWKAQIIAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D"
	ytmVideos = "EgWKAQIQAWoQEAMQBBAJEAoQBRAREBAQFQ%3D%3D"
)

func ytmSearch(q, params string) ([]ytResult, error) {
	body := fmt.Sprintf(`{"context":{"client":{"clientName":"WEB_REMIX","clientVersion":"1.20241106.01.00","hl":"en","gl":"US"}},"query":%q,"params":%q}`, q, mustUnescape(params))
	var out []byte
	var err error
	for attempt := 0; attempt < 3; attempt++ {
		req, _ := http.NewRequest("POST", "https://music.youtube.com/youtubei/v1/search?prettyPrint=false", strings.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("User-Agent", userAgent)
		req.Header.Set("Origin", "https://music.youtube.com")
		var resp *http.Response
		resp, err = client.Do(req)
		if err != nil {
			time.Sleep(2 * time.Second)
			continue
		}
		out, err = io.ReadAll(resp.Body)
		resp.Body.Close()
		if resp.StatusCode != 200 {
			err = fmt.Errorf("YouTube Music search HTTP %d", resp.StatusCode)
			time.Sleep(3 * time.Second)
			continue
		}
		break
	}
	if err != nil {
		return nil, err
	}
	var root any
	if err := json.Unmarshal(out, &root); err != nil {
		return nil, err
	}
	var res []ytResult
	for _, it := range findKey(root, "musicResponsiveListItemRenderer", nil) {
		m, ok := it.(map[string]any)
		if !ok {
			continue
		}
		var cols []string
		if fc, ok := m["flexColumns"].([]any); ok {
			for _, c := range fc {
				var sb strings.Builder
				for _, r := range findKey(c, "runs", nil) {
					if runs, ok := r.([]any); ok {
						for _, run := range runs {
							if rm, ok := run.(map[string]any); ok {
								s, _ := rm["text"].(string)
								sb.WriteString(s)
							}
						}
					}
					break
				}
				cols = append(cols, sb.String())
			}
		}
		if len(cols) < 2 {
			continue
		}
		r := ytResult{Title: cols[0]}
		if pd, ok := m["playlistItemData"].(map[string]any); ok {
			r.ID, _ = pd["videoId"].(string)
		}
		if r.ID == "" {
			if v := findKey(m, "videoId", nil); len(v) > 0 {
				r.ID, _ = v[0].(string)
			}
		}
		if r.ID == "" {
			continue
		}
		parts := strings.Split(cols[1], " • ")
		var meta []string
		for _, p := range parts {
			p = strings.TrimSpace(p)
			switch p {
			case "Song":
				continue
			case "Video":
				r.Video = true
				continue
			}
			meta = append(meta, p)
		}
		if len(meta) > 0 {
			r.Artist = meta[0]
			if d := parseDur(meta[len(meta)-1]); d > 0 {
				r.Dur = d
				meta = meta[:len(meta)-1]
			}
			if len(meta) > 1 && !strings.Contains(meta[len(meta)-1], "views") {
				r.Album = meta[len(meta)-1]
			}
		}
		b, _ := json.Marshal(m["badges"])
		r.Explicit = bytes.Contains(b, []byte("MUSIC_EXPLICIT_BADGE"))
		if params == ytmVideos {
			r.Video = true
		}
		res = append(res, r)
	}
	return res, nil
}

func mustUnescape(s string) string { u, _ := url.QueryUnescape(s); return u }

func findKey(o any, key string, out []any) []any {
	switch v := o.(type) {
	case map[string]any:
		for k, x := range v {
			if k == key {
				out = append(out, x)
			} else {
				out = findKey(x, key, out)
			}
		}
	case []any:
		for _, x := range v {
			out = findKey(x, key, out)
		}
	}
	return out
}

func parseDur(s string) int {
	parts := strings.Split(s, ":")
	if len(parts) < 2 || len(parts) > 3 {
		return 0
	}
	t := 0
	for _, p := range parts {
		n, err := strconv.Atoi(p)
		if err != nil {
			return 0
		}
		t = t*60 + n
	}
	return t
}

var badWords = []string{"clean", "radio edit", "censored", "instrumental", "karaoke", "cover", "remix", "live",
	"sped up", "slowed", "nightcore", "8d", "reverb", "acoustic", "extended", "edit", "a cappella", "acapella", "bass boosted", "tribute"}

func scoreResult(t *Track, r ytResult) float64 {
	best := scoreOne(t, r)
	// Video titles are often "Artist - Title" (or the other way round) from an
	// uploader whose channel name is not the artist.
	if r.Video {
		if a, ti, ok := cutDash(r.Title); ok {
			ti = cleanVideoTitle(ti)
			for _, alt := range [][2]string{{a, ti}, {ti, cleanVideoTitle(a)}} {
				v := r
				v.Artist, v.Title = alt[0], alt[1]
				best = math.Max(best, scoreOne(t, v))
			}
		}
	}
	return best
}

func scoreOne(t *Track, r ytResult) float64 {
	sim := similarity(t.Title, r.Title)
	// "Lose Yourself (From "8 Mile")" is the same song as "Lose Yourself"
	if a, b := stripParens(t.Title), stripParens(r.Title); a != "" && b != "" {
		sim = math.Max(sim, 0.9*similarity(a, b))
	}
	s := 2*sim + 1.5*artistMatch(t.Artist, r.Artist)
	if sim < 0.5 { // a different song by the same artist with a similar length
		s -= 2
	}
	if t.DurMs > 0 && r.Dur > 0 {
		d := math.Abs(float64(t.DurMs)/1000 - float64(r.Dur))
		switch {
		case d <= 3:
			s += 1.5
		case d <= 7:
			s += 0.9
		case d <= 15:
			s += 0.2
		case d <= 30:
			s -= 0.5
		default:
			s -= 2
		}
	}
	// never pick a censored version when an explicit one exists (unless the
	// user asked for clean versions)
	clean := cur().Clean
	switch {
	case clean && r.Explicit:
		s -= 0.8
	case clean && t.Explicit:
		s += 0.6 // a result without the badge is likely the clean one
	case r.Explicit:
		s += 0.6
	case t.Explicit:
		s -= 0.8
	}
	lt, lr := strings.ToLower(t.Title+" "+t.Album), strings.ToLower(r.Title)
	for _, w := range badWords {
		if clean && (w == "clean" || w == "censored" || w == "radio edit") {
			continue
		}
		if containsWord(lr, w) && !containsWord(lt, w) {
			s -= 1.5
		}
	}
	if r.Video {
		s -= 0.4
	}
	return s
}

func containsWord(s, w string) bool {
	i := strings.Index(s, w)
	for i >= 0 {
		before := i == 0 || !isAlnum(rune(s[i-1]))
		after := i+len(w) >= len(s) || !isAlnum(rune(s[i+len(w)]))
		if before && after {
			return true
		}
		j := strings.Index(s[i+1:], w)
		if j < 0 {
			break
		}
		i += 1 + j
	}
	return false
}

func isAlnum(r rune) bool { return unicode.IsLetter(r) || unicode.IsDigit(r) }

func matchYouTube(t *Track) (ytResult, error) {
	q := firstArtist(t.Artist) + " " + coreTitle(t.Title)
	best, bestScore := ytResult{}, -99.0
	try := func(q, params string) error {
		rs, err := ytmSearch(q, params)
		for _, r := range rs {
			if s := scoreResult(t, r); s > bestScore {
				best, bestScore = r, s
			}
		}
		return err
	}
	if err := try(q, ytmSongs); err != nil {
		return ytResult{}, err
	}
	// The top results can miss the right version (e.g. only the short edit of a
	// 6-minute original). Naming the album usually brings it up.
	if alb := albumHint(t); bestScore < 3.5 && alb != "" {
		try(q+" "+alb, ytmSongs)
	}
	if bestScore < 3.5 {
		try(q, ytmVideos)
	}
	if best.ID == "" || bestScore < 1.5 {
		return ytResult{}, errors.New("no matching song found on YouTube")
	}
	return best, nil
}

var reAlbumKind = regexp.MustCompile(`(?i)\s+-\s+(single|ep)$`)

// albumHint is the album name worth adding to a search, or "".
func albumHint(t *Track) string {
	a := strings.TrimSpace(reAlbumKind.ReplaceAllString(t.Album, ""))
	if a == "" || similarity(a, t.Title) == 1 && !strings.Contains(strings.ToLower(t.Album), "single") {
		return ""
	}
	return a
}

// ---------------------------------------------------------------- string similarity

var (
	reFeat    = regexp.MustCompile(`(?i)\s*[\(\[]\s*(feat\.?|ft\.?|featuring|with)\s[^\)\]]*[\)\]]`)
	reFeatEnd = regexp.MustCompile(`(?i)\s+(feat\.?|ft\.?|featuring)\s.*$`)
	reRemast  = regexp.MustCompile(`(?i)\s*([\(\[][^\)\]]*remaster[^\)\]]*[\)\]]|\s-\s.*remaster.*$)`)
	reNonWord = regexp.MustCompile(`[^\p{L}\p{N}]+`)
)

func coreTitle(s string) string {
	s = reFeat.ReplaceAllString(s, "")
	s = reFeatEnd.ReplaceAllString(s, "")
	s = reRemast.ReplaceAllString(s, "")
	return strings.TrimSpace(s)
}

func firstArtist(s string) string {
	for _, sep := range []string{", ", " & ", " x ", " feat. ", " ft. ", " and "} {
		if a, _, ok := strings.Cut(s, sep); ok {
			s = a
		}
	}
	return strings.TrimSpace(s)
}

func tokens(s string) []string {
	return strings.Fields(reNonWord.ReplaceAllString(strings.ToLower(s), " "))
}

// similarity returns 0..1 (token overlap of the core titles).
func similarity(a, b string) float64 {
	ta, tb := tokens(coreTitle(a)), tokens(coreTitle(b))
	if len(ta) == 0 || len(tb) == 0 {
		return 0
	}
	if strings.Join(ta, " ") == strings.Join(tb, " ") {
		return 1
	}
	set := map[string]int{}
	for _, t := range ta {
		set[t] |= 1
	}
	for _, t := range tb {
		set[t] |= 2
	}
	both := 0
	for _, v := range set {
		if v == 3 {
			both++
		}
	}
	return float64(both) / float64(len(set))
}

func artistMatch(want, got string) float64 {
	w, g := strings.Join(tokens(firstArtist(want)), " "), strings.Join(tokens(got), " ")
	if w == "" || g == "" {
		return 0
	}
	if strings.Contains(" "+g+" ", " "+w+" ") {
		return 1
	}
	return similarity(want, got) * 0.8
}

// ---------------------------------------------------------------- check & sync

// The manifest (which files mp3mkr made) is kept in the config folder, keyed by
// the music folder's path, so the music folder holds nothing but songs.
func manifestPath(dir string) string {
	if a, err := filepath.Abs(dir); err == nil {
		dir = a
	}
	h := sha256.Sum256([]byte(filepath.Clean(dir)))
	return filepath.Join(manDir, hex.EncodeToString(h[:8])+".json")
}

func oldManifestPath(dir string) string { return filepath.Join(dir, ".mp3mkr.json") }

func loadManifest(dir string) *Manifest {
	m := &Manifest{Tracks: map[string]MEntry{}}
	b, err := os.ReadFile(manifestPath(dir))
	if err != nil { // older versions kept it inside the music folder
		b, err = os.ReadFile(oldManifestPath(dir))
	}
	if err == nil {
		json.Unmarshal(b, m)
		if m.Tracks == nil {
			m.Tracks = map[string]MEntry{}
		}
	}
	return m
}

func saveManifest(dir string, m *Manifest) {
	m.Folder = dir
	b, _ := json.MarshalIndent(m, "", " ")
	if writeAtomic(manifestPath(dir), b) == nil {
		os.Remove(oldManifestPath(dir))
	}
}

func deleteManifest(dir string) {
	os.Remove(manifestPath(dir))
	os.Remove(oldManifestPath(dir))
}

func setState(p *Playlist, fn func(p *Playlist)) {
	mu.Lock()
	fn(p)
	mu.Unlock()
	pushState()
}

// ensureDir picks the subfolder name once, on first successful fetch.
func ensureDir(p *Playlist, name string) {
	if p.Dir != "" {
		return
	}
	base := sanitize(name)
	if base == "" {
		base = "Playlist"
	}
	dir := base
	for i := 2; ; i++ {
		used := false
		for _, q := range cfg.Playlists {
			if q != p && q.Root == p.Root && strings.EqualFold(q.Dir, dir) {
				used = true
			}
			if q != p && q.Dir == "." && strings.EqualFold(q.Root, filepath.Join(p.Root, dir)) {
				used = true // another playlist puts its songs straight into that folder
			}
		}
		if !used {
			break
		}
		dir = fmt.Sprintf("%s (%d)", base, i)
	}
	p.Dir = dir
}

func diff(dir string, tracks []Track, man *Manifest) (added []Track, removed []string) {
	want := map[string]bool{}
	for _, t := range tracks {
		want[t.ID] = true
		e, ok := man.Tracks[t.ID]
		if !ok {
			added = append(added, t)
		} else if st, err := os.Stat(filepath.Join(dir, e.File)); err != nil || st.Size() < 16<<10 {
			added = append(added, t) // missing, or cut off (an MP3 is never this small)
		}
	}
	for id := range man.Tracks {
		if !want[id] {
			removed = append(removed, id)
		}
	}
	return
}

func checkPlaylist(p *Playlist) {
	mu.Lock()
	if p.State != "" {
		mu.Unlock()
		return
	}
	p.State = "checking"
	mu.Unlock()
	pushState()
	f, err := fetchPlaylist(p)
	mu.Lock()
	defer func() { mu.Unlock(); pushState() }()
	p.State = ""
	p.Checked = time.Now()
	if err != nil {
		p.Error = err.Error()
		logf("%s: check failed: %v", p.Name, err)
		saveConfig()
		return
	}
	p.Error = ""
	p.Name, p.Cover, p.Total, p.Warning = f.Name, f.Cover, len(f.Tracks), f.Warning
	ensureDir(p, f.Name)
	dir := filepath.Join(p.Root, p.Dir)
	man := loadManifest(dir)
	added, removed := diff(dir, f.Tracks, man)
	p.Added, p.Removed = len(added), len(removed)
	p.Pending, p.Gone = nil, nil
	for i, t := range added {
		if i == 100 {
			break
		}
		p.Pending = append(p.Pending, t.Artist+" - "+t.Title)
	}
	for i, id := range removed {
		if i == 100 {
			break
		}
		e := man.Tracks[id]
		p.Gone = append(p.Gone, e.Artist+" - "+e.Title)
	}
	p.Synced = len(man.Tracks) - len(removed)
	saveConfig()
	logf("Checked %s (%s): %d songs, %d on disk, %d new, %d removed", p.Name, svcName(p.Service), len(f.Tracks), p.Synced, len(added), len(removed))
}

// syncRun holds the state of one sync: progress, speed and ETA bookkeeping.
type syncRun struct {
	p       *Playlist
	dir     string
	man     *Manifest
	mu      sync.Mutex
	used    map[string]bool
	failed  []string
	speeds  map[string]dlStat
	flow    []flowEv // recent downloaded data (last speedWindow)
	sizes   []float64
	start   time.Time
	done    int
	todo    int
	covers  map[string][]byte
	tmp     string
	retries bool
	total   int    // songs in the playlist (for "01 Title" names)
	name    string // playlist name (for file name patterns)

	// pause
	paused   bool
	resume   chan struct{} // closed when the pause ends
	pausedAt time.Time
	procs    map[*exec.Cmd]bool // running downloads
	halted   map[*exec.Cmd]bool // stopped by a pause: their songs go back in the queue
}

type dlStat struct {
	speed float64
	at    time.Time
	bytes float64 // downloaded so far
}

// flowEv is a piece of downloaded data, for the average speed.
const speedWindow = 10 * time.Second

type flowEv struct {
	at    time.Time
	bytes float64
}

type encJob struct {
	t    *Track
	path string
}

func syncPlaylist(p *Playlist) {
	setState(p, func(p *Playlist) {
		p.State, p.Phase, p.Progress = "syncing", "Reading playlist", ""
		p.Done, p.Todo, p.Speed, p.ETA, p.FinishAt = 0, 0, 0, 0, 0
	})
	defer setState(p, func(p *Playlist) {
		p.State, p.Phase, p.Progress = "", "", ""
		p.Speed, p.ETA, p.FinishAt = 0, 0, 0
		saveConfig()
	})

	if err := waitTools(); err != nil {
		setState(p, func(p *Playlist) { p.Error = err.Error() })
		return
	}
	setState(p, func(p *Playlist) {
		p.Phase, p.Progress, p.Done, p.Todo = "Reading playlist", "Getting the song list from "+svcName(p.Service), 0, 0
	})
	t0 := time.Now()
	logf("Sync %s: step 1 of 3, reading the playlist from %s", p.Name, svcName(p.Service))
	f, err := fetchPlaylist(p)
	if err != nil {
		setState(p, func(p *Playlist) { p.Error = err.Error() })
		logf("%s: %v", p.Name, err)
		return
	}
	mu.Lock()
	p.Error = ""
	p.Name, p.Cover, p.Total, p.Warning = f.Name, f.Cover, len(f.Tracks), f.Warning
	ensureDir(p, f.Name)
	dir := filepath.Join(p.Root, p.Dir)
	mu.Unlock()
	if err := os.MkdirAll(dir, 0o755); err != nil {
		setState(p, func(p *Playlist) { p.Error = err.Error() })
		return
	}
	// leftovers from a sync that was killed halfway
	for _, pat := range []string{".partial-*.mp3", ".mp3mkr-rename-*.tmp"} {
		if m, _ := filepath.Glob(filepath.Join(dir, pat)); m != nil {
			for _, f := range m {
				os.Remove(f)
			}
		}
	}
	man := loadManifest(dir)
	man.URL = p.URL
	added, removed := diff(dir, f.Tracks, man)
	logf("Syncing %s: %d new, %d removed", f.Name, len(added), len(removed))
	if len(added) == 0 && len(removed) == 0 {
		hub.send("toast", fmt.Sprintf("%s: all %d songs are there", f.Name, len(f.Tracks)))
	}

	keep := cur().KeepRemoved
	for _, id := range removed {
		e := man.Tracks[id]
		if keep { // the file stays and becomes the user's; mp3mkr forgets it
			logf("  kept %s (left the playlist)", strings.TrimSuffix(e.File, ".mp3"))
			delete(man.Tracks, id)
			continue
		}
		if err := os.Remove(filepath.Join(dir, e.File)); err == nil || os.IsNotExist(err) {
			logf("  − %s", strings.TrimSuffix(e.File, ".mp3"))
			delete(man.Tracks, id)
		}
	}
	redo := map[string]bool{}
	for _, t := range added {
		redo[t.ID] = true
	}
	renameMu.Lock()
	used := renameToTitles(dir, f.Tracks, man, redo, f.Name)
	renameMu.Unlock()
	if p.Dir != "." {
		os.Remove(filepath.Join(dir, sanitize(p.Dir)+".m3u8")) // older versions wrote one
	}
	saveManifest(dir, man)

	r := &syncRun{p: p, dir: dir, man: man, used: used, speeds: map[string]dlStat{}, covers: map[string][]byte{}, total: len(f.Tracks), name: f.Name}
	r.register()
	defer r.unregister()

	if len(added) > 0 {
		todo := make([]*Track, len(added))
		for i := range added {
			todo[i] = &added[i]
		}
		logf("Sync %s: step 2 of 3, finding %d song(s) on YouTube", f.Name, len(todo))
		matched := r.findSongs(todo)
		if len(matched) > 0 {
			logf("Sync %s: step 3 of 3, downloading %d song(s), %d at a time (%s)", f.Name, len(matched), cur().workers(), qualityText())
			r.tmp, _ = os.MkdirTemp("", "mp3mkr-")
			stop := r.startMeter()
			failed := r.downloadAll(matched, cur().workers())
			if len(failed) > 0 { // YouTube often fails transiently (403); one more round
				logf("  retrying %d song(s)…", len(failed))
				time.Sleep(5 * time.Second)
				r.retries = true
				failed = r.downloadAll(failed, 2)
			}
			stop()
			os.RemoveAll(r.tmp)
			for _, t := range failed {
				r.failed = append(r.failed, t.Artist+" - "+t.Title+": "+t.err)
				logf("  ✗ %s - %s: %s", t.Artist, t.Title, t.err)
			}
		}
	}

	renameMu.Lock()
	renameToTitles(dir, f.Tracks, man, nil, f.Name) // the pattern may have changed meanwhile
	renameMu.Unlock()
	man.Order = man.Order[:0]
	for _, t := range f.Tracks {
		if _, ok := man.Tracks[t.ID]; ok {
			man.Order = append(man.Order, t.ID)
		}
	}
	saveManifest(dir, man)
	mu.Lock()
	p.Failed = r.failed
	p.Pending, p.Gone = nil, nil
	p.Synced = len(man.Tracks)
	p.Added = len(r.failed)
	p.Removed = 0
	p.LastSync = time.Now()
	p.Checked = time.Now()
	mu.Unlock()
	logf("Finished %s in %s: %d songs in %s, %d failed", f.Name, time.Since(t0).Round(time.Second), len(man.Tracks), dir, len(r.failed))
	mediaScan(dir)
}

// findSongs fills in metadata and finds each song on YouTube, in parallel.
func (r *syncRun) findSongs(todo []*Track) []*Track {
	p := r.p
	setState(p, func(p *Playlist) { p.Phase = "Finding songs"; p.Done, p.Todo = 0, len(todo) })
	if p.Service == "apple" {
		enrichApple(todo, appleStorefront(p.URL))
	}
	var out []*Track
	jobs := make(chan *Track)
	var wg sync.WaitGroup
	for w := 0; w < 8; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for t := range jobs {
				r.waitResume()
				if p.Service != "apple" {
					yt := p.Service == "youtube"
					if !enrichDeezer(t, yt) {
						enrichSearch(t, yt)
					}
				}
				var err error
				var m ytResult
				if t.YTID == "" {
					if m, err = matchYouTube(t); err == nil {
						t.YTID = m.ID
					}
				}
				r.mu.Lock()
				if err != nil {
					r.failed = append(r.failed, t.Artist+" - "+t.Title+": "+err.Error())
					logf("  ✗ %s - %s: %v", t.Artist, t.Title, err)
				} else {
					out = append(out, t)
					if m.ID != "" {
						kind := "song"
						if m.Video {
							kind = "video"
						}
						if m.Explicit {
							kind += ", explicit"
						}
						logf("  found %s - %s (%s) → YouTube %s: \"%s\" by %s (%s, %s) youtu.be/%s",
							t.Artist, t.Title, mmss(t.DurMs/1000), kind, m.Title, m.Artist, mmss(m.Dur), durDiff(t.DurMs/1000, m.Dur), m.ID)
					} else {
						logf("  found %s - %s (%s) → youtu.be/%s", t.Artist, t.Title, mmss(t.DurMs/1000), t.YTID)
					}
				}
				r.mu.Unlock()
				setState(p, func(p *Playlist) { p.Done++; p.Progress = "Found " + t.Artist + " - " + t.Title })
			}
		}()
	}
	for _, t := range todo {
		jobs <- t
	}
	close(jobs)
	wg.Wait()
	sort.Slice(out, func(i, j int) bool { return out[i].Index < out[j].Index })
	return out
}

// startMeter publishes download speed, time left and finish time once a second.
func (r *syncRun) startMeter() func() {
	r.mu.Lock()
	r.start = time.Now()
	r.mu.Unlock()
	stop := make(chan struct{})
	go func() {
		tk := time.NewTicker(time.Second)
		defer tk.Stop()
		var eta float64
		for {
			select {
			case <-stop:
				return
			case <-tk.C:
			}
			r.mu.Lock()
			if r.paused {
				r.mu.Unlock()
				eta = 0
				continue
			}
			for id, s := range r.speeds {
				if time.Since(s.at) > 30*time.Second {
					delete(r.speeds, id)
				}
			}
			// Songs download in bursts with pauses in between (finding the
			// next video), so show the average over the last seconds.
			cut := 0
			for cut < len(r.flow) && time.Since(r.flow[cut].at) > speedWindow {
				cut++
			}
			r.flow = r.flow[cut:]
			sum := 0.0
			for _, f := range r.flow {
				sum += f.bytes
			}
			span := min(speedWindow, time.Since(r.start)).Seconds()
			speed := 0.0
			if span >= 1 {
				speed = sum / span
			}
			remaining := float64(r.todo - r.done)
			elapsed := time.Since(r.start).Seconds()
			var est float64
			switch {
			case remaining <= 0:
				est = 0
			case r.done >= 3:
				est = elapsed / float64(r.done) * remaining
			case speed > 0:
				avg := 4.5e6
				if len(r.sizes) > 0 {
					avg = 0
					for _, s := range r.sizes {
						avg += s
					}
					avg /= float64(len(r.sizes))
				}
				est = remaining*avg/speed + remaining*3/float64(cur().workers())
			}
			r.mu.Unlock()
			if eta == 0 || est == 0 {
				eta = est
			} else {
				eta = 0.8*eta + 0.2*est // smooth out jumps
			}
			setState(r.p, func(p *Playlist) {
				p.Speed = speed
				p.ETA = int(eta)
				if eta > 0 {
					p.FinishAt = time.Now().Add(time.Duration(eta) * time.Second).UnixMilli()
				} else {
					p.FinishAt = 0
				}
			})
		}
	}()
	return func() { close(stop) }
}

// downloadAll downloads tracks with long-running yt-dlp processes (one per
// batch, so start-up cost is paid once per batch) and encodes finished files
// in parallel. It returns the tracks that failed.
func (r *syncRun) downloadAll(tracks []*Track, procs int) []*Track {
	phase := "Downloading"
	if r.retries {
		phase = "Retrying"
	}
	r.mu.Lock()
	r.todo, r.done, r.start = len(tracks), 0, time.Now()
	r.mu.Unlock()
	setState(r.p, func(p *Playlist) {
		p.Phase, p.Progress = phase, "Starting the downloads"
		p.Done, p.Todo = 0, len(tracks)
	})

	encQ := make(chan encJob, 64)
	var encWG sync.WaitGroup
	for i := 0; i < max(2, min(runtime.NumCPU(), 6)); i++ {
		encWG.Add(1)
		go func() {
			defer encWG.Done()
			for j := range encQ {
				r.finish(j)
			}
		}()
	}

	// a queue rather than a channel: a pause puts stopped batches back in front
	const batchSize = 6
	var queue [][]*Track
	for i := 0; i < len(tracks); i += batchSize {
		queue = append(queue, tracks[i:min(i+batchSize, len(tracks))])
	}
	var failed []*Track
	var qmu sync.Mutex
	qc := sync.NewCond(&qmu)
	inflight := 0
	var dlWG sync.WaitGroup
	for w := 0; w < procs; w++ {
		dlWG.Add(1)
		go func() {
			defer dlWG.Done()
			for {
				r.waitResume()
				qmu.Lock()
				for len(queue) == 0 && inflight > 0 {
					qc.Wait()
				}
				if len(queue) == 0 {
					qmu.Unlock()
					return
				}
				b := queue[0]
				queue = queue[1:]
				inflight++
				qmu.Unlock()
				bad, again := r.runBatch(b, encQ)
				qmu.Lock()
				inflight--
				failed = append(failed, bad...)
				if len(again) > 0 {
					queue = append([][]*Track{again}, queue...)
				}
				qc.Broadcast()
				qmu.Unlock()
			}
		}()
	}
	dlWG.Wait()
	close(encQ)
	encWG.Wait()

	// encoding failures are reported through t.err as well
	for _, t := range tracks {
		if t.err != "" && !t.ok && !containsTrack(failed, t) {
			failed = append(failed, t)
		}
	}
	var keep []*Track
	for _, t := range failed {
		if !t.ok {
			keep = append(keep, t)
		}
	}
	return keep
}

func containsTrack(ts []*Track, t *Track) bool {
	for _, x := range ts {
		if x == t {
			return true
		}
	}
	return false
}

var reYtErr = regexp.MustCompile(`^ERROR: \[[^\]]+\] ([\w-]{11}): (.*)$`)

// runBatch returns the songs that failed and the songs a pause stopped.
func (r *syncRun) runBatch(batch []*Track, encQ chan<- encJob) (failed, again []*Track) {
	byID := map[string][]*Track{}
	var urls strings.Builder
	for _, t := range batch {
		if len(byID[t.YTID]) == 0 {
			urls.WriteString("https://music.youtube.com/watch?v=" + t.YTID + "\n")
		}
		byID[t.YTID] = append(byID[t.YTID], t)
	}
	list, err := os.CreateTemp(r.tmp, "batch-*.txt")
	if err != nil {
		for _, t := range batch {
			t.err = err.Error()
		}
		return batch, nil
	}
	list.WriteString(urls.String())
	list.Close()

	cmd := exec.Command(tools.ytdlp, "-f", "bestaudio/best", "--no-playlist", "--no-warnings", "-i",
		"--no-part", "--retries", "5", "--fragment-retries", "5", "--newline", "--progress", "--no-simulate",
		"--progress-template", "download:MP3MKR|P|%(info.id)s|%(progress.downloaded_bytes)s|%(progress.total_bytes,progress.total_bytes_estimate)s|%(progress.speed)s",
		"--print", "after_move:MP3MKR|D|%(id)s|%(filepath)s",
		"-o", filepath.Join(r.tmp, "%(id)s.%(ext)s"), "-a", list.Name())
	if len(ytdlpPre) > 0 {
		cmd.Args = append(append([]string{cmd.Args[0]}, ytdlpPre...), cmd.Args[1:]...)
	}
	cmd.Env = toolEnv()
	hideWindow(cmd)
	ownGroup(cmd)
	stdout, _ := cmd.StdoutPipe()
	stderr, _ := cmd.StderrPipe()
	if err := cmd.Start(); err != nil {
		for _, t := range batch {
			t.err = err.Error()
		}
		return batch, nil
	}
	r.trackProc(cmd, true)
	got := map[string]bool{}
	errs := map[string]string{}
	var lastErr string
	var lmu sync.Mutex
	handle := func(line string) {
		line = strings.TrimSpace(line)
		if rest, ok := strings.CutPrefix(line, "MP3MKR|"); ok {
			parts := strings.Split(rest, "|")
			switch {
			case parts[0] == "P" && len(parts) >= 5:
				sp, _ := strconv.ParseFloat(parts[4], 64)
				got, _ := strconv.ParseFloat(parts[2], 64)
				r.mu.Lock()
				if d := got - r.speeds[parts[1]].bytes; d > 0 && !r.paused {
					r.flow = append(r.flow, flowEv{time.Now(), d})
				}
				r.speeds[parts[1]] = dlStat{speed: sp, at: time.Now(), bytes: got}
				r.mu.Unlock()
			case parts[0] == "D" && len(parts) >= 3:
				id, path := parts[1], strings.Join(parts[2:], "|")
				lmu.Lock()
				got[id] = true
				lmu.Unlock()
				r.mu.Lock()
				delete(r.speeds, id)
				if st, err := os.Stat(path); err == nil {
					r.sizes = append(r.sizes, float64(st.Size()))
					logf("  ↓ downloaded youtu.be/%s (%s, %s)", id, mb(float64(st.Size())), strings.TrimPrefix(filepath.Ext(path), "."))
				}
				r.mu.Unlock()
				for _, t := range byID[id] {
					encQ <- encJob{t: t, path: path}
				}
			}
			return
		}
		if m := reYtErr.FindStringSubmatch(line); m != nil {
			lmu.Lock()
			errs[m[1]] = html.UnescapeString(m[2])
			lmu.Unlock()
		} else if strings.HasPrefix(line, "ERROR:") {
			lmu.Lock()
			lastErr = strings.TrimPrefix(line, "ERROR: ")
			lmu.Unlock()
		}
	}
	var rw sync.WaitGroup
	for _, rd := range []io.Reader{stdout, stderr} {
		rw.Add(1)
		go func(rd io.Reader) {
			defer rw.Done()
			sc := bufio.NewScanner(rd)
			sc.Buffer(make([]byte, 64<<10), 1<<20)
			for sc.Scan() {
				handle(sc.Text())
			}
		}(rd)
	}
	rw.Wait()
	cmd.Wait()
	r.trackProc(cmd, false)
	halted := r.wasHalted(cmd)

	for id, ts := range byID {
		if got[id] {
			continue
		}
		if halted {
			r.dropPartial(id)
			r.mu.Lock()
			delete(r.speeds, id)
			r.mu.Unlock()
			again = append(again, ts...)
			continue
		}
		msg := errs[id]
		if msg == "" {
			msg = lastErr
		}
		if msg == "" {
			msg = "download failed"
		}
		for _, t := range ts {
			t.err = "download: " + msg
			failed = append(failed, t)
		}
	}
	r.mu.Lock()
	r.done += len(failed)
	r.mu.Unlock()
	sort.Slice(again, func(i, j int) bool { return again[i].Index < again[j].Index })
	r.publish("")
	return failed, again
}

func (r *syncRun) publish(name string) {
	r.mu.Lock()
	done, todo := r.done, r.todo
	r.mu.Unlock()
	setState(r.p, func(p *Playlist) {
		p.Done, p.Todo = done, todo
		if name != "" {
			p.Progress = "Saved " + name
		}
	})
}

func (r *syncRun) cover(u string) []byte {
	if u == "" {
		return nil
	}
	r.mu.Lock()
	b, ok := r.covers[u]
	r.mu.Unlock()
	if ok {
		return b
	}
	b, err := httpGet(u, nil)
	if (err != nil || len(b) < 100) && strings.HasSuffix(u, "/hq720.jpg") {
		b, err = httpGet(strings.TrimSuffix(u, "hq720.jpg")+"mqdefault.jpg", nil) // older videos: smaller, but no bars
	}
	if err != nil || len(b) < 100 {
		b = nil
	}
	r.mu.Lock()
	r.covers[u] = b
	r.mu.Unlock()
	return b
}

// finish encodes one downloaded file into the playlist folder.
func (r *syncRun) finish(j encJob) {
	t := j.t
	name := fileArtist(t) + " - " + t.Title
	defer os.Remove(j.path)
	defer func() {
		r.mu.Lock()
		r.done++
		r.mu.Unlock()
		r.publish(name)
	}()
	coverPath := ""
	if b := r.cover(t.Cover); b != nil {
		coverPath = j.path + ".cover"
		if os.WriteFile(coverPath, b, 0o644) != nil {
			coverPath = ""
		}
		defer os.Remove(coverPath)
	}
	r.mu.Lock()
	file := uniqueName(sanitize(fileBase(trackInfo(t, r.total, r.name))), r.used)
	r.used[strings.ToLower(file)] = true
	old, hadOld := r.man.Tracks[t.ID]
	r.mu.Unlock()
	if hadOld && old.File != file {
		os.Remove(filepath.Join(r.dir, old.File))
	}
	if err := encodeMP3(t, j.path, coverPath, filepath.Join(r.dir, file), t.YTID); err != nil {
		r.mu.Lock()
		delete(r.used, strings.ToLower(file))
		r.mu.Unlock()
		t.err = err.Error()
		return
	}
	t.ok = true
	t.err = ""
	r.mu.Lock()
	e := MEntry{File: file, Title: t.Title, Artist: t.Artist, Dur: t.DurMs / 1000, YT: t.YTID, Tagged: true}
	mergeMeta(&e, t)
	r.man.Tracks[t.ID] = e
	saveManifest(r.dir, r.man)
	r.mu.Unlock()
	size := ""
	if st, err := os.Stat(filepath.Join(r.dir, file)); err == nil {
		size = ", " + mb(float64(st.Size()))
	}
	cov := "no cover"
	if coverPath != "" {
		cov = fmt.Sprintf("cover %dpx", cur().coverPx())
	}
	logf("  + %s → %s (%s%s)", name, file, cov, size)
	hub.send("saved", pileSong{P: r.p.ID, File: file, Title: t.Title, Artist: t.Artist, Key: albumKey(t.Album, t.AlbumArtist, t.Artist, t.Title)})
}

func uniqueName(base string, used map[string]bool) string {
	if base == "" {
		base = "Unknown"
	}
	name := base + ".mp3"
	for i := 2; used[strings.ToLower(name)]; i++ {
		name = fmt.Sprintf("%s (%d).mp3", base, i)
	}
	return name
}

var reserved = map[string]bool{"CON": true, "PRN": true, "AUX": true, "NUL": true,
	"COM1": true, "COM2": true, "COM3": true, "COM4": true, "LPT1": true, "LPT2": true, "LPT3": true}

// sanitize makes a name safe for FAT32/exFAT/NTFS and every OS.
func sanitize(s string) string {
	var b strings.Builder
	for _, r := range s {
		switch {
		case r < 32 || r == 0x7f:
		case strings.ContainsRune(`<>:"/\|?*`, r):
			if r == ':' || r == '/' || r == '\\' || r == '|' {
				b.WriteString("-")
			}
		default:
			b.WriteRune(r)
		}
	}
	out := strings.Join(strings.Fields(b.String()), " ")
	for len(out) > 120 {
		rs := []rune(out)
		out = string(rs[:len(rs)-1])
	}
	out = strings.TrimRight(out, ". ")
	if reserved[strings.ToUpper(out)] {
		out = "_" + out
	}
	return out
}

// fileBase is a song's file name (without .mp3) from the chosen pattern.
func fileBase(in nameInfo) string {
	return expandName(cur().Naming, in)
}

// renameAll applies a new file name style to every idle playlist.
var (
	renameMu   sync.Mutex  // one rename pass at a time: two at once lose track of files
	renameMore atomic.Bool // the pattern changed again while renaming
)

// renameAll renames every playlist's files to the current pattern. Calls
// while a pass runs are folded into one more pass afterwards.
func renameAll() {
	renameMore.Store(true)
	for renameMore.Load() && renameMu.TryLock() {
		renamePass()
		renameMu.Unlock()
	}
}

func renamePass() {
	for renameMore.Swap(false) {
		mu.Lock()
		var list []*Playlist
		for _, p := range cfg.Playlists {
			if p.Dir != "" {
				list = append(list, p)
			}
		}
		mu.Unlock()
		for _, p := range list {
			mu.Lock()
			idle, dir, name := p.State == "", filepath.Join(p.Root, p.Dir), p.Name
			mu.Unlock()
			if !idle {
				continue // a running sync renames at its end
			}
			man := loadManifest(dir)
			if len(man.Tracks) == 0 {
				continue
			}
			tracks := make([]Track, len(man.Order))
			for i, id := range man.Order {
				tracks[i] = Track{ID: id}
			}
			renameToTitles(dir, tracks, man, nil, name)
			saveManifest(dir, man)
			mediaScan(dir)
		}
	}
}

// renameToTitles gives every file mp3mkr made its name in the chosen style
// (by default "Title.mp3"; the rest lives in the tags), renaming files from
// older versions in place.
// It returns the set of names in use (lower case) for new downloads.
func renameToTitles(dir string, tracks []Track, man *Manifest, redo map[string]bool, playlist string) map[string]bool {
	used := map[string]bool{}
	ours := map[string]bool{}
	for _, e := range man.Tracks {
		ours[strings.ToLower(e.File)] = true
	}
	if ents, err := os.ReadDir(dir); err == nil {
		for _, de := range ents { // never take the name of a file we did not make
			if !ours[strings.ToLower(de.Name())] {
				used[strings.ToLower(de.Name())] = true
			}
		}
	}
	order := []string{}
	seen := map[string]bool{}
	pos := map[string]int{}
	for i, t := range tracks {
		if pos[t.ID] == 0 {
			pos[t.ID] = i + 1
		}
		if e, ok := man.Tracks[t.ID]; ok && t.Title != "" {
			mergeMeta(&e, &tracks[i])
			man.Tracks[t.ID] = e
		}
	}
	for _, t := range tracks {
		if _, ok := man.Tracks[t.ID]; ok && !redo[t.ID] && !seen[t.ID] {
			seen[t.ID] = true
			order = append(order, t.ID)
		}
	}
	for id := range man.Tracks { // files not in the playlist order (should not happen)
		if !seen[id] && !redo[id] {
			order = append(order, id)
		}
	}
	type mv struct{ id, from, tmp, to string }
	var moves []mv
	for _, id := range order {
		e := man.Tracks[id]
		fillFromTags(&e, filepath.Join(dir, e.File))
		man.Tracks[id] = e
		want := uniqueName(sanitize(fileBase(entryInfo(e, pos[id], len(tracks), playlist))), used)
		used[strings.ToLower(want)] = true
		if want != e.File {
			moves = append(moves, mv{id, e.File, fmt.Sprintf(".mp3mkr-rename-%d.tmp", len(moves)), want})
		}
	}
	// two steps so names can be swapped safely
	for i := range moves {
		if os.Rename(filepath.Join(dir, moves[i].from), filepath.Join(dir, moves[i].tmp)) != nil {
			moves[i].tmp = ""
			e := man.Tracks[moves[i].id]
			used[strings.ToLower(e.File)] = true
		}
	}
	n := 0
	for _, m := range moves {
		if m.tmp == "" {
			continue
		}
		e := man.Tracks[m.id]
		_, taken := os.Lstat(filepath.Join(dir, m.to)) // a file that could not be moved away keeps its name
		if taken != nil && os.Rename(filepath.Join(dir, m.tmp), filepath.Join(dir, m.to)) == nil {
			e.File = m.to
			n++
		} else if os.Rename(filepath.Join(dir, m.tmp), filepath.Join(dir, m.from)) != nil {
			e.File = m.tmp
		}
		man.Tracks[m.id] = e
	}
	if n > 0 {
		logf("  renamed %d file(s)", n)
	}
	return used
}

// ---------------------------------------------------------------- download & tag

// encodeMP3 converts audio to MP3 V0 with ID3v2.3 tags and a 500x500 baseline JPEG cover.
func encodeMP3(t *Track, audio, cover, out, tag string) error {
	st := cur()
	args := []string{"-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i", audio}
	if cover != "" {
		args = append(args, "-i", cover, "-map", "0:a:0", "-map", "1:v:0",
			"-c:v", "mjpeg", "-q:v", "2", "-pix_fmt", "yuvj420p",
			"-vf", fmt.Sprintf("crop='min(iw,ih)':'min(iw,ih)',scale=%[1]d:%[1]d:flags=lanczos", st.coverPx()),
			"-disposition:v", "attached_pic",
			"-metadata:s:v", "title=Album cover", "-metadata:s:v", "comment=Cover (front)")
	} else {
		args = append(args, "-map", "0:a:0")
	}
	if st.Quality == "" {
		args = append(args, "-c:a", "libmp3lame", "-q:a", "0")
	} else {
		args = append(args, "-c:a", "libmp3lame", "-b:a", st.Quality+"k")
	}
	args = append(args, "-ar", "44100", "-map_metadata", "-1",
		"-id3v2_version", "3", "-write_id3v1", "1")
	meta := func(k, v string) {
		if v != "" {
			args = append(args, "-metadata", k+"="+v)
		}
	}
	meta("title", t.Title)
	meta("artist", t.Artist)
	meta("album", t.Album)
	meta("album_artist", t.AlbumArtist)
	if t.TrackNo > 0 {
		if t.TrackCount > 0 {
			meta("track", fmt.Sprintf("%d/%d", t.TrackNo, t.TrackCount))
		} else {
			meta("track", strconv.Itoa(t.TrackNo))
		}
	}
	if t.DiscNo > 0 {
		if t.DiscCount > 0 {
			meta("disc", fmt.Sprintf("%d/%d", t.DiscNo, t.DiscCount))
		} else {
			meta("disc", strconv.Itoa(t.DiscNo))
		}
	}
	meta("date", t.Year)
	meta("genre", t.Genre)
	if t.Explicit {
		meta("ITUNESADVISORY", "1")
	}
	partial := filepath.Join(filepath.Dir(out), ".partial-"+tag+".mp3")
	args = append(args, "-f", "mp3", partial)
	if _, err := runTool(tools.ffmpeg, args...); err != nil {
		os.Remove(partial)
		return fmt.Errorf("convert: %v", err)
	}
	return os.Rename(partial, out)
}

func runTool(bin string, args ...string) ([]byte, error) {
	cmd := exec.Command(bin, args...)
	cmd.Env = toolEnv()
	hideWindow(cmd)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	out, err := cmd.Output()
	if err != nil {
		msg := strings.TrimSpace(stderr.String())
		if i := strings.LastIndex(msg, "\n"); i >= 0 {
			msg = msg[i+1:]
		}
		if msg == "" {
			msg = err.Error()
		}
		return out, errors.New(html.UnescapeString(strings.TrimPrefix(msg, "ERROR: ")))
	}
	return out, nil
}

// ---------------------------------------------------------------- external tools

func exe(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}

func setToolStatus(s string) {
	toolsMu.Lock()
	tools.status = s
	toolsMu.Unlock()
	pushState()
}

func waitTools() error {
	<-toolsRdy
	toolsMu.Lock()
	defer toolsMu.Unlock()
	if tools.err != "" {
		return errors.New(tools.err)
	}
	return nil
}

func setupTools() {
	defer close(toolsRdy)
	fail := func(err error) {
		toolsMu.Lock()
		tools.err = err.Error()
		tools.status = ""
		toolsMu.Unlock()
		logf("setup failed: %v", err)
		pushState()
	}
	// testing hook: use given tools instead of the built-in ones
	if y, f := os.Getenv("MP3MKR_YTDLP"), os.Getenv("MP3MKR_FFMPEG"); y != "" && f != "" {
		toolsMu.Lock()
		tools.ytdlp, tools.ffmpeg, tools.ready = y, f, true
		toolsMu.Unlock()
		toolDirs = []string{filepath.Dir(y)}
		pushState()
		return
	}
	if appMode() {
		if err := setupApp(); err != nil {
			fail(err)
		}
		return
	}
	if bundleFS != nil {
		if err := setupBundle(); err != nil {
			fail(fmt.Errorf("could not unpack built-in tools: %v", err))
			return
		}
		return
	}
	yt, err := ensureYtdlp()
	if err != nil {
		fail(fmt.Errorf("could not download yt-dlp: %v", err))
		return
	}
	ff := filepath.Join(binDir, exe("ffmpeg"))
	if _, err := os.Stat(ff); err != nil {
		if p, err := exec.LookPath("ffmpeg"); err == nil {
			ff = p
		} else if err := fetchFFmpeg(ff); err != nil {
			fail(fmt.Errorf("could not download ffmpeg: %v", err))
			return
		}
	}
	// JavaScript runtime that yt-dlp needs for YouTube
	if _, err := exec.LookPath("deno"); err != nil {
		if _, err := os.Stat(filepath.Join(binDir, exe("deno"))); err != nil {
			if err := fetchDeno(filepath.Join(binDir, exe("deno"))); err != nil {
				logf("could not download deno (YouTube downloads may fail): %v", err)
			}
		}
	}
	toolsMu.Lock()
	tools.ytdlp, tools.ffmpeg, tools.ready, tools.status = yt, ff, true, ""
	toolsMu.Unlock()
	pushState()
}

func download(u, dest, label string) error {
	req, _ := http.NewRequest("GET", u, nil)
	req.Header.Set("User-Agent", userAgent)
	c := &http.Client{} // no timeout: large files
	resp, err := c.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	if resp.StatusCode != 200 {
		return fmt.Errorf("HTTP %d", resp.StatusCode)
	}
	f, err := os.Create(dest + ".download")
	if err != nil {
		return err
	}
	total := resp.ContentLength
	var n int64
	buf := make([]byte, 256<<10)
	last := time.Now()
	for {
		k, rerr := resp.Body.Read(buf)
		if k > 0 {
			if _, err := f.Write(buf[:k]); err != nil {
				f.Close()
				return err
			}
			n += int64(k)
			if time.Since(last) > 300*time.Millisecond {
				last = time.Now()
				if total > 0 {
					setToolStatus(fmt.Sprintf("First start: downloading %s… %d%%", label, n*100/total))
				} else {
					setToolStatus(fmt.Sprintf("First start: downloading %s… %d MB", label, n>>20))
				}
			}
		}
		if rerr == io.EOF {
			break
		}
		if rerr != nil {
			f.Close()
			return rerr
		}
	}
	f.Close()
	return os.Rename(dest+".download", dest)
}

// yt-dlp is installed as its "onedir" build: it starts much faster than the
// single-file build, which unpacks itself to a temp folder on every launch.
func ytdlpDir() string { return filepath.Join(binDir, "yt-dlp-app") }

func findYtdlpExe(dir string) string {
	ents, _ := os.ReadDir(dir)
	for _, e := range ents {
		if !e.IsDir() && strings.HasPrefix(e.Name(), "yt-dlp") {
			return filepath.Join(dir, e.Name())
		}
	}
	return ""
}

func isMusl() bool {
	m, _ := filepath.Glob("/lib/ld-musl-*.so.1")
	return len(m) > 0
}

func ytdlpAsset() string {
	musl := runtime.GOOS == "linux" && isMusl()
	switch runtime.GOOS + "/" + runtime.GOARCH {
	case "linux/amd64":
		if musl {
			return "yt-dlp_musllinux.zip"
		}
		return "yt-dlp_linux.zip"
	case "linux/arm64":
		if musl {
			return "yt-dlp_musllinux_aarch64.zip"
		}
		return "yt-dlp_linux_aarch64.zip"
	case "linux/arm":
		return "yt-dlp_linux_armv7l.zip"
	case "windows/amd64":
		return "yt-dlp_win.zip"
	case "windows/arm64":
		return "yt-dlp_win_arm64.zip"
	case "windows/386":
		return "yt-dlp_win_x86.zip"
	case "darwin/amd64", "darwin/arm64":
		return "yt-dlp_macos.zip"
	}
	return ""
}

func latestYtdlpTag() string {
	b, err := httpGet("https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest", map[string]string{"Accept": "application/vnd.github+json"})
	if err != nil {
		return ""
	}
	var r struct {
		TagName string `json:"tag_name"`
	}
	json.Unmarshal(b, &r)
	return r.TagName
}

func ensureYtdlp() (string, error) {
	if have := findYtdlpExe(ytdlpDir()); have != "" {
		mu.Lock()
		stale, cur := time.Since(cfg.YtdlpUpd) > 24*time.Hour, cfg.YtdlpVer
		mu.Unlock()
		if stale {
			if tag := latestYtdlpTag(); tag != "" && tag != cur {
				setToolStatus("Updating yt-dlp to " + tag + "…")
				if err := installYtdlp(tag); err != nil {
					logf("yt-dlp update failed: %v", err)
				}
			}
			mu.Lock()
			cfg.YtdlpUpd = time.Now()
			saveConfig()
			mu.Unlock()
		}
		return findYtdlpExe(ytdlpDir()), nil
	}
	if p, err := exec.LookPath("yt-dlp"); err == nil {
		return p, nil
	}
	old := filepath.Join(binDir, exe("yt-dlp")) // single-file build from older versions
	if err := installYtdlp(latestYtdlpTag()); err != nil {
		if _, e := os.Stat(old); e == nil {
			return old, nil
		}
		return "", err
	}
	os.Remove(old)
	return findYtdlpExe(ytdlpDir()), nil
}

func installYtdlp(tag string) error {
	asset := ytdlpAsset()
	if asset == "" {
		return errors.New("unsupported platform; install yt-dlp manually")
	}
	archive := filepath.Join(binDir, "yt-dlp.zip")
	defer os.Remove(archive)
	if err := download("https://github.com/yt-dlp/yt-dlp/releases/latest/download/"+asset, archive, "yt-dlp"); err != nil {
		return err
	}
	setToolStatus("Unpacking yt-dlp…")
	dir := ytdlpDir()
	os.RemoveAll(dir + ".new")
	if err := unzipAll(archive, dir+".new"); err != nil {
		return err
	}
	if findYtdlpExe(dir+".new") == "" {
		return errors.New("yt-dlp not found in archive")
	}
	os.RemoveAll(dir)
	if err := os.Rename(dir+".new", dir); err != nil {
		return err
	}
	mu.Lock()
	cfg.YtdlpVer, cfg.YtdlpUpd = tag, time.Now()
	saveConfig()
	mu.Unlock()
	return nil
}

func unzipAll(archive, dest string) error {
	z, err := zip.OpenReader(archive)
	if err != nil {
		return err
	}
	defer z.Close()
	root, _ := filepath.Abs(dest)
	for _, f := range z.File {
		p := filepath.Join(root, filepath.FromSlash(f.Name))
		if p != root && !strings.HasPrefix(p, root+string(filepath.Separator)) {
			return fmt.Errorf("bad path in archive: %s", f.Name)
		}
		mode := f.Mode()
		if mode.IsDir() {
			os.MkdirAll(p, 0o755)
			continue
		}
		os.MkdirAll(filepath.Dir(p), 0o755)
		rc, err := f.Open()
		if err != nil {
			return err
		}
		if mode&os.ModeSymlink != 0 {
			target, _ := io.ReadAll(rc)
			rc.Close()
			os.Symlink(string(target), p)
			continue
		}
		perm := mode.Perm() | 0o600
		if strings.HasSuffix(f.Name, ".exe") || mode.Perm()&0o111 != 0 {
			perm |= 0o755
		}
		out, err := os.OpenFile(p, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, perm)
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

func fetchFFmpeg(dest string) error {
	tmp, err := os.MkdirTemp("", "mp3mkr-ff")
	if err != nil {
		return err
	}
	defer os.RemoveAll(tmp)
	arch := runtime.GOOS + "/" + runtime.GOARCH
	switch arch {
	case "linux/amd64", "linux/arm64":
		a := map[string]string{"linux/amd64": "linux64", "linux/arm64": "linuxarm64"}[arch]
		archive := filepath.Join(tmp, "ff.tar.xz")
		if err := download("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-"+a+"-gpl.tar.xz", archive, "ffmpeg"); err != nil {
			return err
		}
		setToolStatus("Unpacking ffmpeg…")
		if out, err := exec.Command("tar", "-xJf", archive, "-C", tmp).CombinedOutput(); err != nil {
			return fmt.Errorf("tar: %v %s", err, out)
		}
		return moveFound(tmp, "ffmpeg", dest)
	case "windows/amd64", "windows/arm64":
		archive := filepath.Join(tmp, "ff.zip")
		if err := download("https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip", archive, "ffmpeg"); err != nil {
			return err
		}
		setToolStatus("Unpacking ffmpeg…")
		return unzipOne(archive, "ffmpeg.exe", dest)
	case "darwin/amd64", "darwin/arm64":
		archive := filepath.Join(tmp, "ff.zip")
		a := map[string]string{"darwin/amd64": "amd64", "darwin/arm64": "arm64"}[arch]
		err := download("https://ffmpeg.martin-riedl.de/redirect/latest/macos/"+a+"/release/ffmpeg.zip", archive, "ffmpeg")
		if err != nil {
			if err = download("https://evermeet.cx/ffmpeg/getrelease/zip", archive, "ffmpeg"); err != nil {
				return err
			}
		}
		setToolStatus("Unpacking ffmpeg…")
		return unzipOne(archive, "ffmpeg", dest)
	}
	return errors.New("unsupported platform; install ffmpeg manually")
}

func fetchDeno(dest string) error {
	triple := map[string]string{
		"linux/amd64": "x86_64-unknown-linux-gnu", "linux/arm64": "aarch64-unknown-linux-gnu",
		"windows/amd64": "x86_64-pc-windows-msvc", "darwin/amd64": "x86_64-apple-darwin", "darwin/arm64": "aarch64-apple-darwin",
	}[runtime.GOOS+"/"+runtime.GOARCH]
	if triple == "" {
		return errors.New("unsupported platform")
	}
	archive := dest + ".zip"
	defer os.Remove(archive)
	if err := download("https://github.com/denoland/deno/releases/latest/download/deno-"+triple+".zip", archive, "JavaScript runtime (deno)"); err != nil {
		return err
	}
	return unzipOne(archive, exe("deno"), dest)
}

func moveFound(root, name, dest string) error {
	var found string
	filepath.WalkDir(root, func(p string, d os.DirEntry, err error) error {
		if err == nil && !d.IsDir() && d.Name() == name && found == "" {
			found = p
		}
		return nil
	})
	if found == "" {
		return fmt.Errorf("%s not found in archive", name)
	}
	if err := copyFile(found, dest); err != nil {
		return err
	}
	return os.Chmod(dest, 0o755)
}

func copyFile(src, dst string) error {
	in, err := os.Open(src)
	if err != nil {
		return err
	}
	defer in.Close()
	out, err := os.Create(dst + ".tmp")
	if err != nil {
		return err
	}
	if _, err := io.Copy(out, in); err != nil {
		out.Close()
		return err
	}
	out.Close()
	return os.Rename(dst+".tmp", dst)
}

func unzipOne(archive, name, dest string) error {
	z, err := zip.OpenReader(archive)
	if err != nil {
		return err
	}
	defer z.Close()
	for _, f := range z.File {
		if filepath.Base(f.Name) == name && !f.FileInfo().IsDir() {
			r, err := f.Open()
			if err != nil {
				return err
			}
			out, err := os.Create(dest + ".tmp")
			if err != nil {
				r.Close()
				return err
			}
			_, err = io.Copy(out, r)
			r.Close()
			out.Close()
			if err != nil {
				return err
			}
			if err := os.Rename(dest+".tmp", dest); err != nil {
				return err
			}
			return os.Chmod(dest, 0o755)
		}
	}
	return fmt.Errorf("%s not found in archive", name)
}

// hideWindow stops helper programs from flashing console windows on Windows.
// Uses reflection so this single file builds on every OS.
func hideWindow(cmd *exec.Cmd) {
	if runtime.GOOS != "windows" {
		return
	}
	a := &syscall.SysProcAttr{}
	v := reflect.ValueOf(a).Elem()
	if f := v.FieldByName("HideWindow"); f.IsValid() {
		f.SetBool(true)
	}
	if f := v.FieldByName("CreationFlags"); f.IsValid() {
		f.SetUint(0x08000000) // CREATE_NO_WINDOW
	}
	cmd.SysProcAttr = a
}

func toolEnv() []string {
	dirs := append(append([]string{}, toolDirs...), binDir, os.Getenv("PATH"))
	return append(append(os.Environ(), appEnv...), "PATH="+strings.Join(dirs, string(os.PathListSeparator)))
}

// setupBundle unpacks the built-in helper programs once per app version
// into the cache folder, then uses them. yt-dlp still self-updates: a newer
// release is downloaded next to it and preferred.
func setupBundle() error {
	tagB, _ := fs.ReadFile(bundleFS, bundleDir+"/yt-dlp.tag")
	bundledTag := strings.TrimSpace(string(tagB))
	// version = hash of the embedded files, so a new build re-extracts
	h := sha256.New()
	for _, n := range []string{"tools.tar.xz"} {
		st, err := fs.Stat(bundleFS, bundleDir+"/"+n)
		if err != nil {
			return err
		}
		fmt.Fprintf(h, "%s:%d;", n, st.Size())
	}
	h.Write(tagB)
	ver := hex.EncodeToString(h.Sum(nil))[:12]
	dir := filepath.Join(binDir, "bundle-"+ver)

	if _, err := os.Stat(filepath.Join(dir, ".complete")); err != nil {
		setToolStatus("First start: unpacking built-in tools…")
		os.RemoveAll(dir)
		if err := os.MkdirAll(dir, 0o755); err != nil {
			return err
		}
		t0 := time.Now()
		if err := extractEmbeddedTarXz("tools.tar.xz", dir); err != nil {
			return err
		}
		logf("unpacked the built-in tools in %s", time.Since(t0).Round(100*time.Millisecond))
		os.WriteFile(filepath.Join(dir, ".complete"), []byte(bundledTag), 0o644)
		// clean up older bundles and tools downloaded by earlier versions
		old, _ := filepath.Glob(filepath.Join(binDir, "bundle-*"))
		for _, o := range old {
			if o != dir {
				os.RemoveAll(o)
			}
		}
		for _, n := range []string{"yt-dlp", "ffmpeg", "deno"} {
			os.Remove(filepath.Join(binDir, exe(n)))
		}
	}

	yt := findYtdlpExe(filepath.Join(dir, "yt-dlp"))
	if yt == "" {
		return errors.New("yt-dlp missing from bundle")
	}
	if newer := newerYtdlp(bundledTag); newer != "" {
		yt = newer
	}
	toolsMu.Lock()
	tools.ytdlp, tools.ffmpeg, tools.ready, tools.status = yt, filepath.Join(dir, exe("ffmpeg")), true, ""
	toolsMu.Unlock()
	toolDirs = []string{dir}
	pushState()
	return nil
}

// extractEmbeddedTarXz unpacks the built-in tools (yt-dlp folder, ffmpeg,
// deno), packed with xz because it is the smallest.
func extractEmbeddedTarXz(name, dest string) error {
	f, err := bundleFS.Open(bundleDir + "/" + name)
	if err != nil {
		return err
	}
	defer f.Close()
	return extractTarXz(f, dest)
}

// extractTarXz unpacks a .tar.xz into dest (files, folders and links that
// stay inside dest).
func extractTarXz(f io.Reader, dest string) error {
	xr, err := xz.NewReader(bufio.NewReaderSize(f, 1<<20))
	if err != nil {
		return err
	}
	tr := tar.NewReader(xr)
	root, _ := filepath.Abs(dest)
	for {
		h, err := tr.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		p := filepath.Join(root, filepath.FromSlash(h.Name))
		if p != root && !strings.HasPrefix(p, root+string(filepath.Separator)) {
			return fmt.Errorf("bad path in archive: %s", h.Name)
		}
		switch h.Typeflag {
		case tar.TypeDir:
			os.MkdirAll(p, 0o755)
		case tar.TypeSymlink:
			if t := filepath.Join(filepath.Dir(p), h.Linkname); !strings.HasPrefix(t, root+string(filepath.Separator)) {
				return fmt.Errorf("bad link in archive: %s", h.Name)
			}
			os.MkdirAll(filepath.Dir(p), 0o755)
			os.Symlink(h.Linkname, p)
		case tar.TypeReg:
			os.MkdirAll(filepath.Dir(p), 0o755)
			out, err := os.OpenFile(p, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, os.FileMode(h.Mode)&0o777|0o600)
			if err != nil {
				return err
			}
			if _, err := io.Copy(out, tr); err != nil {
				out.Close()
				return err
			}
			if err := out.Close(); err != nil {
				return err
			}
		}
	}
}

// newerYtdlp checks once a day for a yt-dlp release newer than the built-in
// one and installs it next to the app. Returns its path, or "" to use the
// built-in copy.
func newerYtdlp(bundledTag string) string {
	mu.Lock()
	stale, cur := time.Since(cfg.YtdlpUpd) > 24*time.Hour, cfg.YtdlpVer
	mu.Unlock()
	app := findYtdlpExe(ytdlpDir())
	if stale {
		if tag := latestYtdlpTag(); tag != "" && tag > bundledTag && (app == "" || tag != cur) {
			setToolStatus("Updating yt-dlp to " + tag + "…")
			if err := installYtdlp(tag); err != nil {
				logf("yt-dlp update failed: %v", err)
			} else {
				app, cur = findYtdlpExe(ytdlpDir()), tag
			}
		}
		mu.Lock()
		cfg.YtdlpUpd = time.Now()
		saveConfig()
		mu.Unlock()
	}
	if app != "" && cur > bundledTag {
		return app
	}
	if app != "" {
		os.RemoveAll(ytdlpDir()) // older than the built-in copy
	}
	return ""
}

// buildTag identifies this build, so starting a different version can
// replace a running one.
// liteMode: no helper programs built in; they go to the temp folder (lite.go).
var liteMode bool

// version is set by build.sh (-X main.version=1.3).
var version = "dev"

func buildTag() string {
	tagOnce.Do(func() {
		h := sha256.New()
		h.Write(uiHTML)
		if exe, err := os.Executable(); err == nil {
			if st, err := os.Stat(exe); err == nil {
				fmt.Fprintf(h, "%d %d", st.Size(), st.ModTime().UnixNano())
			}
		}
		tag = hex.EncodeToString(h.Sum(nil)[:6])
	})
	return tag
}

var (
	tagOnce sync.Once
	tag     string
)

// takeOver handles "port already in use": if the same build is running it is
// just opened; if another mp3mkr version is running (and idle) it is asked to
// quit so this one can start. Returns a nil listener when nothing else to do.
func takeOver(addr, uiURL string) (net.Listener, error) {
	c := &http.Client{Timeout: 3 * time.Second}
	r, err := c.Get(uiURL + "api/ping")
	if err != nil {
		return nil, fmt.Errorf("port in use by another program")
	}
	b, _ := io.ReadAll(r.Body)
	r.Body.Close()
	if string(b) != appName {
		return nil, fmt.Errorf("port in use by another program")
	}
	tag := ""
	if r, err := c.Get(uiURL + "api/version"); err == nil {
		if r.StatusCode == 200 {
			b, _ := io.ReadAll(r.Body)
			tag = string(b)
		}
		r.Body.Close()
	}
	if tag == buildTag() {
		fmt.Println("mp3mkr is already running:", uiURL)
		if !noBrowser {
			openBrowser(uiURL)
		}
		return nil, nil
	}
	if r, err := c.Get(uiURL + "api/state"); err == nil {
		b, _ := io.ReadAll(r.Body)
		r.Body.Close()
		if bytes.Contains(b, []byte(`"state":"syncing"`)) {
			fmt.Println("Another mp3mkr version is syncing right now; opening it instead:", uiURL)
			if !noBrowser {
				openBrowser(uiURL)
			}
			return nil, nil
		}
	}
	fmt.Println("Replacing the other running mp3mkr version…")
	req, _ := http.NewRequest("POST", uiURL+"api/quit", strings.NewReader("{}"))
	req.Header.Set("Content-Type", "application/json")
	if r, err := c.Do(req); err == nil {
		r.Body.Close()
	}
	for i := 0; i < 30; i++ {
		time.Sleep(200 * time.Millisecond)
		if ln, err := net.Listen("tcp", addr); err == nil {
			return ln, nil
		}
	}
	return nil, fmt.Errorf("the other mp3mkr did not stop")
}

func apiTracks(b map[string]any) (any, error) {
	id, _ := b["id"].(string)
	mu.Lock()
	p := findPlaylist(id)
	if p == nil {
		mu.Unlock()
		return nil, errors.New("unknown playlist")
	}
	dir := ""
	if p.Dir != "" {
		dir = filepath.Join(p.Root, p.Dir)
	}
	pending, gone, failed := p.Pending, p.Gone, p.Failed
	mu.Unlock()
	type row struct {
		Title  string `json:"title"`
		Artist string `json:"artist"`
		File   string `json:"file"`
		Dur    int    `json:"dur"`
	}
	var rows []row
	if dir != "" {
		man := loadManifest(dir)
		byFile := map[string]MEntry{}
		for _, e := range man.Tracks {
			if _, err := os.Stat(filepath.Join(dir, e.File)); err == nil { // only files really on disk
				byFile[e.File] = e
			}
		}
		seen := map[string]bool{}
		for _, id := range man.Order {
			if e, ok := man.Tracks[id]; ok {
				if _, on := byFile[e.File]; on && !seen[e.File] {
					seen[e.File] = true
					rows = append(rows, row{e.Title, e.Artist, e.File, e.Dur})
				}
			}
		}
		for _, e := range byFile {
			if !seen[e.File] {
				rows = append(rows, row{e.Title, e.Artist, e.File, e.Dur})
			}
		}
	}
	return map[string]any{"tracks": rows, "pending": pending, "gone": gone, "failed": failed, "path": dir}, nil
}

// fileArtist avoids "A, B - Song (feat. B)" file names: when the title
// already credits featured artists, only the main artist goes in front.
func fileArtist(t *Track) string {
	if reFeat.MatchString(t.Title) || reFeatEnd.MatchString(t.Title) || strings.Contains(strings.ToLower(t.Title), "(ft. ") {
		return firstArtist(t.Artist)
	}
	return t.Artist
}

func svcName(s string) string {
	switch s {
	case "apple":
		return "Apple Music"
	case "spotify":
		return "Spotify"
	case "youtube":
		return "YouTube Music"
	}
	return s
}

func mmss(sec int) string {
	if sec <= 0 {
		return "?:??"
	}
	return fmt.Sprintf("%d:%02d", sec/60, sec%60)
}

func mb(n float64) string { return fmt.Sprintf("%.1f MB", n/1e6) }

func durDiff(want, got int) string {
	if want <= 0 || got <= 0 {
		return "length unknown"
	}
	d := got - want
	if d == 0 {
		return "same length"
	}
	return fmt.Sprintf("%+ds", d)
}

func qualityText() string {
	if q := cur().Quality; q != "" {
		return q + " kbit/s MP3"
	}
	return "best MP3 quality, V0"
}

func homeDir() string {
	if runtime.GOOS == "windows" || appMode() {
		return "" // paths there are shown in full
	}
	h, _ := os.UserHomeDir()
	return h
}
