//! TIFF, read by Omasim itself: classic and BigTIFF, either byte order, strips or tiles,
//! chunky or planar, every photometric interpretation a picture can be shown from
//! (black or white is zero, RGB, palette, mask, CMYK, YCbCr with or without chroma
//! subsampling, CIE, ICC and ITU L*a*b*), 1 to 64 bits a sample (unsigned, signed or
//! floating point; signed and floating-point pictures are stretched to their own range
//! when it isn't 0 to 1), associated or unassociated alpha, both predictors, fill order,
//! and orientation. It decompresses PackBits, LZW (old and new style), Deflate, JPEG (old
//! and new style), WebP, and CCITT fax (Modified Huffman, Group 3 one- and two-
//! dimensional, Group 4); the codecs other than PackBits and the fax line logic come from
//! fuzzed crates Omasim already has (weezl, flate2, zune-jpeg, image-webp; fax's code
//! tables). It reads the first full-size page (skipping thumbnails), or the largest
//! picture there is when every page is reduced (a camera's DNG, whose raw data isn't a
//! picture). Every read is bounds-checked, and each chunk decompresses to no more than
//! it should hold.

use crate::picture::{Limits, check_size};
use crate::raster::Rgba;
use std::io::Read;

const ERR: &str = "unreadable TIFF";

fn bad(why: &str) -> String {
    format!("{}: {}", ERR, why)
}

/// The file, with its byte order and offset size.
struct File<'a> {
    b: &'a [u8],
    le: bool,
    big: bool,
}

impl File<'_> {
    fn bytes(&self, at: u64, n: u64) -> Result<&[u8], String> {
        let end = at.checked_add(n).ok_or_else(|| bad("an offset past the end"))?;
        self.b.get(at as usize..end as usize).ok_or_else(|| bad("the file is cut short"))
    }
    fn uint(&self, at: u64, n: u64) -> Result<u64, String> {
        let s = self.bytes(at, n)?;
        let mut v = 0u64;
        for i in 0..n as usize {
            let byte = if self.le { s[n as usize - 1 - i] } else { s[i] };
            v = v << 8 | byte as u64;
        }
        Ok(v)
    }
}

/// One tag: its type, count, and where its values are.
#[derive(Clone, Copy)]
struct Entry {
    kind: u16,
    count: u64,
    at: u64,
}

fn type_size(kind: u16) -> u64 {
    match kind {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => 0,
    }
}

struct Ifd {
    tags: std::collections::HashMap<u16, Entry>,
    next: u64,
}

fn read_ifd(f: &File, at: u64) -> Result<Ifd, String> {
    let (count_size, entry_size, value_size) = if f.big { (8, 20, 8) } else { (2, 12, 4) };
    let n = f.uint(at, count_size)?;
    if n > 4096 {
        return Err(bad("a directory of too many tags"));
    }
    let mut tags = std::collections::HashMap::new();
    for i in 0..n {
        let e = at + count_size + i * entry_size;
        let tag = f.uint(e, 2)? as u16;
        let kind = f.uint(e + 2, 2)? as u16;
        let count = f.uint(e + 4, value_size)?;
        let size = type_size(kind);
        if size == 0 {
            continue;
        }
        let total = count.checked_mul(size).ok_or_else(|| bad("a tag too big"))?;
        let vat = e + 4 + value_size;
        let at = if total <= value_size { vat } else { f.uint(vat, value_size)? };
        if total > f.b.len() as u64 {
            return Err(bad("a tag bigger than the file"));
        }
        tags.insert(tag, Entry { kind, count, at });
    }
    let next = f.uint(at + count_size + n * entry_size, value_size)?;
    Ok(Ifd { tags, next })
}

impl Ifd {
    /// A tag's values as numbers (rationals divided out).
    fn nums(&self, f: &File, tag: u16) -> Result<Option<Vec<f64>>, String> {
        let Some(e) = self.tags.get(&tag) else { return Ok(None) };
        let size = type_size(e.kind);
        let mut out = Vec::with_capacity(e.count.min(1 << 20) as usize);
        for i in 0..e.count {
            let at = e.at + i * size;
            let v = match e.kind {
                1 | 7 | 3 | 4 | 13 | 16 | 18 => f.uint(at, size)? as f64,
                6 => f.uint(at, 1)? as u8 as i8 as f64,
                8 => f.uint(at, 2)? as u16 as i16 as f64,
                9 => f.uint(at, 4)? as u32 as i32 as f64,
                17 => f.uint(at, 8)? as i64 as f64,
                5 => {
                    let (n, d) = (f.uint(at, 4)? as f64, f.uint(at + 4, 4)? as f64);
                    if d == 0.0 { 0.0 } else { n / d }
                }
                10 => {
                    let (n, d) = (f.uint(at, 4)? as u32 as i32 as f64, f.uint(at + 4, 4)? as u32 as i32 as f64);
                    if d == 0.0 { 0.0 } else { n / d }
                }
                11 => f32::from_bits(f.uint(at, 4)? as u32) as f64,
                12 => f64::from_bits(f.uint(at, 8)?),
                _ => continue,
            };
            out.push(v);
        }
        Ok(Some(out))
    }
    fn ints(&self, f: &File, tag: u16) -> Result<Option<Vec<u64>>, String> {
        Ok(self.nums(f, tag)?.map(|v| v.into_iter().map(|x| if x.is_finite() && x > 0.0 { x as u64 } else { 0 }).collect()))
    }
    fn int(&self, f: &File, tag: u16, default: u64) -> Result<u64, String> {
        Ok(self.ints(f, tag)?.and_then(|v| v.first().copied()).unwrap_or(default))
    }
    fn raw(&self, f: &File, tag: u16) -> Result<Option<Vec<u8>>, String> {
        let Some(e) = self.tags.get(&tag) else { return Ok(None) };
        Ok(Some(f.bytes(e.at, e.count * type_size(e.kind))?.to_vec()))
    }
}

fn open(b: &[u8]) -> Result<File<'_>, String> {
    let le = match b.get(..2) {
        Some(b"II") => true,
        Some(b"MM") => false,
        _ => return Err("not a TIFF".into()),
    };
    let mut f = File { b, le, big: false };
    match f.uint(2, 2)? {
        42 => {}
        43 => {
            if f.uint(4, 2)? != 8 {
                return Err(bad("a BigTIFF with offsets that aren't 8 bytes"));
            }
            f.big = true;
        }
        v => return Err(bad(&format!("version {}", v))),
    }
    Ok(f)
}

const DISPLAYABLE: [u64; 10] = [0, 1, 2, 3, 4, 5, 6, 8, 9, 10];

/// The page to show: the first full-size one, or the largest when there's none.
fn choose(f: &File) -> Result<Ifd, String> {
    let mut at = if f.big { f.uint(8, 8)? } else { f.uint(4, 4)? };
    let mut seen = std::collections::HashSet::new();
    let mut best: Option<(u64, Ifd)> = None;
    while at != 0 && seen.len() < 256 && seen.insert(at) {
        let ifd = read_ifd(f, at)?;
        at = ifd.next;
        let sub = ifd.int(f, 254, 0)?;
        let old_reduced = ifd.int(f, 255, 1)? == 2;
        let photometric = ifd.int(f, 262, 99)?;
        let (w, h) = (ifd.int(f, 256, 0)?, ifd.int(f, 257, 0)?);
        let shows = w > 0 && h > 0 && (DISPLAYABLE.contains(&photometric) || photometric == 99);
        if !shows {
            continue;
        }
        if sub & 5 == 0 && !old_reduced {
            return Ok(ifd);
        }
        if sub & 4 == 0 && best.as_ref().is_none_or(|(n, _)| w * h > *n) {
            best = Some((w * h, ifd));
        }
    }
    best.map(|(_, i)| i).ok_or_else(|| bad("no page in it Omasim can show"))
}

pub fn size(b: &[u8]) -> Result<(u32, u32), String> {
    let f = open(b)?;
    let ifd = choose(&f)?;
    let (w, h) = (ifd.int(&f, 256, 0)?, ifd.int(&f, 257, 0)?);
    if w == 0 || h == 0 || w > u32::MAX as u64 || h > u32::MAX as u64 {
        return Err(bad("no size"));
    }
    Ok(if ifd.int(&f, 274, 1)? >= 5 { (h as u32, w as u32) } else { (w as u32, h as u32) })
}

/// How a page is laid out and coloured.
struct Page {
    w: u32,
    h: u32,
    bits: Vec<u32>,
    spp: usize,
    format: u64,
    photometric: u64,
    compression: u64,
    planar: bool,
    predictor: u64,
    fill_lsb: bool,
    /// Chunk size: strips are the image's width.
    tiled: bool,
    cw: u32,
    ch: u32,
    across: u32,
    down: u32,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    subsampling: (u32, u32),
    /// The alpha sample, and whether colours are premultiplied by it.
    alpha: Option<(usize, bool)>,
    palette: Vec<u16>,
    coefficients: [f64; 3],
    reference: [f64; 6],
    decode_lab: [f64; 6],
    jpeg_tables: Option<Vec<u8>>,
    t4: u64,
    orientation: u64,
}

fn page(f: &File, ifd: &Ifd) -> Result<Page, String> {
    let w = ifd.int(f, 256, 0)?;
    let h = ifd.int(f, 257, 0)?;
    if w == 0 || h == 0 || w > u32::MAX as u64 || h > u32::MAX as u64 {
        return Err(bad("no size"));
    }
    let (w, h) = (w as u32, h as u32);
    let spp = ifd.int(f, 277, 1)?.clamp(1, 64) as usize;
    let mut bits: Vec<u32> = ifd.ints(f, 258)?.unwrap_or_default().into_iter().map(|b| b as u32).collect();
    if bits.is_empty() {
        bits = vec![1];
    }
    while bits.len() < spp {
        bits.push(*bits.last().unwrap());
    }
    bits.truncate(spp);
    if bits.iter().any(|&b| b == 0 || b > 64) {
        return Err(bad(&format!("{:?} bits a sample", bits)));
    }
    let format = ifd.int(f, 339, 1)?;
    if !matches!(format, 1..=4) {
        return Err(bad("complex-number samples"));
    }
    let compression = ifd.int(f, 259, 1)?;
    let photometric = match ifd.int(f, 262, 99)? {
        99 => {
            if spp >= 3 { 2 } else { 1 }
        }
        p => p,
    };
    if !DISPLAYABLE.contains(&photometric) {
        return Err(bad(&format!("photometric interpretation {} isn't a picture Omasim can show", photometric)));
    }
    let planar = ifd.int(f, 284, 1)? == 2 && spp > 1;
    let tiled = ifd.tags.contains_key(&322);
    let (cw, ch, offsets, counts) = if tiled {
        let tw = ifd.int(f, 322, 0)?;
        let th = ifd.int(f, 323, 0)?;
        if tw == 0 || th == 0 || tw > 1 << 16 || th > 1 << 16 {
            return Err(bad("tiles with no size"));
        }
        (tw as u32, th as u32, ifd.ints(f, 324)?.unwrap_or_default(), ifd.ints(f, 325)?)
    } else {
        let rps = ifd.int(f, 278, h as u64)?.clamp(1, h as u64) as u32;
        (w, rps, ifd.ints(f, 273)?.unwrap_or_default(), ifd.ints(f, 279)?)
    };
    let across = w.div_ceil(cw);
    let down = h.div_ceil(ch);
    let planes = if planar { spp } else { 1 };
    let need = across as usize * down as usize * planes;
    if offsets.len() < need && compression != 6 {
        return Err(bad("fewer strips or tiles than the picture needs"));
    }
    // Without byte counts (allowed for uncompressed pictures) each chunk runs to the next.
    let counts = counts.unwrap_or_else(|| offsets.iter().map(|&o| (f.b.len() as u64).saturating_sub(o)).collect());
    let extra: Vec<u64> = ifd.ints(f, 338)?.unwrap_or_default();
    let colour_samples = match photometric {
        0 | 1 | 3 | 4 => 1,
        5 => 4.min(spp),
        _ => 3,
    };
    if spp < colour_samples || (photometric == 5 && spp < 3) {
        return Err(bad(&format!("{} samples a pixel for photometric interpretation {}", spp, photometric)));
    }
    let alpha = if spp > colour_samples {
        let first_extra = spp - extra.len().min(spp);
        let idx = extra.iter().position(|&e| e == 1 || e == 2).map(|i| first_extra + i);
        match idx {
            Some(i) => Some((i, extra[i - first_extra] == 1)),
            // One unexplained extra sample is alpha in practice.
            None if spp == colour_samples + 1 && extra.first().is_none_or(|&e| e == 0) => Some((colour_samples, false)),
            None => None,
        }
    } else {
        None
    };
    let palette = if photometric == 3 {
        let p: Vec<u16> = ifd.ints(f, 320)?.unwrap_or_default().into_iter().map(|v| v as u16).collect();
        if p.len() < 3 {
            return Err(bad("a palette picture without its palette"));
        }
        p
    } else {
        vec![]
    };
    let coeff = ifd.nums(f, 529)?.unwrap_or_default();
    let coefficients = if coeff.len() >= 3 { [coeff[0], coeff[1], coeff[2]] } else { [0.299, 0.587, 0.114] };
    let rb = ifd.nums(f, 532)?.unwrap_or_default();
    let max0 = ((1u64 << bits[0].min(32)) - 1) as f64;
    let half = ((1u64 << bits[0].min(32)) / 2) as f64;
    let reference = if rb.len() >= 6 {
        [rb[0], rb[1], rb[2], rb[3], rb[4], rb[5]]
    } else if photometric == 6 {
        [0.0, max0, half, max0, half, max0]
    } else {
        [0.0, max0, 0.0, max0, 0.0, max0]
    };
    let dl = ifd.nums(f, 433)?.unwrap_or_default();
    let decode_lab = if dl.len() >= 6 { [dl[0], dl[1], dl[2], dl[3], dl[4], dl[5]] } else { [0.0, 100.0, -85.0, 85.0, -75.0, 125.0] };
    let ss = ifd.ints(f, 530)?.unwrap_or_default();
    let subsampling = if photometric == 6 && compression != 7 && ss.len() >= 2 {
        (ss[0].clamp(1, 4) as u32, ss[1].clamp(1, 4) as u32)
    } else if photometric == 6 && compression != 7 && ss.is_empty() {
        (2, 2)
    } else {
        (1, 1)
    };
    Ok(Page {
        w,
        h,
        bits,
        spp,
        format,
        photometric,
        compression,
        planar,
        predictor: ifd.int(f, 317, 1)?,
        fill_lsb: ifd.int(f, 266, 1)? == 2,
        tiled,
        cw,
        ch,
        across,
        down,
        offsets,
        counts,
        subsampling,
        alpha,
        palette,
        coefficients,
        reference,
        decode_lab,
        jpeg_tables: ifd.raw(f, 347)?,
        t4: if compression == 4 { ifd.int(f, 293, 0)? } else { ifd.int(f, 292, 0)? },
        orientation: ifd.int(f, 274, 1)?,
    })
}

// ---------- Decompression ----------

fn packbits(d: &[u8], want: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(want);
    let mut i = 0;
    while i < d.len() && out.len() < want {
        let n = d[i] as i8;
        i += 1;
        if n >= 0 {
            let len = n as usize + 1;
            let end = (i + len).min(d.len());
            out.extend_from_slice(&d[i..end]);
            i = end;
        } else if n != -128 {
            // The next byte, 1 - n times.
            if let Some(&v) = d.get(i) {
                out.extend(std::iter::repeat_n(v, (1 - n as i32) as usize));
            }
            i += 1;
        }
    }
    out.truncate(want);
    out
}

fn lzw(d: &[u8], want: usize) -> Result<Vec<u8>, String> {
    // Old-style (before TIFF 5) LZW is least-significant bit first.
    let old = d.len() >= 2 && d[0] == 0 && d[1] & 1 == 1;
    let mut dec = if old {
        weezl::decode::Decoder::new(weezl::BitOrder::Lsb, 8)
    } else {
        weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
    };
    let mut out = vec![0u8; want];
    let (mut inp, mut filled) = (d, 0);
    while filled < want {
        let r = dec.decode_bytes(inp, &mut out[filled..]);
        filled += r.consumed_out;
        inp = &inp[r.consumed_in..];
        match r.status {
            Ok(weezl::LzwStatus::Ok) if r.consumed_in > 0 || r.consumed_out > 0 => {}
            Ok(_) => break,
            // Many writers end without an end code, or with junk after the data.
            Err(_) if filled > 0 => break,
            Err(e) => return Err(bad(&format!("LZW: {}", e))),
        }
    }
    out.truncate(filled);
    Ok(out)
}

fn deflate(d: &[u8], want: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(want);
    match flate2::read::ZlibDecoder::new(d).take(want as u64).read_to_end(&mut out) {
        Ok(_) => Ok(out),
        Err(_) if !out.is_empty() => Ok(out),
        Err(e) => Err(bad(&format!("Deflate: {}", e))),
    }
}

/// CCITT fax: `rows` lines of `w` pixels as packed bits, 1 for black.
fn fax(d: &[u8], w: u32, rows: u32, compression: u64, t4: u64) -> Result<Vec<u8>, String> {
    use fax::BitReader;
    use fax::maps::{Mode, black, mode, white};
    if w > u16::MAX as u32 {
        return Err(bad("a fax picture wider than 65,535 pixels"));
    }
    let two_d_allowed = compression == 4 || (compression == 3 && t4 & 1 == 1);
    if (compression == 3 && t4 & 2 != 0) || (compression == 4 && t4 & 2 != 0) {
        return Err(bad("uncompressed mode in fax data isn't supported"));
    }
    let stride = (w as usize).div_ceil(8);
    let mut out = vec![0u8; stride * rows as usize];
    let mut r = fax::slice_reader(d);
    let run = |r: &mut fax::ByteReader<_>, black_run: bool| -> Option<u32> {
        let mut sum = 0u32;
        loop {
            let n = if black_run { black::decode(r)? } else { white::decode(r)? } as u32;
            sum += n;
            if n < 64 {
                return Some(sum);
            }
            if sum > 1 << 20 {
                return None;
            }
        }
    };
    let mut reference: Vec<u32> = vec![];
    let w32 = w;
    for row in 0..rows as usize {
        let mut two_d = compression == 4;
        if compression == 3 {
            // An end-of-line code (after fill zeros) starts each line.
            let mut zeros = 0;
            loop {
                match r.peek(12) {
                    Some(1) => {
                        let _ = r.consume(12);
                        break;
                    }
                    Some(0) if zeros < 1 << 16 => {
                        let _ = r.consume(1);
                        zeros += 1;
                    }
                    _ => break,
                }
            }
            if two_d_allowed {
                two_d = r.peek(1) == Some(0);
                if r.consume(1).is_err() {
                    break;
                }
            }
        }
        let mut cur: Vec<u32> = vec![];
        let mut ok = true;
        if two_d {
            let (mut a0, mut colour) = (-1i64, 0usize);
            while a0 < w32 as i64 {
                let b1i = reference.iter().enumerate().position(|(k, &p)| p as i64 > a0 && k % 2 == colour);
                let b1 = b1i.map_or(w32, |k| reference[k]);
                let b2 = b1i.and_then(|k| reference.get(k + 1).copied()).unwrap_or(w32);
                match mode::decode(&mut r) {
                    Some(Mode::Pass) => a0 = b2 as i64,
                    Some(Mode::Horizontal) => {
                        let start = a0.max(0) as u32;
                        let (Some(r1), Some(r2)) = (run(&mut r, colour == 1), run(&mut r, colour == 0)) else {
                            ok = false;
                            break;
                        };
                        let a1 = (start + r1).min(w32);
                        let a2 = (a1 + r2).min(w32);
                        cur.push(a1);
                        cur.push(a2);
                        a0 = a2 as i64;
                    }
                    Some(Mode::Vertical(dv)) => {
                        let a1 = b1 as i64 + dv as i64;
                        if a1 < 0 || a1 > w32 as i64 {
                            ok = false;
                            break;
                        }
                        cur.push(a1 as u32);
                        a0 = a1;
                        colour ^= 1;
                    }
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
        } else {
            let (mut a0, mut black_run) = (0u32, false);
            while a0 < w32 {
                let Some(n) = run(&mut r, black_run) else {
                    ok = false;
                    break;
                };
                a0 = (a0 + n).min(w32);
                cur.push(a0);
                black_run = !black_run;
            }
            if compression == 2 {
                let skip = r.bits_to_byte_boundary();
                let _ = r.consume(skip);
            }
        }
        if !ok {
            if row == 0 {
                return Err(bad("unreadable fax data"));
            }
            break;
        }
        // Black between each white-to-black change and the next.
        let line = &mut out[row * stride..(row + 1) * stride];
        for pair in cur.chunks(2) {
            let (from, to) = (pair[0], pair.get(1).copied().unwrap_or(w32));
            for x in from..to.min(w32) {
                line[x as usize / 8] |= 0x80 >> (x % 8);
            }
        }
        reference = cur;
    }
    Ok(out)
}

/// A JPEG stream as RGBA, through Omasim's JPEG reader. A TIFF's own JPEG tables come
/// first when it has them.
fn jpeg(d: &[u8], tables: Option<&[u8]>, limits: &Limits) -> Result<Rgba, String> {
    let merged;
    let stream = match tables {
        Some(t) if t.len() > 4 && d.len() > 2 => {
            merged = [&t[..t.len() - 2], &d[2..]].concat();
            &merged[..]
        }
        _ => d,
    };
    let (w, h, px) = crate::raster::embedded(stream, limits)?;
    Ok((w, h, px))
}

// ---------- Samples ----------

/// Reads `n` bits at bit `at` of a row: whole bytes in the file's byte order, anything
/// else most significant bit first.
fn sample(row: &[u8], at: usize, n: u32, le: bool) -> u64 {
    if n.is_multiple_of(8) && at.is_multiple_of(8) {
        let s = &row[at / 8..at / 8 + n as usize / 8];
        let mut v = 0u64;
        for i in 0..s.len() {
            v = v << 8 | if le { s[s.len() - 1 - i] } else { s[i] } as u64;
        }
        return v;
    }
    let mut v = 0u64;
    for k in 0..n as usize {
        let bit = at + k;
        v = v << 1 | (row[bit / 8] >> (7 - bit % 8) & 1) as u64;
    }
    v
}

fn f16(v: u16) -> f64 {
    let (s, e, m) = ((v >> 15) as i32, ((v >> 10) & 31) as i32, (v & 1023) as f64);
    let x = match e {
        0 => m * 2f64.powi(-24),
        31 => if m == 0.0 { f64::INFINITY } else { f64::NAN },
        _ => (1.0 + m / 1024.0) * 2f64.powi(e - 15),
    };
    if s == 1 { -x } else { x }
}

fn f24(v: u32) -> f64 {
    let (s, e, m) = ((v >> 23) & 1, ((v >> 16) & 127) as i32, (v & 0xffff) as f64);
    let x = match e {
        0 => m * 2f64.powi(-62 - 16),
        127 => if m == 0.0 { f64::INFINITY } else { f64::NAN },
        _ => (1.0 + m / 65536.0) * 2f64.powi(e - 63),
    };
    if s == 1 { -x } else { x }
}

/// A raw sample as a number: unsigned as it is, signed sign-extended, floats decoded.
fn value(raw: u64, bits: u32, format: u64) -> f64 {
    match format {
        2 => {
            let shift = 64 - bits;
            ((raw << shift) as i64 >> shift) as f64
        }
        3 => match bits {
            16 => f16(raw as u16),
            24 => f24(raw as u32),
            32 => f32::from_bits(raw as u32) as f64,
            64 => f64::from_bits(raw),
            _ => raw as f64,
        },
        _ => raw as f64,
    }
}

/// Undoes horizontal differencing (predictor 2) in a row of whole-byte samples.
fn unpredict(row: &mut [u8], samples: usize, bytes: usize, le: bool) {
    let n = row.len() / bytes;
    for i in samples..n {
        let get = |r: &[u8], i: usize| {
            let s = &r[i * bytes..i * bytes + bytes];
            let mut v = 0u64;
            for k in 0..bytes {
                v = v << 8 | if le { s[bytes - 1 - k] } else { s[k] } as u64;
            }
            v
        };
        let v = get(row, i).wrapping_add(get(row, i - samples));
        let s = &mut row[i * bytes..i * bytes + bytes];
        for k in 0..bytes {
            let byte = (v >> (8 * k)) as u8;
            if le { s[k] = byte } else { s[bytes - 1 - k] = byte }
        }
    }
}

/// Undoes the floating-point predictor (3): bytes differenced, then split into planes of
/// most to least significant byte.
fn unpredict_float(row: &mut [u8], samples: usize, bytes: usize, le: bool) {
    for i in samples..row.len() {
        row[i] = row[i].wrapping_add(row[i - samples]);
    }
    let wc = row.len() / bytes;
    let tmp = row.to_vec();
    for c in 0..wc {
        for b in 0..bytes {
            let v = tmp[b * wc + c];
            let at = if le { c * bytes + (bytes - 1 - b) } else { c * bytes + b };
            row[at] = v;
        }
    }
}

// ---------- Colour ----------

struct Colour<'a> {
    p: &'a Page,
    /// The range signed and floating-point samples are stretched from.
    lo: f64,
    hi: f64,
}

impl Colour<'_> {
    /// Sample `k` as 0 to 1.
    fn norm(&self, k: usize, v: f64) -> f64 {
        let bits = self.p.bits[k];
        let x = match self.p.format {
            2 | 3 => {
                if self.hi > self.lo { (v - self.lo) / (self.hi - self.lo) } else { 0.0 }
            }
            _ => v / ((1u128 << bits) - 1) as f64,
        };
        if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 }
    }

    fn rgba(&self, s: &[f64]) -> [u8; 4] {
        let p = self.p;
        let to8 = |x: f64| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let (mut r, mut g, mut b) = match p.photometric {
            0 => {
                let v = 1.0 - self.norm(0, s[0]);
                (v, v, v)
            }
            1 | 4 => {
                let v = self.norm(0, s[0]);
                (v, v, v)
            }
            2 => (self.norm(0, s[0]), self.norm(1, s[1]), self.norm(2, s[2])),
            3 => {
                let n = p.palette.len() / 3;
                let i = (s[0].max(0.0) as usize).min(n.saturating_sub(1));
                let c = |k: usize| p.palette[k * n + i] as f64 / 65535.0;
                (c(0), c(1), c(2))
            }
            5 => {
                let k = if p.spp >= 4 { self.norm(3, s[3]) } else { 0.0 };
                let ink = |i: usize| (1.0 - self.norm(i, s[i])) * (1.0 - k);
                (ink(0), ink(1), ink(2))
            }
            6 => {
                let rf = &p.reference;
                let max = ((1u64 << p.bits[0].min(32)) - 1) as f64;
                let y = (s[0] - rf[0]) / (rf[1] - rf[0]).max(1e-9);
                let cb = (s[1] - rf[2]) * (max / 2.0) / (rf[3] - rf[2]).max(1e-9) / max;
                let cr = (s[2] - rf[4]) * (max / 2.0) / (rf[5] - rf[4]).max(1e-9) / max;
                let [lr, lg, lb] = p.coefficients;
                let r = y + cr * (2.0 - 2.0 * lr);
                let b = y + cb * (2.0 - 2.0 * lb);
                let g = (y - lb * b - lr * r) / lg.max(1e-9);
                (r, g, b)
            }
            _ => {
                let (l, a, bb) = self.lab(s);
                lab_to_srgb(l, a, bb)
            }
        };
        let mut a = 1.0;
        if let Some((k, premultiplied)) = p.alpha {
            a = s.get(k).map_or(1.0, |&v| match p.format {
                3 => v.clamp(0.0, 1.0),
                2 => (v / ((1u128 << (p.bits[k] - 1)) - 1) as f64).clamp(0.0, 1.0),
                _ => v / ((1u128 << p.bits[k]) - 1) as f64,
            });
            if premultiplied && a > 0.0 {
                r /= a;
                g /= a;
                b /= a;
            }
        }
        [to8(r), to8(g), to8(b), to8(a)]
    }

    fn lab(&self, s: &[f64]) -> (f64, f64, f64) {
        let p = self.p;
        let max = |k: usize| ((1u128 << p.bits[k].min(64)) - 1) as f64;
        match p.photometric {
            8 => {
                // CIE: L unsigned, a and b two's complement.
                let signed = |k: usize| {
                    let bits = p.bits[k];
                    let v = s[k] as i64;
                    let v = if p.format == 2 { v } else if v >= 1 << (bits - 1) { v - (1 << bits) } else { v };
                    v as f64 / (1u64 << bits.saturating_sub(8)) as f64
                };
                (s[0] * 100.0 / max(0), signed(1), signed(2))
            }
            9 => (s[0] * 100.0 / max(0), s[1] * 255.0 / max(1) - 128.0, s[2] * 255.0 / max(2) - 128.0),
            _ => {
                let d = &p.decode_lab;
                (d[0] + s[0] * (d[1] - d[0]) / max(0), d[2] + s[1] * (d[3] - d[2]) / max(1), d[4] + s[2] * (d[5] - d[4]) / max(2))
            }
        }
    }
}

/// CIE L*a*b* (D50, as TIFF uses it) to sRGB.
fn lab_to_srgb(l: f64, a: f64, b: f64) -> (f64, f64, f64) {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let inv = |t: f64| if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0f64 / 29.0).powi(2) * (t - 4.0 / 29.0) };
    let (x, y, z) = (0.9642 * inv(fx), inv(fy), 0.8249 * inv(fz));
    // D50 XYZ to linear sRGB (Bradford-adapted).
    let r = 3.1339 * x - 1.6169 * y - 0.4906 * z;
    let g = -0.9788 * x + 1.9161 * y + 0.0335 * z;
    let bl = 0.0719 * x - 0.2290 * y + 1.4052 * z;
    let gamma = |c: f64| {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.0031308 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
    };
    (gamma(r), gamma(g), gamma(bl))
}

// ---------- Reading ----------

/// Calls `px(x, y, samples)` for every pixel, chunk by chunk.
fn pixels(f: &File, p: &Page, limits: &Limits, mut px: impl FnMut(u32, u32, &[f64])) -> Result<(), String> {
    let mut s = [0f64; 64];
    // Old-style JPEG: one JPEG for the whole picture.
    if p.compression == 6 {
        return Err(bad("old-style JPEG compression without its JPEG"));
    }
    let planes = if p.planar { p.spp } else { 1 };
    let per_plane = p.across as usize * p.down as usize;
    for chunk in 0..per_plane {
        let (cx, cy) = ((chunk % p.across as usize) as u32 * p.cw, (chunk / p.across as usize) as u32 * p.ch);
        // A strip at the bottom may be shorter; a tile never is.
        let rows = if p.tiled { p.ch } else { p.ch.min(p.h - cy) };
        let raw = |plane: usize| -> Result<Vec<u8>, String> {
            let i = plane * per_plane + chunk;
            let (o, n) = (p.offsets[i], p.counts.get(i).copied().unwrap_or(0));
            let d = f.bytes(o, n.min((f.b.len() as u64).saturating_sub(o)))?;
            Ok(if p.fill_lsb { d.iter().map(|b| b.reverse_bits()).collect() } else { d.to_vec() })
        };
        // Codecs that give finished pixels.
        if matches!(p.compression, 7 | 50001) {
            let d = raw(0)?;
            let (w, h, rgba) = if p.compression == 7 { jpeg(&d, p.jpeg_tables.as_deref(), limits)? } else { crate::raster::embedded(&d, limits)? };
            for y in 0..h.min(rows) {
                for x in 0..w.min(p.cw) {
                    let (ix, iy) = (cx + x, cy + y);
                    if ix < p.w && iy < p.h {
                        let o = (y as usize * w as usize + x as usize) * 4;
                        let c = &rgba[o..o + 4];
                        for k in 0..4 {
                            s[k] = c[k] as f64;
                        }
                        px(ix, iy, &s[..4]);
                    }
                }
            }
            continue;
        }
        let mut data = vec![];
        for plane in 0..planes {
            let pbits: u64 = if p.planar { p.bits[plane] as u64 } else { p.bits.iter().map(|&b| b as u64).sum() };
            let stride = if p.subsampling != (1, 1) {
                // A row of blocks.
                let (sh, sv) = p.subsampling;
                p.cw.div_ceil(sh) as usize * (sh * sv + 2) as usize * (p.bits[0] as usize).div_ceil(8)
            } else {
                (p.cw as u64 * pbits).div_ceil(8) as usize
            };
            let block_rows = if p.subsampling != (1, 1) { rows.div_ceil(p.subsampling.1) } else { rows } as usize;
            let want = stride * block_rows;
            if want > limits.max_pixels as usize * 64 {
                return Err(bad("a strip or tile too big"));
            }
            let d = raw(plane)?;
            let mut out = match p.compression {
                1 => d,
                32773 => packbits(&d, want),
                5 => lzw(&d, want)?,
                8 | 32946 => deflate(&d, want)?,
                2..=4 => fax(&d, p.cw, rows, p.compression, p.t4)?,
                c => return Err(bad(&format!("compression {} isn't supported", c))),
            };
            out.resize(want, 0);
            // Predictors work on whole rows.
            if p.predictor == 2 || p.predictor == 3 {
                let bytes = (p.bits[if p.planar { plane } else { 0 }] / 8) as usize;
                if bytes == 0 || p.bits.iter().any(|&b| b % 8 != 0) {
                    return Err(bad("a predictor with samples that aren't whole bytes"));
                }
                let samples = if p.planar { 1 } else { p.spp };
                for row in out.chunks_mut(stride) {
                    if p.predictor == 2 {
                        unpredict(row, samples, bytes, f.le);
                    } else {
                        unpredict_float(row, samples, bytes, f.le);
                    }
                }
            }
            data.push((out, stride));
        }
        if p.subsampling != (1, 1) {
            // Blocks of sh x sv luma samples, then one Cb and one Cr.
            let (sh, sv) = p.subsampling;
            let (out, stride) = &data[0];
            let size = (sh * sv + 2) as usize;
            if p.bits[0] != 8 {
                return Err(bad("chroma-subsampled YCbCr that isn't 8 bits a sample"));
            }
            for by in 0..rows.div_ceil(sv) {
                for bx in 0..p.cw.div_ceil(sh) {
                    let blk = &out[by as usize * stride + bx as usize * size..][..size];
                    for j in 0..sv {
                        for i in 0..sh {
                            let (ix, iy) = (cx + bx * sh + i, cy + by * sv + j);
                            if ix < p.w && iy < p.h && by * sv + j < rows {
                                s[0] = blk[(j * sh + i) as usize] as f64;
                                s[1] = blk[size - 2] as f64;
                                s[2] = blk[size - 1] as f64;
                                px(ix, iy, &s[..3]);
                            }
                        }
                    }
                }
            }
            continue;
        }
        for y in 0..rows {
            let iy = cy + y;
            if iy >= p.h {
                break;
            }
            for x in 0..p.cw {
                let ix = cx + x;
                if ix >= p.w {
                    break;
                }
                if p.planar {
                    for (k, (out, stride)) in data.iter().enumerate() {
                        let row = &out[y as usize * stride..(y as usize + 1) * stride];
                        let bits = p.bits[k];
                        s[k] = value(sample(row, x as usize * bits as usize, bits, f.le), bits, p.format);
                    }
                } else {
                    let (out, stride) = &data[0];
                    let row = &out[y as usize * stride..(y as usize + 1) * stride];
                    let mut at = x as usize * p.bits.iter().map(|&b| b as usize).sum::<usize>();
                    for k in 0..p.spp {
                        let bits = p.bits[k];
                        s[k] = value(sample(row, at, bits, f.le), bits, p.format);
                        at += bits as usize;
                    }
                }
                px(ix, iy, &s[..p.spp]);
            }
        }
    }
    Ok(())
}

pub fn decode(b: &[u8], limits: &Limits) -> Result<Rgba, String> {
    let f = open(b)?;
    let ifd = choose(&f)?;
    let mut p = page(&f, &ifd)?;
    check_size(p.w, p.h, limits)?;
    let n = p.w as usize * p.h as usize;
    let mut out = vec![0u8; n * 4];

    if p.compression == 6 {
        // Old-style JPEG: the whole picture as one JPEG the tags point at, or the first
        // strip as one.
        let at = ifd.int(&f, 513, 0)?;
        let len = ifd.int(&f, 514, 0)?;
        let stream = if at > 0 {
            let len = if len > 0 { len } else { (b.len() as u64).saturating_sub(at) };
            f.bytes(at, len.min((b.len() as u64).saturating_sub(at)))?
        } else {
            let o = *p.offsets.first().ok_or_else(|| bad("old-style JPEG without its JPEG"))?;
            f.bytes(o, (b.len() as u64).saturating_sub(o))?
        };
        let (w, h, rgba) = crate::raster::embedded(stream, limits)?;
        for y in 0..h.min(p.h) as usize {
            let (src, dst) = (y * w as usize * 4, y * p.w as usize * 4);
            let len = w.min(p.w) as usize * 4;
            out[dst..dst + len].copy_from_slice(&rgba[src..src + len]);
        }
        return Ok(orient(p.w, p.h, out, p.orientation));
    }
    let finished = matches!(p.compression, 7 | 50001);
    if finished {
        // These codecs give RGBA, whatever the tags say.
        p.photometric = 2;
        p.bits = vec![8; 4];
        p.spp = 4;
        p.format = 1;
        p.alpha = Some((3, false));
    }
    // Signed and floating-point pictures: their range, unless it's within 0 to 1.
    let (mut lo, mut hi) = (0.0, 1.0);
    if matches!(p.format, 2 | 3) && !matches!(p.photometric, 3 | 8 | 9 | 10) {
        let (mut mn, mut mx) = (f64::INFINITY, f64::NEG_INFINITY);
        let colours = match p.photometric {
            0 | 1 | 4 => 1,
            5 => 4.min(p.spp),
            _ => 3.min(p.spp),
        };
        pixels(&f, &p, limits, |_, _, s| {
            for &v in &s[..colours.min(s.len())] {
                if v.is_finite() {
                    mn = mn.min(v);
                    mx = mx.max(v);
                }
            }
        })?;
        if mn.is_finite() && !(mn >= 0.0 && mx <= 1.0) {
            (lo, hi) = (mn, mx);
        }
    }
    let colour = Colour { p: &p, lo, hi };
    let w = p.w as usize;
    pixels(&f, &p, limits, |x, y, s| {
        let o = (y as usize * w + x as usize) * 4;
        out[o..o + 4].copy_from_slice(&colour.rgba(s));
    })?;
    Ok(orient(p.w, p.h, out, p.orientation))
}

/// Turns the picture upright, as its orientation tag says.
fn orient(w: u32, h: u32, px: Vec<u8>, o: u64) -> Rgba {
    if !(2..=8).contains(&o) {
        return (w, h, px);
    }
    let (w, h) = (w as usize, h as usize);
    let (nw, nh) = if o >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; px.len()];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match o {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                _ => (y, w - 1 - x),
            };
            let (s, d) = ((y * w + x) * 4, (ny * nw + nx) * 4);
            out[d..d + 4].copy_from_slice(&px[s..s + 4]);
        }
    }
    (nw as u32, nh as u32, out)
}
