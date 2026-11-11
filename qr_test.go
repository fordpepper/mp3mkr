package main

import (
	"image"
	"image/color"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// Reads generated codes back with zbarimg (skipped when it is not installed).
func TestQRCodeReadsBack(t *testing.T) {
	z, err := exec.LookPath("zbarimg")
	if err != nil {
		t.Skip("zbarimg not installed")
	}
	texts := []string{"hi", "http://192.168.178.23:47823/?key=Ab3dEf9hJk2mNp4q"}
	for n := 5; n <= 230; n += 15 {
		texts = append(texts, strings.Repeat("Mixed text 123/", 20)[:n])
	}
	for _, text := range texts {
		m, err := qrEncode(text)
		if err != nil {
			t.Fatal(err)
		}
		const sc, q = 6, 4
		n := len(m)
		img := image.NewGray(image.Rect(0, 0, (n+2*q)*sc, (n+2*q)*sc))
		for y := 0; y < img.Bounds().Dy(); y++ {
			for x := 0; x < img.Bounds().Dx(); x++ {
				r, c := y/sc-q, x/sc-q
				v := uint8(255)
				if r >= 0 && c >= 0 && r < n && c < n && m[r][c] {
					v = 0
				}
				img.SetGray(x, y, color.Gray{v})
			}
		}
		p := filepath.Join(t.TempDir(), "qr.png")
		f, _ := os.Create(p)
		png.Encode(f, img)
		f.Close()
		out, err := exec.Command(z, "--raw", "-q", p).Output()
		if got := strings.TrimRight(string(out), "\n"); err != nil || got != text {
			t.Errorf("size %d: read %q (%v), want %q", n, got, err, text)
		}
	}
	if s := qrTerminal("http://x"); !strings.Contains(s, "█") {
		t.Error("no terminal drawing")
	}
}
