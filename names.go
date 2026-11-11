package main

// File names from a template the user types, like date formats:
// "ar - t" gives "Artist - Title.mp3". Codes are whole words; any other text
// stays as it is, and text in 'single quotes' is never replaced.

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"regexp"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf16"
)

// nameCodes lists the codes in the order the settings window shows them.
var nameCodes = []struct {
	Code string `json:"code"`
	Desc string `json:"desc"`
}{
	{"t", "title"},
	{"ar", "artist"},
	{"fa", "main artist"},
	{"a", "album"},
	{"aa", "album artist"},
	{"n", "playlist position"},
	{"tn", "track number"},
	{"d", "disc"},
	{"y", "year"},
	{"g", "genre"},
	{"p", "playlist"},
}

// nameInfo is what a file name can be made of.
type nameInfo struct {
	Title, Artist, Album, AlbumArtist, Year, Genre, Playlist string
	TrackNo, DiscNo, Pos, Total                              int
}

// nameTemplate turns older settings ("", "artist", "number") into templates.
func nameTemplate(s string) string {
	switch strings.TrimSpace(s) {
	case "":
		return "t"
	case "artist":
		return "ar - t"
	case "number":
		return "n t"
	}
	return s
}

func isCode(w string) bool {
	for _, c := range nameCodes {
		if c.Code == w {
			return true
		}
	}
	return false
}

// checkTemplate is used when the setting is saved.
func checkTemplate(tpl string) error {
	tpl = nameTemplate(tpl)
	if len([]rune(tpl)) > 120 {
		return errors.New("file name pattern is too long")
	}
	found := false
	scanTemplate(tpl, func(lit string, code string) {
		if code != "" {
			found = true
		}
	})
	if !found {
		return errors.New("use at least one code, like t for the title")
	}
	return nil
}

// scanTemplate calls fn for every piece: literal text or a code.
func scanTemplate(tpl string, fn func(lit, code string)) {
	rs := []rune(tpl)
	for i := 0; i < len(rs); {
		switch {
		case rs[i] == '\'':
			j := i + 1
			for j < len(rs) && rs[j] != '\'' {
				j++
			}
			if j == i+1 && j < len(rs) { // '' is a quote mark
				fn("'", "")
			} else {
				fn(string(rs[i+1:j]), "")
			}
			i = j + 1
		case unicode.IsLetter(rs[i]):
			j := i
			for j < len(rs) && (unicode.IsLetter(rs[j]) || unicode.IsDigit(rs[j])) {
				j++
			}
			w := string(rs[i:j])
			if isCode(w) {
				fn("", w)
			} else {
				fn(w, "")
			}
			i = j
		default:
			fn(string(rs[i]), "")
			i++
		}
	}
}

var (
	reEmptyPair = regexp.MustCompile(`\(\s*\)|\[\s*\]|\{\s*\}`)
	reDashRun   = regexp.MustCompile(`\s*[-–—]\s*(?:[-–—]\s*)+`)
	reSepEdge   = regexp.MustCompile(`^[\s\-–—_.,·|]+|[\s\-–—_,·|]+$`)
)

// expandName fills in a template. Pieces around missing values are tidied up
// ("ar - t" without an artist is just "Title").
func expandName(tpl string, in nameInfo) string {
	pad := func(n, w int) string {
		if n <= 0 {
			return ""
		}
		return fmt.Sprintf("%0*d", w, n)
	}
	posW := max(2, len(strconv.Itoa(in.Total)))
	var b strings.Builder
	scanTemplate(nameTemplate(tpl), func(lit, code string) {
		if code == "" {
			b.WriteString(lit)
			return
		}
		var v string
		switch code {
		case "t":
			v = in.Title
		case "ar":
			v = fileArtist(&Track{Artist: in.Artist, Title: in.Title})
		case "fa":
			v = firstArtist(in.Artist)
		case "a":
			v = in.Album
		case "aa":
			v = in.AlbumArtist
			if v == "" {
				v = firstArtist(in.Artist)
			}
		case "n":
			v = pad(in.Pos, posW)
		case "tn":
			v = pad(in.TrackNo, 2)
		case "d":
			v = pad(in.DiscNo, 1)
		case "y":
			if len(in.Year) >= 4 {
				v = in.Year[:4]
			}
		case "g":
			v = in.Genre
		case "p":
			v = in.Playlist
		}
		b.WriteString(strings.NewReplacer("/", "-", "\\", "-").Replace(v))
	})
	s := b.String()
	for i := 0; i < 3; i++ {
		s = reEmptyPair.ReplaceAllString(s, "")
		s = reDashRun.ReplaceAllString(s, " - ")
		s = strings.Join(strings.Fields(s), " ")
		s = reSepEdge.ReplaceAllString(s, "")
	}
	if s == "" {
		s = in.Title
	}
	return s
}

// ---------------------------------------------------------------- tags of older files

// readID3 reads the text tags of an MP3 file (ID3v2.3/2.4, as mp3mkr writes
// them), so files from older versions can be renamed by album, year and so on.
func readID3(path string) map[string]string {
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
	if size > 4<<20 {
		size = 4 << 20
	}
	body := make([]byte, size)
	n, _ := io.ReadFull(f, body)
	body = body[:n]
	out := map[string]string{}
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
		if id[0] == 'T' && id != "TXXX" {
			out[id] = id3Text(body[i : i+fs])
		}
		i += fs
	}
	return out
}

func id3Text(b []byte) string {
	if len(b) == 0 {
		return ""
	}
	enc, b := b[0], b[1:]
	var s string
	switch enc {
	case 1, 2: // UTF-16 with BOM / big endian
		be := enc == 2
		if len(b) >= 2 && b[0] == 0xFE && b[1] == 0xFF {
			be, b = true, b[2:]
		} else if len(b) >= 2 && b[0] == 0xFF && b[1] == 0xFE {
			be, b = false, b[2:]
		}
		u := make([]uint16, 0, len(b)/2)
		for i := 0; i+1 < len(b); i += 2 {
			if be {
				u = append(u, uint16(b[i])<<8|uint16(b[i+1]))
			} else {
				u = append(u, uint16(b[i+1])<<8|uint16(b[i]))
			}
		}
		s = string(utf16.Decode(u))
	case 0: // Latin-1
		r := make([]rune, len(b))
		for i, c := range b {
			r[i] = rune(c)
		}
		s = string(r)
	default:
		s = string(b)
	}
	s, _, _ = strings.Cut(s, "\x00")
	return strings.TrimSpace(s)
}

// fillFromTags completes an entry made by an older version from its file's tags.
func fillFromTags(e *MEntry, path string) {
	if e.Album != "" || e.Year != "" || e.Tagged {
		return
	}
	e.Tagged = true
	t := readID3(path)
	if t == nil {
		return
	}
	e.Album, e.AlbumArtist, e.Genre = t["TALB"], t["TPE2"], t["TCON"]
	e.Year = t["TYER"]
	if e.Year == "" {
		e.Year = t["TDRC"]
	}
	num := func(s string) int { n, _ := strconv.Atoi(strings.TrimSpace(strings.Split(s, "/")[0])); return n }
	e.TrackNo, e.DiscNo = num(t["TRCK"]), num(t["TPOS"])
}

// mergeMeta copies what a fresh playlist read knows into an entry.
func mergeMeta(e *MEntry, t *Track) {
	set := func(dst *string, v string) {
		if v != "" {
			*dst = v
		}
	}
	set(&e.Title, t.Title)
	set(&e.Artist, t.Artist)
	set(&e.Album, t.Album)
	set(&e.AlbumArtist, t.AlbumArtist)
	set(&e.Year, t.Year)
	set(&e.Genre, t.Genre)
	if t.TrackNo > 0 {
		e.TrackNo = t.TrackNo
	}
	if t.DiscNo > 0 {
		e.DiscNo = t.DiscNo
	}
}

func entryInfo(e MEntry, pos, total int, playlist string) nameInfo {
	title := e.Title
	if title == "" {
		title = strings.TrimSuffix(e.File, ".mp3")
	}
	return nameInfo{Title: title, Artist: e.Artist, Album: e.Album, AlbumArtist: e.AlbumArtist, Year: e.Year,
		Genre: e.Genre, Playlist: playlist, TrackNo: e.TrackNo, DiscNo: e.DiscNo, Pos: pos, Total: total}
}

func trackInfo(t *Track, total int, playlist string) nameInfo {
	return nameInfo{Title: t.Title, Artist: t.Artist, Album: t.Album, AlbumArtist: t.AlbumArtist, Year: t.Year,
		Genre: t.Genre, Playlist: playlist, TrackNo: t.TrackNo, DiscNo: t.DiscNo, Pos: t.Index + 1, Total: total}
}
