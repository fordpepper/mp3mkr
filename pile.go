package main

// Data for the pile of saved songs at the bottom of the page: the most
// recently saved songs, and small round-ready covers read from the MP3 files.

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/jpeg"
	_ "image/png"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

type pileSong struct {
	P      string `json:"p"` // playlist id
	File   string `json:"f"`
	Title  string `json:"t"`
	Artist string `json:"a"`
	Key    string `json:"k"` // same album = same cover: shown once
	at     time.Time
}

// recentSongs lists saved songs, newest first.
func recentSongs(limit int) []pileSong {
	mu.Lock()
	type pl struct{ id, dir string }
	var list []pl
	for _, p := range cfg.Playlists {
		if p.Dir != "" {
			list = append(list, pl{p.ID, filepath.Join(p.Root, p.Dir)})
		}
	}
	mu.Unlock()
	var out []pileSong
	for _, p := range list {
		man := loadManifest(p.dir)
		for _, e := range man.Tracks {
			st, err := os.Stat(filepath.Join(p.dir, e.File))
			if err != nil {
				continue
			}
			out = append(out, pileSong{p.id, e.File, e.Title, e.Artist, albumKey(e.Album, e.AlbumArtist, e.Artist, e.Title), st.ModTime()})
		}
	}
	sort.Slice(out, func(i, j int) bool { return out[i].at.After(out[j].at) })
	seen := map[string]bool{}
	uniq := out[:0]
	for _, s := range out {
		if !seen[s.Key] {
			seen[s.Key] = true
			uniq = append(uniq, s)
		}
	}
	out = uniq
	if len(out) > limit {
		out = out[:limit]
	}
	return out
}

var (
	coverMu    sync.Mutex
	coverCache = map[string][]byte{} // small covers, by playlist + file + size
)

// smallCover returns the cover of a saved song as a small JPEG (nil: none).
func smallCover(pid, file string, size int) []byte {
	key := pid + "\x00" + file + "\x00" + strconv.Itoa(size)
	coverMu.Lock()
	b, ok := coverCache[key]
	coverMu.Unlock()
	if ok {
		return b
	}
	mu.Lock()
	p := findPlaylist(pid)
	dir := ""
	if p != nil && p.Dir != "" {
		dir = filepath.Join(p.Root, p.Dir)
	}
	mu.Unlock()
	if dir == "" {
		return nil
	}
	if _, ours := loadManifest(dir).byFile(file); !ours { // only songs mp3mkr made, never other files
		return nil
	}
	if pic := readAPIC(filepath.Join(dir, file)); pic != nil {
		if img, _, err := image.Decode(bytes.NewReader(pic)); err == nil {
			var buf bytes.Buffer
			if jpeg.Encode(&buf, shrink(img, size), &jpeg.Options{Quality: 82}) == nil {
				b = buf.Bytes()
			}
		}
	}
	coverMu.Lock()
	if len(coverCache) > 2000 {
		coverCache = map[string][]byte{}
	}
	coverCache[key] = b
	coverMu.Unlock()
	return b
}

func (m *Manifest) byFile(f string) (MEntry, bool) {
	for _, e := range m.Tracks {
		if e.File == f {
			return e, true
		}
	}
	return MEntry{}, false
}

// shrink scales the centre square of img to size×size (box filter).
func shrink(img image.Image, size int) image.Image {
	b := img.Bounds()
	side := min(b.Dx(), b.Dy())
	x0, y0 := b.Min.X+(b.Dx()-side)/2, b.Min.Y+(b.Dy()-side)/2
	out := image.NewRGBA(image.Rect(0, 0, size, size))
	for y := 0; y < size; y++ {
		sy0, sy1 := y0+y*side/size, y0+(y+1)*side/size
		for x := 0; x < size; x++ {
			sx0, sx1 := x0+x*side/size, x0+(x+1)*side/size
			var r, g, bl, n uint32
			for sy := sy0; sy < max(sy1, sy0+1); sy++ {
				for sx := sx0; sx < max(sx1, sx0+1); sx++ {
					cr, cg, cb, _ := img.At(sx, sy).RGBA()
					r, g, bl, n = r+cr, g+cg, bl+cb, n+1
				}
			}
			i := out.PixOffset(x, y)
			out.Pix[i], out.Pix[i+1], out.Pix[i+2], out.Pix[i+3] = uint8(r/n>>8), uint8(g/n>>8), uint8(bl/n>>8), 255
		}
	}
	return out
}

// readAPIC returns the picture in an MP3's ID3v2 tag.
func readAPIC(path string) []byte {
	f, err := os.Open(path)
	if err != nil {
		return nil
	}
	defer f.Close()
	hdr := make([]byte, 10)
	if _, err := io.ReadFull(f, hdr); err != nil || string(hdr[:3]) != "ID3" {
		return nil
	}
	ver := hdr[3]
	size := int(hdr[6])<<21 | int(hdr[7])<<14 | int(hdr[8])<<7 | int(hdr[9])
	if size > 16<<20 {
		return nil
	}
	body := make([]byte, size)
	n, _ := io.ReadFull(f, body)
	body = body[:n]
	for i := 0; i+10 <= len(body); {
		id := string(body[i : i+4])
		if id[0] == 0 {
			break
		}
		var fs int
		if ver >= 4 {
			fs = int(body[i+4])<<21 | int(body[i+5])<<14 | int(body[i+6])<<7 | int(body[i+7])
		} else {
			fs = int(binary.BigEndian.Uint32(body[i+4 : i+8]))
		}
		i += 10
		if fs <= 0 || i+fs > len(body) {
			break
		}
		if id == "APIC" {
			return apicData(body[i : i+fs])
		}
		i += fs
	}
	return nil
}

func apicData(b []byte) []byte {
	if len(b) < 4 {
		return nil
	}
	enc := b[0]
	j := bytes.IndexByte(b[1:], 0) // MIME type
	if j < 0 {
		return nil
	}
	k := 1 + j + 1 + 1 // past the MIME type's end and the picture type
	if k > len(b) {
		return nil
	}
	if enc == 1 || enc == 2 { // UTF-16 description ends with 00 00 on an even offset
		for ; k+1 < len(b); k += 2 {
			if b[k] == 0 && b[k+1] == 0 {
				return b[k+2:]
			}
		}
		return nil
	}
	e := bytes.IndexByte(b[k:], 0)
	if e < 0 {
		return nil
	}
	return b[k+e+1:]
}

func pileRoutes(m *http.ServeMux) {
	m.HandleFunc("/api/pile", func(w http.ResponseWriter, r *http.Request) {
		n, _ := strconv.Atoi(r.URL.Query().Get("n"))
		writeJSON(w, recentSongs(min(max(n, 1), 400)))
	})
	m.HandleFunc("/api/cover", func(w http.ResponseWriter, r *http.Request) {
		q := r.URL.Query()
		size, _ := strconv.Atoi(q.Get("s"))
		b := smallCover(q.Get("p"), q.Get("f"), min(max(size, 24), 256))
		if b == nil {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Content-Type", "image/jpeg")
		w.Header().Set("Cache-Control", "max-age=86400")
		w.Write(b)
	})
}

// albumKey groups songs that share a cover.
func albumKey(album, albumArtist, artist, title string) string {
	if a := strings.ToLower(strings.TrimSpace(reAlbumKind.ReplaceAllString(album, ""))); a != "" {
		who := albumArtist
		if who == "" {
			who = firstArtist(artist)
		}
		return a + "\x00" + strings.ToLower(who)
	}
	return strings.ToLower(artist + "\x00" + title)
}
