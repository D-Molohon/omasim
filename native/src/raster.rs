//! Omasim's own readers for the simple picture formats: BMP, ICO, TGA, QOI and PNM.
//! Each gives straight RGBA, 8 bits a channel, after checking the size against the
//! limits and that the file holds the pixels it claims before setting memory aside for
//! them. Every read is bounds-checked: a damaged file is an error, never a crash.

use crate::picture::{Limits, check_size};

/// A decoded picture: width, height and RGBA pixels.
pub type Rgba = (u32, u32, Vec<u8>);

fn short(what: &str) -> String {
    format!("unreadable {}: the file is cut short", what)
}

fn u16le(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32le(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn i32le(b: &[u8], at: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u32be(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// `v` of `max` as 0-255.
fn scale(v: u32, max: u32) -> u8 {
    if max == 0 {
        return 0;
    }
    ((v.min(max) as u64 * 255 + max as u64 / 2) / max as u64) as u8
}

/// The first frame of a picture inside another file (an icon, a BMP, a TIFF's JPEG or
/// WebP chunks).
pub fn embedded(bytes: &[u8], limits: &Limits) -> Result<Rgba, String> {
    let mut out = None;
    let p = crate::picture::decode(bytes, limits, |f, _| {
        if out.is_none() {
            out = Some(f.to_vec());
        }
    })?;
    Ok((p.width, p.height, out.ok_or("no picture in it")?))
}

// ---------- BMP ----------

pub fn bmp_size(b: &[u8]) -> Result<(u32, u32), String> {
    let at = 14;
    let hsize = u32le(b, at).ok_or_else(|| short("BMP"))?;
    let (w, h) = if hsize == 12 {
        (u16le(b, at + 4).ok_or_else(|| short("BMP"))? as i64, u16le(b, at + 6).ok_or_else(|| short("BMP"))? as i16 as i64)
    } else {
        (i32le(b, at + 4).ok_or_else(|| short("BMP"))? as i64, i32le(b, at + 8).ok_or_else(|| short("BMP"))? as i64)
    };
    if w <= 0 || h == 0 || w > u32::MAX as i64 || h.unsigned_abs() > u32::MAX as u64 {
        return Err("unreadable BMP: no size".into());
    }
    Ok((w as u32, h.unsigned_abs() as u32))
}

pub fn bmp(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    if !b.starts_with(b"BM") {
        return Err("not a BMP".into());
    }
    let off = u32le(b, 10).ok_or_else(|| short("BMP"))? as usize;
    dib(b, 14, Some(off), false, limits)
}

/// One colour channel by its bit mask.
#[derive(Clone, Copy)]
struct Mask {
    mask: u32,
    shift: u32,
    max: u32,
}
impl Mask {
    fn new(mask: u32) -> Mask {
        if mask == 0 {
            return Mask { mask: 0, shift: 0, max: 0 };
        }
        let shift = mask.trailing_zeros();
        let bits = (mask >> shift).trailing_ones().min(32);
        Mask { mask, shift, max: if bits >= 32 { u32::MAX } else { (1u32 << bits) - 1 } }
    }
    fn get(&self, v: u32) -> u8 {
        if self.mask == 0 { 0 } else { scale((v & self.mask) >> self.shift, self.max) }
    }
}

/// A device-independent bitmap at `at`: in a BMP file (with the pixels at `pixels`), or
/// in an icon (twice the height, the bottom half a 1-bit see-through mask).
fn dib(b: &[u8], at: usize, pixels: Option<usize>, icon: bool, limits: &Limits) -> Result<Rgba, String> {
    let e = || short("BMP");
    let hsize = u32le(b, at).ok_or_else(e)? as usize;
    let core = hsize == 12;
    if !core && !(16..=1024).contains(&hsize) {
        return Err(format!("unreadable BMP: a header of {} bytes", hsize));
    }
    let (w, mut h, bpp, compression, used) = if core {
        (u16le(b, at + 4).ok_or_else(e)? as i64, u16le(b, at + 6).ok_or_else(e)? as i16 as i64, u16le(b, at + 10).ok_or_else(e)?, 0, 0)
    } else {
        let compression = if hsize >= 20 { u32le(b, at + 16).ok_or_else(e)? } else { 0 };
        let used = if hsize >= 36 { u32le(b, at + 32).ok_or_else(e)? } else { 0 };
        (i32le(b, at + 4).ok_or_else(e)? as i64, i32le(b, at + 8).ok_or_else(e)? as i64, u16le(b, at + 14).ok_or_else(e)?, compression, used)
    };
    // OS/2's own BMPs reuse 3 and 4 for Huffman and 24-bit RLE.
    let os2 = !core && hsize != 40 && hsize != 52 && hsize != 56 && hsize != 108 && hsize != 124;
    if os2 && (compression == 3 || compression == 4) {
        return Err("unreadable BMP: OS/2 Huffman or RLE24 compression isn't supported".into());
    }
    if icon {
        h /= 2;
    }
    let top_down = h < 0;
    if w <= 0 || h == 0 || w > i32::MAX as i64 || h.abs() > i32::MAX as i64 {
        return Err("unreadable BMP: no size".into());
    }
    let (w, h) = (w as u32, h.unsigned_abs() as u32);
    check_size(w, h, limits)?;

    // A PNG or JPEG inside (compression 5 and 4).
    if (compression == 4 || compression == 5) && !os2 {
        let at = pixels.ok_or("unreadable BMP: an embedded picture without its file header")?;
        return embedded(b.get(at..).ok_or_else(e)?, limits);
    }

    // Bit masks: in the header from version 2 on, or after a version 1 header.
    let bitfields = compression == 3 || compression == 6;
    let mut extra = 0;
    let masks = if bitfields {
        let base = if hsize >= 52 { at + 40 } else { extra = if compression == 6 { 16 } else { 12 }; at + hsize };
        let r = u32le(b, base).ok_or_else(e)?;
        let g = u32le(b, base + 4).ok_or_else(e)?;
        let bl = u32le(b, base + 8).ok_or_else(e)?;
        let a = if hsize >= 56 || compression == 6 { u32le(b, base + 12).ok_or_else(e)? } else { 0 };
        Some([r, g, bl, a])
    } else {
        None
    };
    let palette_at = at + hsize + extra;
    let entry = if core { 3 } else { 4 };
    let palette: Vec<[u8; 4]> = if bpp <= 8 {
        let mut n = if used > 0 { used as usize } else { 1usize << bpp };
        n = n.min(256);
        if let Some(px) = pixels {
            n = n.min(px.saturating_sub(palette_at) / entry);
        }
        (0..n)
            .map(|i| {
                let p = b.get(palette_at + i * entry..palette_at + i * entry + 3).ok_or_else(e)?;
                Ok([p[2], p[1], p[0], 255])
            })
            .collect::<Result<_, String>>()?
    } else {
        vec![]
    };
    let start = pixels.unwrap_or(palette_at + palette.len() * entry);
    let data = b.get(start..).ok_or_else(e)?;
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let row_of = |y: u32| if top_down { y } else { h - 1 - y };

    match (compression, bpp) {
        (1, 8) | (2, 4) => {
            // Run-length coded: pixels it skips are see-through.
            let idx = rle(data, w, h, bpp == 4)?;
            for (i, v) in idx.iter().enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                // `rle` has already put the rows top first.
                if let Some(v) = v {
                    let c = palette.get(*v as usize).copied().unwrap_or([0, 0, 0, 255]);
                    let o = (y as usize * w as usize + x as usize) * 4;
                    out[o..o + 4].copy_from_slice(&c);
                }
            }
            return Ok((w, h, out));
        }
        (0, 1 | 2 | 4 | 8 | 16 | 24 | 32) | (3 | 6, 16 | 32) => {}
        (c, d) => return Err(format!("unreadable BMP: {}-bit pixels with compression {}", d, c)),
    }
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    if data.len() < stride * (h as usize - 1) + (w as usize * bpp as usize).div_ceil(8) {
        return Err(short("BMP"));
    }
    let masks = masks.map(|m| m.map(Mask::new)).unwrap_or(if bpp == 16 {
        [Mask::new(0x7c00), Mask::new(0x3e0), Mask::new(0x1f), Mask::new(0)]
    } else {
        [Mask::new(0xff0000), Mask::new(0xff00), Mask::new(0xff), Mask::new(0)]
    });
    // A 32-bit BMP without masks may or may not use its fourth byte for alpha: it does if
    // any pixel isn't fully see-through.
    let plain32 = bpp == 32 && !bitfields;
    let mut any_alpha = false;
    for y in 0..h {
        let row = &data[y as usize * stride..];
        let o = row_of(y) as usize * w as usize * 4;
        for x in 0..w as usize {
            let c = match bpp {
                1 | 2 | 4 | 8 => {
                    let bits = bpp as usize;
                    let byte = row[x * bits / 8];
                    let shift = 8 - bits - (x * bits % 8);
                    let i = (byte >> shift) & ((1u16 << bits) - 1) as u8;
                    palette.get(i as usize).copied().unwrap_or([0, 0, 0, 255])
                }
                24 => [row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255],
                16 | 32 => {
                    let v = if bpp == 16 { u16::from_le_bytes([row[x * 2], row[x * 2 + 1]]) as u32 } else { u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().unwrap()) };
                    if plain32 {
                        any_alpha |= row[x * 4 + 3] != 0;
                        [row[x * 4 + 2], row[x * 4 + 1], row[x * 4], row[x * 4 + 3]]
                    } else {
                        let a = if masks[3].mask != 0 { masks[3].get(v) } else { 255 };
                        [masks[0].get(v), masks[1].get(v), masks[2].get(v), a]
                    }
                }
                _ => unreachable!(),
            };
            out[o + x * 4..o + x * 4 + 4].copy_from_slice(&c);
        }
    }
    if plain32 && !any_alpha {
        out.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    }
    // An icon's see-through mask, unless its pixels carry their own alpha.
    if icon && !(bpp == 32 && (any_alpha || bitfields)) {
        let mstride = (w as usize).div_ceil(32) * 4;
        let mask_at = stride * h as usize;
        if let Some(m) = data.get(mask_at..mask_at + mstride * h as usize) {
            for y in 0..h as usize {
                let o = row_of(y as u32) as usize * w as usize * 4;
                for x in 0..w as usize {
                    if m[y * mstride + x / 8] >> (7 - x % 8) & 1 == 1 {
                        out[o + x * 4 + 3] = 0;
                    }
                }
            }
        }
    }
    Ok((w, h, out))
}

/// A BMP's RLE8 or RLE4 pixels, bottom row first, None where it skipped.
fn rle(d: &[u8], w: u32, h: u32, four: bool) -> Result<Vec<Option<u8>>, String> {
    let mut out = vec![None; w as usize * h as usize];
    let (mut x, mut y, mut i) = (0usize, 0usize, 0usize);
    let (w, h) = (w as usize, h as usize);
    let mut put = |x: usize, y: usize, v: u8| {
        if x < w && y < h {
            out[y * w + x] = Some(v);
        }
    };
    while i + 1 < d.len() && y < h {
        let (n, c) = (d[i] as usize, d[i + 1]);
        i += 2;
        if n > 0 {
            for k in 0..n {
                let v = if four { if k % 2 == 0 { c >> 4 } else { c & 15 } } else { c };
                put(x, y, v);
                x += 1;
            }
            continue;
        }
        match c {
            0 => {
                x = 0;
                y += 1;
            }
            1 => break,
            2 => {
                let (dx, dy) = (*d.get(i).ok_or_else(|| short("BMP"))? as usize, *d.get(i + 1).ok_or_else(|| short("BMP"))? as usize);
                i += 2;
                x += dx;
                y += dy;
            }
            n => {
                let n = n as usize;
                let bytes = if four { n.div_ceil(2) } else { n };
                let run = d.get(i..i + bytes).ok_or_else(|| short("BMP"))?;
                for k in 0..n {
                    let v = if four { if k % 2 == 0 { run[k / 2] >> 4 } else { run[k / 2] & 15 } } else { run[k] };
                    put(x, y, v);
                    x += 1;
                }
                i += bytes + bytes % 2;
            }
        }
    }
    // Rows were counted from the bottom; `dib` places them.
    let mut flipped = vec![None; w * h];
    for row in 0..h {
        flipped[(h - 1 - row) * w..(h - row) * w].copy_from_slice(&out[row * w..(row + 1) * w]);
    }
    Ok(flipped)
}

// ---------- ICO and CUR ----------

/// The icon's largest picture (the most pixels, then the most colours).
fn ico_entry(b: &[u8]) -> Result<(usize, usize), String> {
    let n = u16le(b, 4).ok_or_else(|| short("ICO"))? as usize;
    let mut best: Option<((u32, u16), usize, usize)> = None;
    for i in 0..n {
        let e = b.get(6 + 16 * i..22 + 16 * i).ok_or_else(|| short("ICO"))?;
        let w = if e[0] == 0 { 256 } else { e[0] as u32 };
        let h = if e[1] == 0 { 256 } else { e[1] as u32 };
        let bpp = u16::from_le_bytes([e[6], e[7]]);
        let size = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
        let at = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        if at.checked_add(size).is_none_or(|end| end > b.len()) {
            continue;
        }
        let key = (w * h, bpp);
        if best.is_none_or(|(k, _, _)| key > k) {
            best = Some((key, at, size));
        }
    }
    best.map(|(_, a, s)| (a, s)).ok_or_else(|| "unreadable ICO: no picture in it".into())
}

pub fn ico_size(b: &[u8]) -> Result<(u32, u32), String> {
    let (at, size) = ico_entry(b)?;
    let d = &b[at..at + size];
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        return crate::picture::size(d);
    }
    let w = i32le(d, 4).ok_or_else(|| short("ICO"))?;
    let h = i32le(d, 8).ok_or_else(|| short("ICO"))?;
    if w <= 0 || h == 0 {
        return Err("unreadable ICO: no size".into());
    }
    Ok((w as u32, (h.unsigned_abs() / 2).max(1)))
}

pub fn ico(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    let (at, size) = ico_entry(b)?;
    let d = &b[at..at + size];
    if d.starts_with(b"\x89PNG\r\n\x1a\n") {
        return embedded(d, limits);
    }
    dib(d, 0, None, true, limits).map_err(|e| e.replace("BMP", "ICO"))
}

// ---------- TGA ----------

pub fn tga_size(b: &[u8]) -> Result<(u32, u32), String> {
    let w = u16le(b, 12).ok_or_else(|| short("TGA"))? as u32;
    let h = u16le(b, 14).ok_or_else(|| short("TGA"))? as u32;
    if w == 0 || h == 0 {
        return Err("unreadable TGA: no size".into());
    }
    Ok((w, h))
}

pub fn tga(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    let e = || short("TGA");
    if b.len() < 18 {
        return Err(e());
    }
    let (idlen, cmtype, itype) = (b[0] as usize, b[1], b[2]);
    let (cmfirst, cmlen, cmbits) = (u16le(b, 3).unwrap() as usize, u16le(b, 5).unwrap() as usize, b[7]);
    let (w, h) = tga_size(b)?;
    let (depth, desc) = (b[16], b[17]);
    check_size(w, h, limits)?;
    let alpha_bits = desc & 15;
    let (right_to_left, top) = (desc & 0x10 != 0, desc & 0x20 != 0);
    let rle = itype >= 9;
    let base = itype & 7;
    if !matches!(base, 1..=3) {
        return Err(format!("unreadable TGA: picture type {}", itype));
    }

    // Whether the fourth channel is alpha: the header says it has alpha bits, or the
    // newer files' extension area says so (3, or 4 for premultiplied).
    let footer = b.len() >= 44 && b.ends_with(b"TRUEVISION-XFILE.\0");
    let attr = footer
        .then(|| u32le(b, b.len() - 26))
        .flatten()
        .filter(|&o| o != 0)
        .and_then(|o| b.get(o as usize + 494).copied());
    let premultiplied = attr == Some(4);
    let use_alpha = match attr {
        Some(3 | 4) => true,
        Some(0..=2) => false,
        _ => alpha_bits > 0,
    };

    let colour = |p: &[u8], bits: u8| -> [u8; 4] {
        match bits {
            15 | 16 => {
                let v = u16::from_le_bytes([p[0], p[1]]);
                let c = |s: u16| scale(((v >> s) & 31) as u32, 31);
                let a = if bits == 16 && use_alpha && alpha_bits > 0 { if v & 0x8000 != 0 { 255 } else { 0 } } else { 255 };
                [c(10), c(5), c(0), a]
            }
            24 => [p[2], p[1], p[0], 255],
            32 => [p[2], p[1], p[0], if use_alpha { p[3] } else { 255 }],
            _ => [p[0], p[0], p[0], 255],
        }
    };
    let mut at = 18 + idlen;
    let map: Vec<[u8; 4]> = if cmtype == 1 {
        let size = (cmbits as usize).div_ceil(8);
        if !matches!(cmbits, 15 | 16 | 24 | 32) {
            return Err(format!("unreadable TGA: {}-bit colour map", cmbits));
        }
        let m = b.get(at..at + cmlen * size).ok_or_else(e)?;
        at += cmlen * size;
        m.chunks_exact(size).map(|p| colour(p, cmbits)).collect()
    } else {
        vec![]
    };
    let size = (depth as usize).div_ceil(8);
    let ok = match base {
        1 => matches!(depth, 8 | 16) && cmtype == 1,
        2 => matches!(depth, 15 | 16 | 24 | 32),
        _ => matches!(depth, 8 | 16),
    };
    if !ok {
        return Err(format!("unreadable TGA: {}-bit pixels in picture type {}", depth, itype));
    }
    let n = w as usize * h as usize;
    // The pixels as stored, unpacked from runs.
    let raw: std::borrow::Cow<[u8]> = if rle {
        let mut out = Vec::with_capacity((n * size).min(b.len() * 128));
        let mut i = at;
        while out.len() < n * size {
            let hdr = *b.get(i).ok_or_else(e)?;
            i += 1;
            let count = (hdr & 0x7f) as usize + 1;
            if hdr & 0x80 != 0 {
                let p = b.get(i..i + size).ok_or_else(e)?;
                i += size;
                for _ in 0..count {
                    out.extend_from_slice(p);
                }
            } else {
                out.extend_from_slice(b.get(i..i + count * size).ok_or_else(e)?);
                i += count * size;
            }
        }
        out.truncate(n * size);
        out.into()
    } else {
        b.get(at..at + n * size).ok_or_else(e)?.into()
    };
    let mut out = vec![0u8; n * 4];
    let mut any = false;
    for i in 0..n {
        let p = &raw[i * size..i * size + size];
        let c = match base {
            1 => {
                let idx = if size == 2 { u16::from_le_bytes([p[0], p[1]]) as usize } else { p[0] as usize };
                map.get(idx.wrapping_sub(cmfirst)).copied().unwrap_or([0, 0, 0, 255])
            }
            2 => colour(p, depth),
            _ => [p[0], p[0], p[0], if size == 2 && use_alpha { p[1] } else { 255 }],
        };
        any |= c[3] != 0;
        let (x, y) = (i % w as usize, i / w as usize);
        let x = if right_to_left { w as usize - 1 - x } else { x };
        let y = if top { y } else { h as usize - 1 - y };
        let o = (y * w as usize + x) * 4;
        out[o..o + 4].copy_from_slice(&c);
    }
    if !any {
        // Alpha that's nothing anywhere wasn't meant as alpha.
        out.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    } else if premultiplied {
        for p in out.as_chunks_mut::<4>().0 {
            let a = p[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
    Ok((w, h, out))
}

// ---------- QOI ----------

pub fn qoi_size(b: &[u8]) -> Result<(u32, u32), String> {
    let w = u32be(b, 4).ok_or_else(|| short("QOI"))?;
    let h = u32be(b, 8).ok_or_else(|| short("QOI"))?;
    if w == 0 || h == 0 {
        return Err("unreadable QOI: no size".into());
    }
    Ok((w, h))
}

/// The Quite OK Image format, as its specification describes it.
pub fn qoi(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    if !b.starts_with(b"qoif") || b.len() < 14 {
        return Err(short("QOI"));
    }
    let (w, h) = qoi_size(b)?;
    check_size(w, h, limits)?;
    let n = w as usize * h as usize;
    // Each op makes at least one pixel from one byte, or up to 62 from a run byte.
    if n > (b.len() - 14).saturating_mul(62) {
        return Err(short("QOI"));
    }
    let mut out = Vec::with_capacity(n * 4);
    let mut seen = [[0u8; 4]; 64];
    let mut px = [0u8, 0, 0, 255];
    let mut i = 14;
    let hash = |p: [u8; 4]| (p[0] as usize * 3 + p[1] as usize * 5 + p[2] as usize * 7 + p[3] as usize * 11) % 64;
    while out.len() < n * 4 {
        let op = *b.get(i).ok_or_else(|| short("QOI"))?;
        i += 1;
        let mut run = 1;
        match op {
            0xfe => {
                let p = b.get(i..i + 3).ok_or_else(|| short("QOI"))?;
                px[..3].copy_from_slice(p);
                i += 3;
            }
            0xff => {
                let p = b.get(i..i + 4).ok_or_else(|| short("QOI"))?;
                px.copy_from_slice(p);
                i += 4;
            }
            _ => match op >> 6 {
                0 => px = seen[op as usize & 63],
                1 => {
                    px[0] = px[0].wrapping_add((op >> 4 & 3).wrapping_sub(2));
                    px[1] = px[1].wrapping_add((op >> 2 & 3).wrapping_sub(2));
                    px[2] = px[2].wrapping_add((op & 3).wrapping_sub(2));
                }
                2 => {
                    let next = *b.get(i).ok_or_else(|| short("QOI"))?;
                    i += 1;
                    let dg = (op & 63).wrapping_sub(32);
                    px[0] = px[0].wrapping_add(dg.wrapping_sub(8).wrapping_add(next >> 4));
                    px[1] = px[1].wrapping_add(dg);
                    px[2] = px[2].wrapping_add(dg.wrapping_sub(8).wrapping_add(next & 15));
                }
                _ => run = (op & 63) as usize + 1,
            },
        }
        seen[hash(px)] = px;
        for _ in 0..run.min(n - out.len() / 4) {
            out.extend_from_slice(&px);
        }
    }
    Ok((w, h, out))
}

// ---------- PNM (PBM, PGM, PPM, PAM) ----------

/// Reads a PNM header's whitespace-separated numbers, skipping `#` comments.
struct Words<'a> {
    b: &'a [u8],
    i: usize,
}
impl Words<'_> {
    fn skip(&mut self) {
        while let Some(&c) = self.b.get(self.i) {
            if c == b'#' {
                while self.b.get(self.i).is_some_and(|&c| c != b'\n' && c != b'\r') {
                    self.i += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.i += 1;
            } else {
                break;
            }
        }
    }
    fn num(&mut self) -> Result<u32, String> {
        self.skip();
        let start = self.i;
        while self.b.get(self.i).is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        std::str::from_utf8(&self.b[start..self.i])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "unreadable PNM: a number is missing".to_string())
    }
}

struct PnmHeader {
    kind: u8,
    w: u32,
    h: u32,
    max: u32,
    depth: usize,
    /// Where the pixels start.
    at: usize,
}

fn pnm_header(b: &[u8]) -> Result<PnmHeader, String> {
    let kind = *b.get(1).ok_or_else(|| short("PNM"))?;
    if kind == b'7' {
        // PAM: KEY VALUE lines, up to ENDHDR.
        let (mut w, mut h, mut depth, mut max) = (0, 0, 0, 0);
        let mut tuple = String::new();
        let mut i = 3;
        loop {
            let end = b[i.min(b.len())..].iter().position(|&c| c == b'\n').ok_or_else(|| short("PAM"))? + i;
            let line = std::str::from_utf8(&b[i..end]).map_err(|_| "unreadable PAM: header".to_string())?.trim();
            i = end + 1;
            let mut it = line.split_whitespace();
            let num = |v: Option<&str>| v.and_then(|v| v.parse::<u32>().ok()).ok_or_else(|| "unreadable PAM: a number is missing".to_string());
            match it.next() {
                Some("ENDHDR") => break,
                Some("WIDTH") => w = num(it.next())?,
                Some("HEIGHT") => h = num(it.next())?,
                Some("DEPTH") => depth = num(it.next())? as usize,
                Some("MAXVAL") => max = num(it.next())?,
                Some("TUPLTYPE") => tuple.push_str(it.next().unwrap_or("")),
                _ => {}
            }
        }
        if !(1..=4).contains(&depth) {
            return Err(format!("unreadable PAM: {} channels ({})", depth, tuple));
        }
        return Ok(PnmHeader { kind, w, h, max, depth, at: i });
    }
    let mut r = Words { b, i: 2 };
    let w = r.num()?;
    let h = r.num()?;
    let max = if matches!(kind, b'1' | b'4') { 1 } else { r.num()? };
    // One whitespace character ends a binary header.
    let at = r.i + 1;
    let depth = if matches!(kind, b'3' | b'6') { 3 } else { 1 };
    Ok(PnmHeader { kind, w, h, max, depth, at })
}

pub fn pnm_size(b: &[u8]) -> Result<(u32, u32), String> {
    let p = pnm_header(b)?;
    if p.w == 0 || p.h == 0 {
        return Err("unreadable PNM: no size".into());
    }
    Ok((p.w, p.h))
}

pub fn pnm(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    let p = pnm_header(b)?;
    if p.w == 0 || p.h == 0 {
        return Err("unreadable PNM: no size".into());
    }
    if p.max == 0 || p.max > 65535 {
        return Err(format!("unreadable PNM: a maximum value of {}", p.max));
    }
    check_size(p.w, p.h, limits)?;
    let n = p.w as usize * p.h as usize;
    let wide = p.max > 255;
    // The samples, from text or binary.
    let samples: Vec<u32> = match p.kind {
        b'1' => {
            // Bits as characters, whitespace optional; 1 is black.
            let mut out = Vec::with_capacity(n);
            let mut i = p.at - 1;
            while out.len() < n {
                match *b.get(i).ok_or_else(|| short("PBM"))? {
                    b'0' => out.push(1),
                    b'1' => out.push(0),
                    b'#' => {
                        while b.get(i).is_some_and(|&c| c != b'\n') {
                            i += 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            out
        }
        b'2' | b'3' => {
            let mut r = Words { b, i: p.at - 1 };
            let count = n * p.depth;
            // Each number takes at least two bytes.
            if count > b.len() {
                return Err(short("PNM"));
            }
            (0..count).map(|_| r.num()).collect::<Result<_, _>>()?
        }
        b'4' => {
            let stride = (p.w as usize).div_ceil(8);
            let d = b.get(p.at..p.at + stride * p.h as usize).ok_or_else(|| short("PBM"))?;
            (0..n)
                .map(|i| {
                    let (x, y) = (i % p.w as usize, i / p.w as usize);
                    1 - (d[y * stride + x / 8] >> (7 - x % 8) & 1) as u32
                })
                .collect()
        }
        b'5' | b'6' | b'7' => {
            let size = if wide { 2 } else { 1 };
            let d = b.get(p.at..p.at + n * p.depth * size).ok_or_else(|| short("PNM"))?;
            if wide {
                d.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]]) as u32).collect()
            } else {
                d.iter().map(|&v| v as u32).collect()
            }
        }
        k => return Err(format!("unreadable PNM: type P{}", k as char)),
    };
    let max = p.max;
    let mut out = vec![0u8; n * 4];
    for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let s = &samples[i * p.depth..i * p.depth + p.depth];
        let v = |k: usize| scale(s[k], max);
        let c = match p.depth {
            1 => [v(0), v(0), v(0), 255],
            2 => [v(0), v(0), v(0), v(1)],
            3 => [v(0), v(1), v(2), 255],
            _ => [v(0), v(1), v(2), v(3)],
        };
        px.copy_from_slice(&c);
    }
    Ok((p.w, p.h, out))
}
