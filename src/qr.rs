//! A small QR code encoder (byte mode, error correction L, versions 1–9: up
//! to 230 characters), for the link the server prints in the terminal.

// per version: data codewords of each block; error correction codewords per block
const BLOCKS: [&[usize]; 10] = [&[], &[19], &[34], &[55], &[80], &[108], &[68, 68], &[78, 78], &[97, 97], &[116, 116]];
const ECC: [usize; 10] = [0, 7, 10, 15, 20, 26, 18, 20, 24, 30];
const ALIGN: [&[usize]; 10] = [&[], &[], &[6, 18], &[6, 22], &[6, 26], &[6, 30], &[6, 34], &[6, 22, 38], &[6, 24, 42], &[6, 26, 46]];

/// The modules (true = dark), without the quiet zone.
pub fn encode(text: &str) -> Option<Vec<Vec<bool>>> {
    let data = text.as_bytes();
    let ver = (1..=9).find(|&v| 4 + 8 + 8 * data.len() <= BLOCKS[v].iter().sum::<usize>() * 8)?;
    let total: usize = BLOCKS[ver].iter().sum();
    let mut bits: Vec<bool> = Vec::new();
    let put = |v: usize, n: usize, bits: &mut Vec<bool>| {
        for i in (0..n).rev() {
            bits.push(v >> i & 1 == 1);
        }
    };
    put(4, 4, &mut bits);
    put(data.len(), 8, &mut bits);
    for &c in data {
        put(c as usize, 8, &mut bits);
    }
    for _ in 0..4 {
        if bits.len() < total * 8 {
            bits.push(false);
        }
    }
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut cw: Vec<u8> = bits.chunks(8).map(|c| c.iter().fold(0u8, |a, &b| a << 1 | b as u8)).collect();
    let mut pad = 0;
    while cw.len() < total {
        cw.push([0xEC, 0x11][pad % 2]);
        pad += 1;
    }
    // blocks, error correction, interleaving
    let mut blocks = Vec::new();
    let mut eccs = Vec::new();
    let mut off = 0;
    for &n in BLOCKS[ver] {
        let b = cw[off..off + n].to_vec();
        off += n;
        eccs.push(rs_ecc(&b, ECC[ver]));
        blocks.push(b);
    }
    let mut fin = Vec::new();
    for i in 0..blocks.iter().map(|b| b.len()).max().unwrap_or(0) {
        for b in &blocks {
            if i < b.len() {
                fin.push(b[i]);
            }
        }
    }
    for i in 0..ECC[ver] {
        for e in &eccs {
            fin.push(e[i]);
        }
    }

    let size = 17 + 4 * ver;
    let mut m = vec![vec![false; size]; size];
    let mut f = vec![vec![false; size]; size]; // function patterns: not data, not masked
    let set = |r: usize, c: usize, dark: bool, m: &mut Vec<Vec<bool>>, f: &mut Vec<Vec<bool>>| {
        m[r][c] = dark;
        f[r][c] = true;
    };
    for (r0, c0) in [(0i32, 0i32), (0, size as i32 - 7), (size as i32 - 7, 0)] {
        for r in -1..=7i32 {
            for c in -1..=7i32 {
                let (rr, cc) = (r0 + r, c0 + c);
                if rr < 0 || cc < 0 || rr >= size as i32 || cc >= size as i32 {
                    continue;
                }
                let inside = (0..=6).contains(&r) && (0..=6).contains(&c);
                let ring = r == 0 || r == 6 || c == 0 || c == 6;
                let core = (2..=4).contains(&r) && (2..=4).contains(&c);
                set(rr as usize, cc as usize, inside && (ring || core), &mut m, &mut f);
            }
        }
    }
    for i in 8..size - 8 {
        set(6, i, i % 2 == 0, &mut m, &mut f);
        set(i, 6, i % 2 == 0, &mut m, &mut f);
    }
    let a = ALIGN[ver];
    if !a.is_empty() {
        let last = a.len() - 1;
        for (i, &r) in a.iter().enumerate() {
            for (j, &c) in a.iter().enumerate() {
                if (i == 0 && j == 0) || (i == 0 && j == last) || (i == last && j == 0) {
                    continue; // on a finder pattern
                }
                for dr in -2i32..=2 {
                    for dc in -2i32..=2 {
                        let d = dr.abs().max(dc.abs());
                        set((r as i32 + dr) as usize, (c as i32 + dc) as usize, d != 1, &mut m, &mut f);
                    }
                }
            }
        }
    }
    set(size - 8, 8, true, &mut m, &mut f); // dark module
    // reserve the format (and version) areas
    for i in 0..9 {
        if !f[8][i] {
            set(8, i, false, &mut m, &mut f);
        }
        if !f[i][8] {
            set(i, 8, false, &mut m, &mut f);
        }
    }
    for i in 0..8 {
        set(8, size - 1 - i, false, &mut m, &mut f);
        if !f[size - 1 - i][8] {
            set(size - 1 - i, 8, false, &mut m, &mut f);
        }
    }
    if ver >= 7 {
        let v = bch_version(ver);
        for i in 0..18 {
            let dark = v >> i & 1 == 1;
            set(size - 11 + i % 3, i / 3, dark, &mut m, &mut f);
            set(i / 3, size - 11 + i % 3, dark, &mut m, &mut f);
        }
    }
    // data, in two-column zigzags from the bottom right
    let mut bit = 0;
    let mut right = size as i32 - 1;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        for vert in 0..size {
            for j in 0..2 {
                let c = (right - j) as usize;
                let up = (right + 1) & 2 == 0;
                let r = if up { size - 1 - vert } else { vert };
                if f[r][c] {
                    continue;
                }
                if bit < fin.len() * 8 {
                    m[r][c] = fin[bit / 8] >> (7 - bit % 8) & 1 == 1;
                }
                bit += 1;
            }
        }
        right -= 2;
    }
    // the mask with the lowest penalty
    let mut best = (0, i64::MAX);
    for mask in 0..8 {
        let mut t = apply_mask(&m, &f, mask);
        draw_format(&mut t, mask);
        let s = penalty(&t);
        if s < best.1 {
            best = (mask, s);
        }
    }
    let mut out = apply_mask(&m, &f, best.0);
    draw_format(&mut out, best.0);
    Some(out)
}

fn apply_mask(m: &[Vec<bool>], f: &[Vec<bool>], mask: usize) -> Vec<Vec<bool>> {
    let mut out = m.to_vec();
    for r in 0..m.len() {
        for c in 0..m.len() {
            if f[r][c] {
                continue;
            }
            let flip = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => (r / 2 + c / 3) % 2 == 0,
                5 => r * c % 2 + r * c % 3 == 0,
                6 => (r * c % 2 + r * c % 3) % 2 == 0,
                _ => ((r + c) % 2 + r * c % 3) % 2 == 0,
            };
            if flip {
                out[r][c] = !out[r][c];
            }
        }
    }
    out
}

/// Level L (01) and the mask, with its BCH code, twice.
fn draw_format(m: &mut [Vec<bool>], mask: usize) {
    let size = m.len();
    let data = 1 << 3 | mask;
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;
    let bit = |i: usize| bits >> i & 1 == 1;
    for i in 0..=5 {
        m[i][8] = bit(i);
    }
    m[7][8] = bit(6);
    m[8][8] = bit(7);
    m[8][7] = bit(8);
    for i in 9..15 {
        m[8][14 - i] = bit(i);
    }
    for i in 0..8 {
        m[8][size - 1 - i] = bit(i);
    }
    for i in 8..15 {
        m[size - 15 + i][8] = bit(i);
    }
    m[size - 8][8] = true;
}

fn bch_version(v: usize) -> usize {
    let mut rem = v;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    v << 12 | rem
}

fn penalty(m: &[Vec<bool>]) -> i64 {
    let n = m.len();
    let mut score = 0i64;
    for col in [false, true] {
        let at = |r: usize, c: usize| if col { m[c][r] } else { m[r][c] };
        for r in 0..n {
            let mut run = 1;
            for c in 1..=n {
                if c < n && at(r, c) == at(r, c - 1) {
                    run += 1;
                    continue;
                }
                if run >= 5 {
                    score += run - 2;
                }
                run = 1;
            }
            let p = [true, false, true, true, true, false, true, false, false, false, false];
            for c in 0..=n.saturating_sub(11) {
                if c + 11 > n {
                    break;
                }
                let a = (0..11).all(|k| at(r, c + k) == p[k]);
                let b = (0..11).all(|k| at(r, c + k) == p[10 - k]);
                score += 40 * (a as i64 + b as i64);
            }
        }
    }
    let mut dark = 0i64;
    for r in 0..n {
        for c in 0..n {
            if m[r][c] {
                dark += 1;
            }
            if r + 1 < n && c + 1 < n && m[r][c] == m[r + 1][c] && m[r][c] == m[r][c + 1] && m[r][c] == m[r + 1][c + 1] {
                score += 3;
            }
        }
    }
    let n2 = (n * n) as i64;
    score + (dark * 20 - n2 * 10).abs() / n2 * 10
}

/// Reed-Solomon error correction codewords over GF(256).
fn rs_ecc(data: &[u8], n: usize) -> Vec<u8> {
    let mut exp = [0u8; 512];
    let mut log = [0usize; 256];
    let mut x = 1usize;
    for i in 0..255 {
        exp[i] = x as u8;
        log[x] = i;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11D;
        }
    }
    for i in 255..512 {
        exp[i] = exp[i - 255];
    }
    let mul = |a: u8, b: u8| if a == 0 || b == 0 { 0 } else { exp[log[a as usize] + log[b as usize]] };
    let mut gen = vec![1u8];
    for i in 0..n {
        let mut next = vec![0u8; gen.len() + 1];
        for (j, &g) in gen.iter().enumerate() {
            next[j] ^= g;
            next[j + 1] ^= mul(g, exp[i]);
        }
        gen = next;
    }
    let mut rem = vec![0u8; n];
    for &d in data {
        let f = d ^ rem[0];
        rem.remove(0);
        rem.push(0);
        for j in 0..n {
            rem[j] ^= mul(gen[j + 1], f);
        }
    }
    rem
}

/// A QR code drawn with half blocks (the light parts are drawn, with a quiet zone).
pub fn terminal(text: &str) -> String {
    let Some(m) = encode(text) else { return String::new() };
    const Q: usize = 2;
    let n = m.len();
    let w = n + 2 * Q;
    let light = |r: usize, c: usize| -> bool {
        if r < Q || c < Q || r - Q >= n || c - Q >= n {
            return true;
        }
        !m[r - Q][c - Q]
    };
    let mut b = String::new();
    let mut r = 0;
    while r < w {
        for c in 0..w {
            let top = light(r, c);
            let bot = r + 1 < w && light(r + 1, c);
            b.push(match (top, bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                _ => ' ',
            });
        }
        b.push('\n');
        r += 2;
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads codes back with zbarimg, when it is installed.
    #[test]
    fn reads_back() {
        let Ok(z) = which("zbarimg") else { return };
        let mut texts = vec!["hi".to_string(), "http://192.168.178.23:47824/?key=Ab3dEf9hJk2mNp4q".to_string()];
        let long = "Mixed text 123/".repeat(20);
        let mut n = 5;
        while n <= 230 {
            texts.push(long[..n].to_string());
            n += 15;
        }
        for t in texts {
            let m = encode(&t).unwrap();
            let (sc, q) = (6usize, 4usize);
            let size = (m.len() + 2 * q) * sc;
            let mut px = vec![255u8; size * size * 4];
            for y in 0..size {
                for x in 0..size {
                    let (r, c) = ((y / sc) as i64 - q as i64, (x / sc) as i64 - q as i64);
                    if r >= 0 && c >= 0 && (r as usize) < m.len() && (c as usize) < m.len() && m[r as usize][c as usize] {
                        let i = (y * size + x) * 4;
                        px[i] = 0;
                        px[i + 1] = 0;
                        px[i + 2] = 0;
                    }
                }
            }
            let png = png_rgba(size, &px);
            let p = std::env::temp_dir().join(format!("mp3mkr-qr-{}.png", std::process::id()));
            std::fs::write(&p, png).unwrap();
            let out = std::process::Command::new(&z).args(["--raw", "-q"]).arg(&p).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n'), t, "size {}", m.len());
            let _ = std::fs::remove_file(p);
        }
        assert!(terminal("http://x").contains('█'));
    }

    fn which(n: &str) -> Result<std::path::PathBuf, ()> {
        crate::platform::look_path(n).ok_or(())
    }

    fn png_rgba(size: usize, px: &[u8]) -> Vec<u8> {
        // reuse the icon's PNG writer through a tiny local copy
        let mut raw = Vec::new();
        for row in px.chunks(size * 4) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut z, &raw).unwrap();
        let idat = z.finish().unwrap();
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let crc = |b: &[u8]| {
            let mut c = 0xFFFF_FFFFu32;
            for &x in b {
                c ^= x as u32;
                for _ in 0..8 {
                    c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
                }
            }
            !c
        };
        for (t, d) in [(&b"IHDR"[..], {
            let mut h = (size as u32).to_be_bytes().to_vec();
            h.extend((size as u32).to_be_bytes());
            h.extend([8, 6, 0, 0, 0]);
            h
        }), (&b"IDAT"[..], idat), (&b"IEND"[..], vec![])]
        {
            out.extend((d.len() as u32).to_be_bytes());
            let mut c = t.to_vec();
            c.extend(&d);
            out.extend(&c);
            out.extend(crc(&c).to_be_bytes());
        }
        out
    }
}
