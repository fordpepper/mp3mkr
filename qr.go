package main

// A small QR code encoder (byte mode, error correction level L, versions
// 1–9: up to 230 characters), for the link the server prints in the terminal.

import (
	"errors"
	"strings"
)

// per version (index 1–9): data codewords per block for each block, and EC codewords per block
var qrBlocks = [][]int{nil, {19}, {34}, {55}, {80}, {108}, {68, 68}, {78, 78}, {97, 97}, {116, 116}}
var qrECC = []int{0, 7, 10, 15, 20, 26, 18, 20, 24, 30}
var qrAlign = [][]int{nil, nil, {6, 18}, {6, 22}, {6, 26}, {6, 30}, {6, 34}, {6, 22, 38}, {6, 24, 42}, {6, 26, 46}}

// qrEncode returns the modules (true = dark), without the quiet zone.
func qrEncode(text string) ([][]bool, error) {
	data := []byte(text)
	ver := 0
	for v := 1; v <= 9; v++ {
		capacity := 0
		for _, n := range qrBlocks[v] {
			capacity += n
		}
		if 4+8+8*len(data) <= capacity*8 {
			ver = v
			break
		}
	}
	if ver == 0 {
		return nil, errors.New("text too long for a QR code")
	}
	// bit stream: mode 0100, 8-bit length, bytes, terminator, padding
	var bits []bool
	put := func(v, n int) {
		for i := n - 1; i >= 0; i-- {
			bits = append(bits, v>>i&1 == 1)
		}
	}
	put(4, 4)
	put(len(data), 8)
	for _, c := range data {
		put(int(c), 8)
	}
	total := 0
	for _, n := range qrBlocks[ver] {
		total += n
	}
	for i := 0; i < 4 && len(bits) < total*8; i++ {
		bits = append(bits, false)
	}
	for len(bits)%8 != 0 {
		bits = append(bits, false)
	}
	cw := make([]byte, 0, total)
	for i := 0; i < len(bits); i += 8 {
		var b byte
		for j := 0; j < 8; j++ {
			if bits[i+j] {
				b |= 1 << (7 - j)
			}
		}
		cw = append(cw, b)
	}
	for pad := 0; len(cw) < total; pad++ {
		cw = append(cw, []byte{0xEC, 0x11}[pad%2])
	}
	// blocks, error correction, interleaving
	var blocks, eccs [][]byte
	off := 0
	for _, n := range qrBlocks[ver] {
		b := cw[off : off+n]
		off += n
		blocks = append(blocks, b)
		eccs = append(eccs, rsECC(b, qrECC[ver]))
	}
	var final []byte
	for i := 0; ; i++ {
		any := false
		for _, b := range blocks {
			if i < len(b) {
				final = append(final, b[i])
				any = true
			}
		}
		if !any {
			break
		}
	}
	for i := 0; i < qrECC[ver]; i++ {
		for _, e := range eccs {
			final = append(final, e[i])
		}
	}

	size := 17 + 4*ver
	m := make([][]bool, size)
	fn := make([][]bool, size) // function patterns (not for data, not masked)
	for i := range m {
		m[i], fn[i] = make([]bool, size), make([]bool, size)
	}
	set := func(r, c int, dark bool) { m[r][c], fn[r][c] = dark, true }
	finder := func(r0, c0 int) {
		for r := -1; r <= 7; r++ {
			for c := -1; c <= 7; c++ {
				rr, cc := r0+r, c0+c
				if rr < 0 || cc < 0 || rr >= size || cc >= size {
					continue
				}
				in := r >= 0 && r <= 6 && c >= 0 && c <= 6
				ring := r == 0 || r == 6 || c == 0 || c == 6
				core := r >= 2 && r <= 4 && c >= 2 && c <= 4
				set(rr, cc, in && (ring || core))
			}
		}
	}
	finder(0, 0)
	finder(0, size-7)
	finder(size-7, 0)
	for i := 8; i < size-8; i++ {
		set(6, i, i%2 == 0)
		set(i, 6, i%2 == 0)
	}
	if a := qrAlign[ver]; a != nil {
		last := len(a) - 1
		for i, r := range a {
			for j, c := range a {
				if i == 0 && j == 0 || i == 0 && j == last || i == last && j == 0 {
					continue // on a finder pattern
				}
				for dr := -2; dr <= 2; dr++ {
					for dc := -2; dc <= 2; dc++ {
						d := max(abs(dr), abs(dc))
						set(r+dr, c+dc, d != 1)
					}
				}
			}
		}
	}
	set(size-8, 8, true) // dark module
	// reserve format (and version) areas
	for i := 0; i < 9; i++ {
		if !fn[8][i] {
			set(8, i, false)
		}
		if !fn[i][8] {
			set(i, 8, false)
		}
	}
	for i := 0; i < 8; i++ {
		set(8, size-1-i, false)
		if !fn[size-1-i][8] {
			set(size-1-i, 8, false)
		}
	}
	if ver >= 7 {
		v := bchVersion(ver)
		for i := 0; i < 18; i++ {
			dark := v>>i&1 == 1
			set(size-11+i%3, i/3, dark)
			set(i/3, size-11+i%3, dark)
		}
	}
	// data, in two-column zigzags from the bottom right
	bit := 0
	for right := size - 1; right >= 1; right -= 2 {
		if right == 6 {
			right = 5
		}
		for vert := 0; vert < size; vert++ {
			for j := 0; j < 2; j++ {
				c := right - j
				up := (right+1)&2 == 0
				r := vert
				if up {
					r = size - 1 - vert
				}
				if fn[r][c] {
					continue
				}
				if bit < len(final)*8 {
					m[r][c] = final[bit/8]>>(7-bit%8)&1 == 1
				}
				bit++
			}
		}
	}
	// the mask with the lowest penalty
	best, bestScore := 0, -1
	for mask := 0; mask < 8; mask++ {
		t := applyMask(m, fn, mask)
		drawFormat(t, mask)
		if s := qrPenalty(t); bestScore < 0 || s < bestScore {
			best, bestScore = mask, s
		}
	}
	out := applyMask(m, fn, best)
	drawFormat(out, best)
	return out, nil
}

func abs(x int) int {
	if x < 0 {
		return -x
	}
	return x
}

func applyMask(m, fn [][]bool, mask int) [][]bool {
	out := make([][]bool, len(m))
	for r := range m {
		out[r] = append([]bool(nil), m[r]...)
		for c := range m[r] {
			if fn[r][c] {
				continue
			}
			var flip bool
			switch mask {
			case 0:
				flip = (r+c)%2 == 0
			case 1:
				flip = r%2 == 0
			case 2:
				flip = c%3 == 0
			case 3:
				flip = (r+c)%3 == 0
			case 4:
				flip = (r/2+c/3)%2 == 0
			case 5:
				flip = r*c%2+r*c%3 == 0
			case 6:
				flip = (r*c%2+r*c%3)%2 == 0
			case 7:
				flip = ((r+c)%2+r*c%3)%2 == 0
			}
			if flip {
				out[r][c] = !out[r][c]
			}
		}
	}
	return out
}

// drawFormat writes level L (01) and the mask, with its BCH code, twice.
func drawFormat(m [][]bool, mask int) {
	size := len(m)
	data := 1<<3 | mask
	rem := data
	for i := 0; i < 10; i++ {
		rem = rem<<1 ^ (rem>>9)*0x537
	}
	bits := (data<<10 | rem) ^ 0x5412
	bit := func(i int) bool { return bits>>i&1 == 1 }
	for i := 0; i <= 5; i++ {
		m[i][8] = bit(i)
	}
	m[7][8], m[8][8], m[8][7] = bit(6), bit(7), bit(8)
	for i := 9; i < 15; i++ {
		m[8][14-i] = bit(i)
	}
	for i := 0; i < 8; i++ {
		m[8][size-1-i] = bit(i)
	}
	for i := 8; i < 15; i++ {
		m[size-15+i][8] = bit(i)
	}
	m[size-8][8] = true
}

func bchVersion(v int) int {
	rem := v
	for i := 0; i < 12; i++ {
		rem = rem<<1 ^ (rem>>11)*0x1F25
	}
	return v<<12 | rem
}

func qrPenalty(m [][]bool) int {
	n, score := len(m), 0
	at := func(r, c int, col bool) bool {
		if col {
			return m[c][r]
		}
		return m[r][c]
	}
	for _, col := range []bool{false, true} {
		for r := 0; r < n; r++ {
			run := 1
			for c := 1; c <= n; c++ {
				if c < n && at(r, c, col) == at(r, c-1, col) {
					run++
					continue
				}
				if run >= 5 {
					score += run - 2
				}
				run = 1
			}
			for c := 0; c+11 <= n; c++ { // finder-like 1011101 with 4 light on one side
				p := []bool{true, false, true, true, true, false, true, false, false, false, false}
				a, b := true, true
				for k := 0; k < 11; k++ {
					if at(r, c+k, col) != p[k] {
						a = false
					}
					if at(r, c+k, col) != p[10-k] {
						b = false
					}
				}
				if a {
					score += 40
				}
				if b {
					score += 40
				}
			}
		}
	}
	dark := 0
	for r := 0; r < n; r++ {
		for c := 0; c < n; c++ {
			if m[r][c] {
				dark++
			}
			if r+1 < n && c+1 < n && m[r][c] == m[r+1][c] && m[r][c] == m[r][c+1] && m[r][c] == m[r+1][c+1] {
				score += 3
			}
		}
	}
	k := abs(dark*20-n*n*10) / (n * n)
	return score + k*10
}

// rsECC computes Reed-Solomon error correction codewords over GF(256).
func rsECC(data []byte, n int) []byte {
	var exp [512]byte
	var log [256]int
	x := 1
	for i := 0; i < 255; i++ {
		exp[i] = byte(x)
		log[x] = i
		x <<= 1
		if x&0x100 != 0 {
			x ^= 0x11D
		}
	}
	for i := 255; i < 512; i++ {
		exp[i] = exp[i-255]
	}
	mul := func(a, b byte) byte {
		if a == 0 || b == 0 {
			return 0
		}
		return exp[log[a]+log[b]]
	}
	gen := []byte{1}
	for i := 0; i < n; i++ {
		next := make([]byte, len(gen)+1)
		for j, g := range gen {
			next[j] ^= g
			next[j+1] ^= mul(g, exp[i])
		}
		gen = next
	}
	rem := make([]byte, n)
	for _, d := range data {
		f := d ^ rem[0]
		copy(rem, rem[1:])
		rem[n-1] = 0
		for j := 0; j < n; j++ {
			rem[j] ^= mul(gen[j+1], f)
		}
	}
	return rem
}

// qrTerminal draws a QR code with half blocks, light on dark terminals and
// dark on light ones alike (the light parts are drawn, with a quiet zone).
func qrTerminal(text string) string {
	m, err := qrEncode(text)
	if err != nil {
		return ""
	}
	const q = 2
	n := len(m)
	light := func(r, c int) bool {
		r, c = r-q, c-q
		if r < 0 || c < 0 || r >= n || c >= n {
			return true
		}
		return !m[r][c]
	}
	var b strings.Builder
	for r := 0; r < n+2*q; r += 2 {
		for c := 0; c < n+2*q; c++ {
			top, bot := light(r, c), r+1 >= n+2*q || light(r+1, c)
			if r+1 >= n+2*q {
				bot = false
			}
			switch {
			case top && bot:
				b.WriteString("█")
			case top:
				b.WriteString("▀")
			case bot:
				b.WriteString("▄")
			default:
				b.WriteString(" ")
			}
		}
		b.WriteString("\n")
	}
	return b.String()
}
