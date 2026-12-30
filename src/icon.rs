//! The mp3mkr icon (for Windows and the Mac app).

/// The mp3mkr logo, as on the website: a blue record (a ring and its middle) on a
/// dark blue rounded square (RGBA).
pub fn rgba(size: usize) -> Vec<u8> {
    let s = size as f64;
    let in_round = |x: f64, y: f64, x0: f64, y0: f64, x1: f64, y1: f64, r: f64| -> f64 {
        let cx = (x0 + r).max(x.min(x1 - r));
        let cy = (y0 + r).max(y.min(y1 - r));
        let d = (x - cx).hypot(y - cy) - r;
        (0.5 - d).clamp(0.0, 1.0)
    };
    let m = s * 0.06;
    let q = s - 2.0 * m; // the square; the website's icon is 32 wide
    let (bg, fg) = ([0x12, 0x26, 0x3a], [0x17, 0x93, 0xd1]);
    let mut px = vec![0u8; size * size * 4];
    for py in 0..size {
        for pxi in 0..size {
            let (x, y) = (pxi as f64 + 0.5, py as f64 + 0.5);
            let a = in_round(x, y, m, m, s - m, s - m, q * 7.0 / 32.0);
            if a == 0.0 {
                continue;
            }
            // how much of the pixel is inside a circle of radius r (in the website's units)
            let d = (x - s / 2.0).hypot(y - s / 2.0);
            let inside = |r: f64| (q * r / 32.0 + 0.5 - d).clamp(0.0, 1.0);
            let w = inside(11.0) - inside(7.0) + inside(3.0);
            let i = (py * size + pxi) * 4;
            for c in 0..3 {
                px[i + c] = (bg[c] as f64 + w * (fg[c] as f64 - bg[c] as f64)).round() as u8;
            }
            px[i + 3] = (255.0 * a) as u8;
        }
    }
    px
}

pub fn png(size: usize) -> Vec<u8> {
    let px = rgba(size);
    let mut raw = Vec::with_capacity(size * (size * 4 + 1));
    for row in px.chunks(size * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut z, &raw).unwrap();
    let idat = z.finish().unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |t: &[u8], d: &[u8]| {
        out.extend_from_slice(&(d.len() as u32).to_be_bytes());
        let mut c = t.to_vec();
        c.extend_from_slice(d);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(size as u32).to_be_bytes());
    ihdr.extend_from_slice(&(size as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &idat);
    chunk(b"IEND", &[]);
    out
}

fn crc32(b: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &x in b {
        c ^= x as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

/// PNG icons in an .ico file (Windows Vista and later read PNG inside ICO).
pub fn ico() -> Vec<u8> {
    let sizes = [256usize, 48, 32, 16];
    let imgs: Vec<Vec<u8>> = sizes.iter().map(|&n| png(n)).collect();
    let mut b = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut off = 6 + 16 * sizes.len();
    for (i, &n) in sizes.iter().enumerate() {
        let d = if n >= 256 { 0 } else { n as u8 };
        b.extend_from_slice(&[d, d, 0, 0, 1, 0, 32, 0]);
        b.extend_from_slice(&(imgs[i].len() as u32).to_le_bytes());
        b.extend_from_slice(&(off as u32).to_le_bytes());
        off += imgs[i].len();
    }
    for im in imgs {
        b.extend_from_slice(&im);
    }
    b
}
