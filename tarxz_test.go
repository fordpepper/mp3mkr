package main

import (
	"archive/tar"
	"bytes"
	"os"
	"path/filepath"
	"testing"

	"github.com/ulikunitz/xz"
)

func makeTarXz(t *testing.T, add func(tw *tar.Writer)) *bytes.Buffer {
	var buf bytes.Buffer
	xw, err := xz.NewWriter(&buf)
	if err != nil {
		t.Fatal(err)
	}
	tw := tar.NewWriter(xw)
	add(tw)
	tw.Close()
	xw.Close()
	return &buf
}

func TestExtractTarXz(t *testing.T) {
	ok := makeTarXz(t, func(tw *tar.Writer) {
		tw.WriteHeader(&tar.Header{Name: "./yt-dlp/", Typeflag: tar.TypeDir, Mode: 0o755})
		body := []byte("#!/bin/sh\n")
		tw.WriteHeader(&tar.Header{Name: "./yt-dlp/yt-dlp_linux", Typeflag: tar.TypeReg, Mode: 0o755, Size: int64(len(body))})
		tw.Write(body)
		tw.WriteHeader(&tar.Header{Name: "./lib/libx.so", Typeflag: tar.TypeSymlink, Linkname: "libx.so.1"})
	})
	dir := t.TempDir()
	if err := extractTarXz(ok, dir); err != nil {
		t.Fatal(err)
	}
	if st, err := os.Stat(filepath.Join(dir, "yt-dlp", "yt-dlp_linux")); err != nil || st.Mode()&0o100 == 0 {
		t.Errorf("program missing or not executable: %v", err)
	}
	if l, _ := os.Readlink(filepath.Join(dir, "lib", "libx.so")); l != "libx.so.1" {
		t.Errorf("link = %q", l)
	}
	for _, bad := range []tar.Header{
		{Name: "../evil", Typeflag: tar.TypeReg, Mode: 0o644},
		{Name: "lib/l", Typeflag: tar.TypeSymlink, Linkname: "../../etc/passwd"},
	} {
		h := bad
		arc := makeTarXz(t, func(tw *tar.Writer) { tw.WriteHeader(&h) })
		if err := extractTarXz(arc, t.TempDir()); err == nil {
			t.Errorf("%s was unpacked outside the folder", h.Name)
		}
	}
}
