// Package appicon draws the mp3mkr icon, for the apps and their packages.
package appicon

import (
	"bytes"
	"image"
	"image/color"
	"image/png"
	"math"
)

// PNG draws the mp3mkr logo: three white bars on a dark rounded square.
func PNG(size int) []byte {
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
