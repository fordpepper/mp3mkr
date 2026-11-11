// Command macapp packs the two macOS builds of mp3mkr into one app that runs
// on Apple Silicon and Intel Macs, and zips it for download. Used by build.sh.
//
//	go run ./tools/macapp bundle <out.app> <arm64 binary> <amd64 binary> <version>
//	go run ./tools/macapp zip <in.app> <out.zip>
package main

import (
	"archive/zip"
	"bytes"
	"encoding/binary"
	"fmt"
	"io"
	"io/fs"
	"log"
	"os"
	"path/filepath"
	"strings"

	"mp3mkr/internal/appicon"
)

func main() {
	log.SetFlags(0)
	if len(os.Args) == 6 && os.Args[1] == "bundle" {
		bundle(os.Args[2], os.Args[3], os.Args[4], os.Args[5])
		return
	}
	if len(os.Args) == 4 && os.Args[1] == "zip" {
		zipApp(os.Args[2], os.Args[3])
		return
	}
	log.Fatal("usage: macapp bundle <out.app> <arm64> <amd64> <version> | macapp zip <in.app> <out.zip>")
}

func must(err error) {
	if err != nil {
		log.Fatal(err)
	}
}

func bundle(app, arm, amd, version string) {
	must(os.RemoveAll(app))
	c := filepath.Join(app, "Contents")
	must(os.MkdirAll(filepath.Join(c, "MacOS"), 0o755))
	must(os.MkdirAll(filepath.Join(c, "Resources"), 0o755))
	must(os.WriteFile(filepath.Join(c, "MacOS", "mp3mkr"), fat(arm, amd), 0o755))
	must(os.WriteFile(filepath.Join(c, "Resources", "mp3mkr.icns"), icns(), 0o644))
	must(os.WriteFile(filepath.Join(c, "PkgInfo"), []byte("APPL????"), 0o644))
	must(os.WriteFile(filepath.Join(c, "Info.plist"), []byte(fmt.Sprintf(`<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>mp3mkr</string>
	<key>CFBundleDisplayName</key><string>mp3mkr</string>
	<key>CFBundleIdentifier</key><string>app.mp3mkr</string>
	<key>CFBundleExecutable</key><string>mp3mkr</string>
	<key>CFBundleIconFile</key><string>mp3mkr</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>%[1]s</string>
	<key>CFBundleVersion</key><string>%[1]s</string>
	<key>LSMinimumSystemVersion</key><string>12.0</string>
	<key>LSUIElement</key><true/>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
`, version)), 0o644))
}

// fat joins two Mach-O files into one universal binary.
func fat(paths ...string) []byte {
	const align = 14 // 16 KB
	var bins [][]byte
	for _, p := range paths {
		b, err := os.ReadFile(p)
		must(err)
		if len(b) < 12 || binary.LittleEndian.Uint32(b) != 0xfeedfacf {
			log.Fatalf("%s: not a 64-bit Mach-O file", p)
		}
		bins = append(bins, b)
	}
	var out bytes.Buffer
	be := func(v uint32) { binary.Write(&out, binary.BigEndian, v) }
	be(0xcafebabe)
	be(uint32(len(bins)))
	off := uint32(1 << align)
	var offs []uint32
	for _, b := range bins {
		be(binary.LittleEndian.Uint32(b[4:])) // cpu type
		be(binary.LittleEndian.Uint32(b[8:])) // cpu subtype
		be(off)
		be(uint32(len(b)))
		be(align)
		offs = append(offs, off)
		off += uint32(len(b))
		off = (off + 1<<align - 1) &^ (1<<align - 1)
	}
	for i, b := range bins {
		out.Write(make([]byte, int(offs[i])-out.Len()))
		out.Write(b)
	}
	return out.Bytes()
}

// icns holds PNG icons in the sizes Finder and the Dock use.
func icns() []byte {
	var body bytes.Buffer
	for _, e := range []struct {
		kind string
		size int
	}{{"ic07", 128}, {"ic08", 256}, {"ic09", 512}, {"ic10", 1024}} {
		png := appicon.PNG(e.size)
		body.WriteString(e.kind)
		binary.Write(&body, binary.BigEndian, uint32(8+len(png)))
		body.Write(png)
	}
	var out bytes.Buffer
	out.WriteString("icns")
	binary.Write(&out, binary.BigEndian, uint32(8+body.Len()))
	out.Write(body.Bytes())
	return out.Bytes()
}

// zipApp zips the app with its file modes, so it can be opened right away.
func zipApp(app, out string) {
	f, err := os.Create(out)
	must(err)
	z := zip.NewWriter(f)
	base := filepath.Dir(app)
	must(filepath.WalkDir(app, func(p string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		rel, _ := filepath.Rel(base, p)
		info, err := d.Info()
		if err != nil {
			return err
		}
		h, err := zip.FileInfoHeader(info)
		if err != nil {
			return err
		}
		h.Name = filepath.ToSlash(rel)
		if d.IsDir() {
			h.Name += "/"
			_, err = z.CreateHeader(h)
			return err
		}
		h.Method = zip.Deflate
		w, err := z.CreateHeader(h)
		if err != nil {
			return err
		}
		src, err := os.Open(p)
		if err != nil {
			return err
		}
		defer src.Close()
		_, err = io.Copy(w, src)
		return err
	}))
	must(z.Close())
	must(f.Close())
	if !strings.HasSuffix(out, ".zip") {
		log.Print("note: output does not end in .zip")
	}
}
