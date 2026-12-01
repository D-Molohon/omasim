//! The frames of an image formation: a picture scaled down to one pixel per dot, every
//! frame of it, as the GPU will hold them, and the `.frames.png` file they're kept in.
//!
//! A still (PNG, JPEG, a still WebP, SVG) is kept in full colour (RGBA), averaged down so
//! it stays smooth. A GIF or an animated WebP is kept indexed: one byte per dot and a
//! 256-colour palette per frame, sampled to the nearest pixel so a GIF keeps its own
//! colours (an animated WebP's are narrowed to its 256 commonest each frame). That's a
//! quarter of the memory, which lets two minutes of 60 fps animation fit the GPU budget at
//! about 17,000 dots.
//!
//! The file is a PNG with the frames stacked top to bottom: RGBA for a still, greyscale
//! (the palette indices) for an animation. Two private chunks carry the rest: `omDL` the frame
//! size and delays, `omPL` the palettes. They're marked unsafe to copy, so an editor that
//! changes the pixels drops them, and the file is then refused rather than shown wrong.

use crate::picture;
use std::collections::HashMap;
use std::io::Cursor;

/// The GPU memory one image formation may take.
/// (Vulkan promises every GPU can read a 128 MiB storage buffer; a little is left for
/// the frame table.)
pub const BUDGET: usize = 127 << 20;
/// Dots in an image formation unless asked otherwise.
pub const DEFAULT_DOTS: u32 = 20_000;
/// The most dots a sheet may have, whatever is asked.
pub const MAX_DOTS: u32 = 250_000;

/// A frames file's name ends in this.
pub const EXT: &str = ".frames.png";
/// Words before the frame end times in `gpu_words`.
pub const HEAD: usize = 9;
/// What the GPU is given for a formation without frames: no frames, so every pixel is clear.
pub const NO_FRAMES: [u32; HEAD] = [0; HEAD];

const DL: [u8; 4] = *b"omDL";
const PL: [u8; 4] = *b"omPL";
const VERSION: u8 = 1;

#[derive(Debug, Clone, PartialEq)]
pub enum Pixels {
    /// `w * h * 4` bytes a frame.
    Rgba(Vec<u8>),
    /// `w * h` palette indices a frame; each frame's palette is `palettes[palette_of[f]]`,
    /// 256 RGBA colours (identical palettes are kept once).
    Indexed {
        index: Vec<u8>,
        palettes: Vec<[u8; 1024]>,
        palette_of: Vec<u16>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    /// Dots across and down: one per pixel of a frame.
    pub w: u32,
    pub h: u32,
    /// How long each frame shows, in milliseconds (one frame of 0 for a still).
    pub delays: Vec<u32>,
    pub pixels: Pixels,
}

impl Sheet {
    pub fn frames(&self) -> usize {
        self.delays.len()
    }

    /// The bytes the GPU holds for it (`gpu_words`, four bytes each).
    pub fn gpu_bytes(&self) -> usize {
        let n = self.frames();
        let table = (HEAD + n) * 4;
        table
            + match &self.pixels {
                Pixels::Rgba(p) => p.len(),
                Pixels::Indexed { index, palettes, palette_of } => {
                    index.len().div_ceil(4) * 4 + palettes.len() * 1024 + palette_of.len() * 4
                }
            }
    }

    /// The sheet as the GPU reads it (`wgsl::FRAMES`), in 32-bit words:
    ///
    /// - 0..9: width, height, frames, kind (0 RGBA, 1 indexed), the loop's length in ms,
    ///   then where the frame end times, palette numbers, palettes and pixels start;
    /// - each frame's end time in ms from the start of the loop;
    /// - indexed: each frame's palette number, then the palettes (256 colours each);
    /// - the pixels, frame after frame, row after row from the top: a colour per word
    ///   (RGBA, red in the low byte), or four palette indices per word (the first dot in
    ///   the low byte).
    pub fn gpu_words(&self) -> Vec<u32> {
        let n = self.frames();
        let mut ends = Vec::with_capacity(n);
        let mut t = 0u32;
        for &d in &self.delays {
            // A frame always shows for a moment, so a 0 ms frame can't vanish from the loop.
            t = t.saturating_add(d.max(1));
            ends.push(t);
        }
        let total = if n > 1 { t } else { 0 };
        let mut w = vec![0u32; HEAD];
        let ends_at = HEAD;
        w.extend(&ends);
        let rgba = |c: &[u8]| u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        let (kind, pal_of_at, pal_at, pix_at);
        match &self.pixels {
            Pixels::Rgba(p) => {
                kind = 0;
                pal_of_at = 0;
                pal_at = 0;
                pix_at = w.len();
                w.extend(p.as_chunks::<4>().0.iter().map(|c| rgba(c)));
            }
            Pixels::Indexed { index, palettes, palette_of } => {
                kind = 1;
                pal_of_at = w.len();
                w.extend(palette_of.iter().map(|&i| i as u32));
                pal_at = w.len();
                for pal in palettes {
                    w.extend(pal.as_chunks::<4>().0.iter().map(|c| rgba(c)));
                }
                pix_at = w.len();
                w.extend(index.chunks(4).map(|c| {
                    let mut b = [0u8; 4];
                    b[..c.len()].copy_from_slice(c);
                    u32::from_le_bytes(b)
                }));
            }
        }
        w[..HEAD].copy_from_slice(&[
            self.w,
            self.h,
            n as u32,
            kind,
            total,
            ends_at as u32,
            pal_of_at as u32,
            pal_at as u32,
            pix_at as u32,
        ]);
        w
    }

    /// One dot's colour in one frame, as RGBA.
    #[cfg(test)]
    pub fn pixel(&self, x: u32, y: u32, frame: usize) -> [u8; 4] {
        let i = frame * (self.w * self.h) as usize + (y * self.w + x) as usize;
        match &self.pixels {
            Pixels::Rgba(p) => p[i * 4..i * 4 + 4].try_into().unwrap(),
            Pixels::Indexed { index, palettes, palette_of } => {
                let c = index[i] as usize * 4;
                palettes[palette_of[frame] as usize][c..c + 4].try_into().unwrap()
            }
        }
    }
}

/// What came of turning a picture into a sheet.
#[derive(Debug)]
pub struct Built {
    pub sheet: Sheet,
    pub source: picture::Picture,
    /// The dots asked for, when the GPU budget left room for fewer.
    pub reduced_from: Option<u32>,
}

/// The size, in dots, of a `w` x `h` picture scaled down to at most `dots` dots: the same
/// shape, never larger than the picture itself, at least one dot each way.
pub fn fit(w: u32, h: u32, dots: u32) -> (u32, u32) {
    if (w as u64) * (h as u64) <= dots as u64 {
        return (w, h);
    }
    let aspect = w as f64 / h as f64;
    let mut fw = ((dots as f64 * aspect).sqrt().floor() as u32).clamp(1, w);
    let mut fh = ((fw as f64 / aspect).round() as u32).clamp(1, h);
    while fw as u64 * fh as u64 > dots as u64 {
        if fw >= fh && fw > 1 {
            fw -= 1;
            fh = ((fw as f64 / aspect).round() as u32).clamp(1, h);
        } else if fh > 1 {
            fh -= 1;
        } else {
            break;
        }
    }
    (fw, fh)
}

/// The most dots each frame of an indexed sheet with `frames` frames may have within
/// `budget` (allowing every frame its own palette).
pub fn dots_within(frames: usize, budget: usize) -> u32 {
    // Each frame also takes a palette, a palette number and an end time (see gpu_words).
    let per = budget.saturating_sub(HEAD * 4 + 4) / frames.max(1);
    per.saturating_sub(1024 + 8).min(MAX_DOTS as usize) as u32
}

/// Decodes a picture and scales it into a sheet of at most `dots` dots a frame, keeping
/// within `budget` bytes on the GPU.
pub fn build(bytes: &[u8], dots: u32, budget: usize, limits: &picture::Limits) -> Result<Built, String> {
    let dots = dots.clamp(1, MAX_DOTS);
    let frames = picture::frame_count(bytes, limits)?;
    let gif = picture::kind(bytes) == Some(picture::Kind::Gif);
    let indexed = gif || frames > 1;
    let room = if indexed { dots_within(frames, budget) } else { (budget / 4).min(MAX_DOTS as usize) as u32 };
    if room == 0 {
        return Err("the picture has too many frames to fit".into());
    }
    let allowed = dots.min(room);
    let (sw, sh) = picture::size(bytes)?;
    let (w, h) = fit(sw, sh, allowed);
    // Each frame is scaled down as it's decoded, so a long GIF is never held full size.
    let mut delays = vec![];
    let mut rgba = vec![];
    let mut indexer = Indexer::default();
    let source = picture::decode(bytes, limits, |px, ms| {
        delays.push(ms);
        if indexed && gif {
            indexer.add(&nearest(px, sw, sh, w, h));
        } else if indexed {
            // Animations that aren't GIFs (video, WebP, PNG) are photos as often as not:
            // averaged, like a still, before their colours are narrowed.
            indexer.add(&area_average(px, sw, sh, w, h));
        } else {
            rgba = area_average(px, sw, sh, w, h);
        }
    })?;
    if (source.width, source.height) != (sw, sh) {
        return Err("the picture's size changed while reading it".into());
    }
    let pixels = if indexed { indexer.finish() } else { Pixels::Rgba(rgba) };
    let sheet = Sheet { w, h, delays, pixels };
    // Say so when the budget, not the picture's own size or the dots asked for, set it.
    let reduced_from = (allowed < dots && sw as u64 * sh as u64 > allowed as u64).then_some(dots);
    Ok(Built { sheet, source, reduced_from })
}

/// Scales down by averaging every source pixel each dot covers (fractions of pixels at
/// the edges included), with colour weighted by alpha, so a see-through edge doesn't
/// darken the colour next to it.
pub fn area_average(src: &[u8], sw: u32, sh: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    let (kx, ky) = (sw as f64 / w as f64, sh as f64 / h as f64);
    for y in 0..h {
        let (y0, y1) = (y as f64 * ky, (y + 1) as f64 * ky);
        for x in 0..w {
            let (x0, x1) = (x as f64 * kx, (x + 1) as f64 * kx);
            let mut acc = [0f64; 4];
            let mut area = 0f64;
            for sy in y0.floor() as u32..(y1.ceil() as u32).min(sh) {
                let wy = (y1.min(sy as f64 + 1.0) - y0.max(sy as f64)).max(0.0);
                for sx in x0.floor() as u32..(x1.ceil() as u32).min(sw) {
                    let wx = (x1.min(sx as f64 + 1.0) - x0.max(sx as f64)).max(0.0);
                    let wgt = wx * wy;
                    let s = ((sy * sw + sx) * 4) as usize;
                    let a = src[s + 3] as f64 / 255.0;
                    acc[0] += src[s] as f64 * a * wgt;
                    acc[1] += src[s + 1] as f64 * a * wgt;
                    acc[2] += src[s + 2] as f64 * a * wgt;
                    acc[3] += a * wgt;
                    area += wgt;
                }
            }
            let d = ((y * w + x) * 4) as usize;
            if acc[3] > 0.0 {
                for c in 0..3 {
                    out[d + c] = (acc[c] / acc[3]).round().clamp(0.0, 255.0) as u8;
                }
                out[d + 3] = (acc[3] / area * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Scales down by taking the pixel at the middle of each dot: no new colours.
pub fn nearest(src: &[u8], sw: u32, sh: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let sy = (((y as f64 + 0.5) * sh as f64 / h as f64) as u32).min(sh - 1);
        for x in 0..w {
            let sx = (((x as f64 + 0.5) * sw as f64 / w as f64) as u32).min(sw - 1);
            let s = ((sy * sw + sx) * 4) as usize;
            let d = ((y * w + x) * 4) as usize;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

/// Builds the indexed frames: each frame's colours become its palette (sorted, so frames
/// with the same colours share one), see-through pixels index a clear entry.
#[derive(Default)]
struct Indexer {
    index: Vec<u8>,
    palettes: Vec<[u8; 1024]>,
    seen: HashMap<[u8; 1024], u16>,
    palette_of: Vec<u16>,
}

impl Indexer {
    fn add(&mut self, rgba: &[u8]) {
        // GIF transparency is all or nothing; anything mostly clear is clear.
        let colour = |p: &[u8]| -> [u8; 4] {
            if p[3] < 128 {
                [0, 0, 0, 0]
            } else {
                [p[0], p[1], p[2], 255]
            }
        };
        let mut counts: HashMap<[u8; 4], usize> = HashMap::new();
        for p in rgba.as_chunks::<4>().0 {
            *counts.entry(colour(p)).or_default() += 1;
        }
        // A composited GIF frame can mix palettes and go past 256 colours: keep the 256
        // most used, and give every other pixel the nearest of those.
        let mut colours: Vec<[u8; 4]> = counts.keys().copied().collect();
        if colours.len() > 256 {
            colours.sort_by_key(|c| (std::cmp::Reverse(counts[c]), *c));
            colours.truncate(256);
        }
        colours.sort();
        let mut palette = [0u8; 1024];
        for (n, c) in colours.iter().enumerate() {
            palette[n * 4..n * 4 + 4].copy_from_slice(c);
        }
        let slot: HashMap<[u8; 4], u8> = colours.iter().enumerate().map(|(n, c)| (*c, n as u8)).collect();
        let mut closest: HashMap<[u8; 4], u8> = HashMap::new();
        for p in rgba.as_chunks::<4>().0 {
            let c = colour(p);
            let i = match slot.get(&c) {
                Some(&i) => i,
                None => *closest.entry(c).or_insert_with(|| nearest_colour(&colours, c)),
            };
            self.index.push(i);
        }
        let next = self.palettes.len() as u16;
        let id = *self.seen.entry(palette).or_insert_with(|| {
            self.palettes.push(palette);
            next
        });
        self.palette_of.push(id);
    }

    fn finish(self) -> Pixels {
        Pixels::Indexed { index: self.index, palettes: self.palettes, palette_of: self.palette_of }
    }
}

fn nearest_colour(colours: &[[u8; 4]], c: [u8; 4]) -> u8 {
    let d = |a: &[u8; 4]| -> i32 {
        (0..4).map(|k| (a[k] as i32 - c[k] as i32).pow(2)).sum()
    };
    (0..colours.len()).min_by_key(|&n| d(&colours[n])).unwrap_or(0) as u8
}

/// Writes the sheet as a `.frames.png`.
pub fn write(sheet: &Sheet) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    let rows = sheet.h * sheet.frames() as u32;
    let err = |e: png::EncodingError| format!("couldn't write the frames: {}", e);
    {
        let mut enc = png::Encoder::new(&mut out, sheet.w, rows);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_color(match sheet.pixels {
            Pixels::Rgba(_) => png::ColorType::Rgba,
            Pixels::Indexed { .. } => png::ColorType::Grayscale,
        });
        enc.set_compression(png::Compression::High);
        let mut wr = enc.write_header().map_err(err)?;
        let kind = matches!(sheet.pixels, Pixels::Indexed { .. }) as u8;
        let mut dl = vec![VERSION, kind];
        for v in [sheet.w, sheet.h, sheet.frames() as u32] {
            dl.extend_from_slice(&v.to_be_bytes());
        }
        for d in &sheet.delays {
            dl.extend_from_slice(&d.to_be_bytes());
        }
        wr.write_chunk(png::chunk::ChunkType(DL), &dl).map_err(err)?;
        match &sheet.pixels {
            Pixels::Rgba(p) => wr.write_image_data(p).map_err(err)?,
            Pixels::Indexed { index, palettes, palette_of } => {
                let mut pl = (palettes.len() as u32).to_be_bytes().to_vec();
                for p in palettes {
                    pl.extend_from_slice(p);
                }
                for i in palette_of {
                    pl.extend_from_slice(&i.to_be_bytes());
                }
                wr.write_chunk(png::chunk::ChunkType(PL), &pl).map_err(err)?;
                wr.write_image_data(index).map_err(err)?;
            }
        }
        wr.finish().map_err(err)?;
    }
    Ok(out)
}

/// The chunks of a PNG, as (type, data), checking each one's length (not its CRC: the
/// image data is checked by the decoder, and a bad private chunk fails its own checks).
/// A PNG chunk: its type and data.
type Chunk<'a> = ([u8; 4], &'a [u8]);

fn chunks(bytes: &[u8]) -> Result<Vec<Chunk<'_>>, String> {
    let bad = || "not an Omasim frames file".to_string();
    let mut rest = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n").ok_or_else(bad)?;
    let mut out = vec![];
    while rest.len() >= 12 {
        let len = u32::from_be_bytes(rest[0..4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = rest[4..8].try_into().unwrap();
        if rest.len() < 12 + len {
            return Err(bad());
        }
        out.push((kind, &rest[8..8 + len]));
        rest = &rest[12 + len..];
        if &kind == b"IEND" {
            break;
        }
    }
    Ok(out)
}

fn be32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_be_bytes(s.try_into().unwrap()))
        .ok_or_else(|| "the frames file is damaged".to_string())
}

/// A frames file's frame list: whether it's indexed, its frame size and delays.
struct FrameList {
    indexed: bool,
    w: u32,
    h: u32,
    delays: Vec<u32>,
}

fn damaged(why: &str) -> String {
    format!("the frames file is damaged ({})", why)
}

fn frame_list(chunks: &[Chunk]) -> Result<FrameList, String> {
    let dl = chunks.iter().find(|c| c.0 == DL).map(|c| c.1).ok_or_else(|| {
        "the frames file has lost its frame list (was it edited?)".to_string()
    })?;
    if dl.len() < 14 || dl[0] != VERSION {
        return Err(damaged("unknown version"));
    }
    let indexed = match dl[1] {
        0 => false,
        1 => true,
        _ => return Err(damaged("unknown kind")),
    };
    let (w, h, n) = (be32(dl, 2)?, be32(dl, 6)?, be32(dl, 10)? as usize);
    if w == 0 || h == 0 || n == 0 || n > picture::FORCED.max_frames || (w as u64 * h as u64) > MAX_DOTS as u64 {
        return Err(damaged("impossible size"));
    }
    if dl.len() != 14 + 4 * n {
        return Err(damaged("frame list"));
    }
    let delays: Vec<u32> = (0..n).map(|f| be32(dl, 14 + 4 * f)).collect::<Result<_, _>>()?;
    let dots = (w * h) as usize;
    if dots * n * if indexed { 1 } else { 4 } > BUDGET {
        return Err(damaged("too big"));
    }
    Ok(FrameList { indexed, w, h, delays })
}

/// Checks a frames file's frame list without decoding its pixels (for listing formations).
pub fn check(bytes: &[u8]) -> Result<(), String> {
    frame_list(&chunks(bytes)?).map(|_| ())
}

/// Reads a `.frames.png`, checking everything: it may come from anyone's theme.
pub fn read(bytes: &[u8]) -> Result<Sheet, String> {
    let chunks = chunks(bytes)?;
    let FrameList { indexed, w, h, delays } = frame_list(&chunks)?;
    let n = delays.len();
    let dots = (w * h) as usize;
    let expect = dots * n * if indexed { 1 } else { 4 };
    let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: expect + (16 << 20) });
    dec.set_transformations(png::Transformations::IDENTITY);
    let perr = |e: png::DecodingError| format!("the frames file is damaged ({})", e);
    let mut reader = dec.read_info().map_err(perr)?;
    let info = reader.info();
    let want_color = if indexed { png::ColorType::Grayscale } else { png::ColorType::Rgba };
    if info.width != w || info.height as usize != h as usize * n || info.color_type != want_color
        || info.bit_depth != png::BitDepth::Eight
    {
        return Err(damaged("the picture doesn't match its frame list"));
    }
    let mut data = vec![0; reader.output_buffer_size().ok_or_else(|| damaged("too big"))?];
    let out = reader.next_frame(&mut data).map_err(perr)?;
    data.truncate(out.buffer_size());
    if data.len() != expect {
        return Err(damaged("pixel data"));
    }
    let pixels = if indexed {
        let pl = chunks.iter().find(|c| c.0 == PL).map(|c| c.1).ok_or_else(|| {
            "the frames file has lost its palettes (was it edited?)".to_string()
        })?;
        let count = be32(pl, 0)? as usize;
        if count == 0 || count > n || pl.len() != 4 + count * 1024 + 2 * n {
            return Err(damaged("palettes"));
        }
        let palettes: Vec<[u8; 1024]> =
            (0..count).map(|p| pl[4 + p * 1024..4 + (p + 1) * 1024].try_into().unwrap()).collect();
        let base = 4 + count * 1024;
        let palette_of: Vec<u16> =
            (0..n).map(|f| u16::from_be_bytes([pl[base + 2 * f], pl[base + 2 * f + 1]])).collect();
        if palette_of.iter().any(|&p| p as usize >= count) {
            return Err(damaged("palettes"));
        }
        Pixels::Indexed { index: data, palettes, palette_of }
    } else {
        Pixels::Rgba(data)
    };
    let sheet = Sheet { w, h, delays, pixels };
    if sheet.gpu_bytes() > BUDGET {
        return Err(damaged("too big"));
    }
    Ok(sheet)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_rgba(w: u32, h: u32, data: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(data).unwrap();
        }
        out
    }

    /// A GIF of `frames` frames, each `w` x `h`, frame f a solid palette colour f % 3.
    fn gif_solid(w: u16, h: u16, frames: usize) -> Vec<u8> {
        let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255];
        let mut out = vec![];
        {
            let mut enc = gif::Encoder::new(&mut out, w, h, &palette).unwrap();
            for f in 0..frames {
                let mut fr = gif::Frame::from_palette_pixels(w, h, vec![(f % 3) as u8; w as usize * h as usize], palette, None);
                fr.delay = 4;
                enc.write_frame(&fr).unwrap();
            }
        }
        out
    }

    #[test]
    fn gpu_words_lay_out_the_frames() {
        let rgba = Sheet {
            w: 2,
            h: 1,
            delays: vec![0, 30, 20],
            pixels: Pixels::Rgba((1..=24).collect()),
        };
        let w = rgba.gpu_words();
        assert_eq!(&w[..HEAD], &[2, 1, 3, 0, 51, 9, 0, 0, 12]);
        // A 0 ms frame still shows for a millisecond, so it keeps its place in the loop.
        assert_eq!(&w[9..12], &[1, 31, 51]);
        assert_eq!(w[12], u32::from_le_bytes([1, 2, 3, 4]));
        assert_eq!(w.len(), 12 + 6);
        assert_eq!(rgba.gpu_bytes(), w.len() * 4);

        let mut pal = [0u8; 1024];
        pal[4..8].copy_from_slice(&[9, 8, 7, 255]);
        let ix = Sheet {
            w: 3,
            h: 1,
            delays: vec![100, 100],
            pixels: Pixels::Indexed { index: vec![0, 1, 0, 1, 1, 0], palettes: vec![pal], palette_of: vec![0, 0] },
        };
        let w = ix.gpu_words();
        assert_eq!(&w[..HEAD], &[3, 1, 2, 1, 200, 9, 11, 13, 13 + 256]);
        assert_eq!(&w[11..13], &[0, 0]);
        assert_eq!(w[13 + 1], u32::from_le_bytes([9, 8, 7, 255]));
        // Six indices in two words, the first dot in the low byte; the last word padded.
        assert_eq!(&w[13 + 256..], &[u32::from_le_bytes([0, 1, 0, 1]), u32::from_le_bytes([1, 0, 0, 0])]);
        assert_eq!(ix.gpu_bytes(), w.len() * 4);

        // A still doesn't loop at all.
        let still = Sheet { w: 1, h: 1, delays: vec![0], pixels: Pixels::Rgba(vec![1, 2, 3, 4]) };
        assert_eq!(still.gpu_words()[4], 0);
    }

    #[test]
    fn check_reads_only_the_frame_list() {
        let s = build(&gif_solid(4, 4, 3), DEFAULT_DOTS, BUDGET, &picture::LIMITS).unwrap().sheet;
        let file = write(&s).unwrap();
        assert!(check(&file).is_ok());
        assert!(check(b"\x89PNG\r\n\x1a\n").is_err());
        assert!(check(&png_rgba(1, 1, &[0, 0, 0, 0])).is_err());
    }

    #[test]
    fn fit_keeps_the_shape_within_the_dots() {
        assert_eq!(fit(16, 16, 20_000), (16, 16), "never larger than the picture");
        let (w, h) = fit(4000, 3000, 20_000);
        assert!(w * h <= 20_000 && w * h > 19_000, "{}x{}", w, h);
        assert!(((w as f64 / h as f64) - 4.0 / 3.0).abs() < 0.02);
        let (w, h) = fit(8000, 10, 1000);
        assert!(w * h <= 1000 && h >= 1 && w <= 8000, "{}x{}", w, h);
        assert_eq!(fit(100, 100, 1), (1, 1));
        let (w, h) = fit(1, 5000, 100);
        assert!(w == 1 && h <= 100, "{}x{}", w, h);
    }

    #[test]
    fn averaging_weights_colour_by_alpha() {
        // Opaque red beside fully clear black: half-clear red, not dark red.
        let src = [255, 0, 0, 255, 0, 0, 0, 0];
        assert_eq!(area_average(&src, 2, 1, 1, 1), vec![255, 0, 0, 128]);
        // 4x1 to 2x1: plain pairs.
        let src = [0, 0, 0, 255, 100, 100, 100, 255, 200, 0, 0, 255, 200, 0, 0, 255];
        assert_eq!(area_average(&src, 4, 1, 2, 1), vec![50, 50, 50, 255, 200, 0, 0, 255]);
        // 3x1 to 2x1: the middle pixel is split between both dots.
        let src = [0, 0, 0, 255, 90, 90, 90, 255, 180, 180, 180, 255];
        assert_eq!(area_average(&src, 3, 1, 2, 1), vec![30, 30, 30, 255, 150, 150, 150, 255]);
        assert_eq!(area_average(&[0, 0, 0, 0], 1, 1, 1, 1), vec![0, 0, 0, 0]);
    }

    #[test]
    fn nearest_adds_no_colours() {
        let src: Vec<u8> = (0..6 * 6).flat_map(|i| [(i * 7) as u8, (i * 3) as u8, 9, 255]).collect();
        let out = nearest(&src, 6, 6, 4, 3);
        for p in out.as_chunks::<4>().0 {
            assert!(src.as_chunks::<4>().0.iter().any(|s| s == p));
        }
        assert_eq!(nearest(&src, 6, 6, 6, 6), src, "the same size is unchanged");
    }

    #[test]
    fn a_still_becomes_an_rgba_sheet() {
        let data: Vec<u8> = (0..8 * 4).flat_map(|i| if i % 8 < 4 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }).collect();
        let b = build(&png_rgba(8, 4, &data), 8, BUDGET, &picture::LIMITS).unwrap();
        assert_eq!((b.sheet.w, b.sheet.h, b.sheet.frames()), (4, 2, 1));
        assert_eq!(b.sheet.delays, vec![0]);
        assert_eq!(b.sheet.pixel(0, 0, 0), [255, 0, 0, 255]);
        assert_eq!(b.sheet.pixel(3, 1, 0), [0, 0, 255, 255]);
        assert!(matches!(b.sheet.pixels, Pixels::Rgba(_)));
        assert_eq!(b.sheet.gpu_bytes(), (HEAD + 1) * 4 + 4 * 2 * 4, "the frame table, then the pixels");
    }

    #[test]
    fn a_gif_becomes_indexed_and_shares_palettes() {
        let b = build(&gif_solid(10, 10, 6), DEFAULT_DOTS, BUDGET, &picture::LIMITS).unwrap();
        assert_eq!((b.sheet.w, b.sheet.h, b.sheet.frames()), (10, 10, 6));
        assert_eq!(b.sheet.delays, vec![40; 6]);
        assert_eq!(b.sheet.pixel(5, 5, 0), [255, 0, 0, 255]);
        assert_eq!(b.sheet.pixel(5, 5, 1), [0, 255, 0, 255]);
        assert_eq!(b.sheet.pixel(5, 5, 5), [0, 0, 255, 255]);
        let Pixels::Indexed { palettes, palette_of, .. } = &b.sheet.pixels else { panic!() };
        assert_eq!(palettes.len(), 3, "frames with the same colours share one palette");
        assert_eq!(palette_of, &vec![0, 1, 2, 0, 1, 2]);
        assert!(b.reduced_from.is_none());
    }

    #[test]
    fn more_than_256_colours_still_index() {
        // How a GIF frame goes past 256 colours: a frame's palette plus a few colours a
        // small overlay brought in. 250 common colours, and 100 rare ones close to them.
        let mut ix = Indexer::default();
        let mut frame = vec![];
        for k in 0..250u32 {
            frame.extend([k as u8, 0, 0, 255, k as u8, 0, 0, 255]);
        }
        for k in 0..100u32 {
            frame.extend([k as u8 * 2, 3, 0, 255]);
        }
        ix.add(&frame);
        let Pixels::Indexed { index, palettes, .. } = ix.finish() else { panic!() };
        assert_eq!(index.len(), 600);
        for (i, &k) in index.iter().enumerate() {
            let c = &palettes[0][k as usize * 4..k as usize * 4 + 4];
            let want = &frame[i * 4..i * 4 + 4];
            let d: i32 = (0..3).map(|j| (c[j] as i32 - want[j] as i32).abs()).sum();
            assert!(d <= 3, "pixel {} off by {}", i, d);
        }
    }

    #[test]
    fn many_frames_get_fewer_dots_within_the_budget() {
        // 40 frames of 100x100 within 40 x 2000 bytes: about 900 dots a frame.
        let budget = 40 * 2000;
        let b = build(&gif_solid(100, 100, 40), DEFAULT_DOTS, budget, &picture::LIMITS).unwrap();
        assert!(b.sheet.w * b.sheet.h <= dots_within(40, budget), "{}x{}", b.sheet.w, b.sheet.h);
        assert!(b.sheet.gpu_bytes() <= budget);
        assert_eq!(b.reduced_from, Some(DEFAULT_DOTS));
        // The real budget: two minutes at 60 fps still gets about 17,600 dots.
        assert!((17_000..18_000).contains(&dots_within(7200, BUDGET)));
        assert_eq!(dots_within(10, BUDGET), MAX_DOTS);
    }

    #[test]
    fn sheets_survive_the_file() {
        let data: Vec<u8> = (0..3 * 2).flat_map(|i| [i as u8 * 40, 7, 200, 255 - i as u8]).collect();
        let still = build(&png_rgba(3, 2, &data), DEFAULT_DOTS, BUDGET, &picture::LIMITS).unwrap().sheet;
        assert_eq!(read(&write(&still).unwrap()).unwrap(), still);
        let gif = build(&gif_solid(5, 4, 7), DEFAULT_DOTS, BUDGET, &picture::LIMITS).unwrap().sheet;
        let file = write(&gif).unwrap();
        assert_eq!(read(&file).unwrap(), gif);
        // It's an ordinary PNG to anything else.
        assert!(picture::decode(&file, &picture::LIMITS, |_, _| {}).is_ok());
    }

    #[test]
    fn damaged_or_edited_files_are_refused() {
        let gif = build(&gif_solid(5, 4, 3), DEFAULT_DOTS, BUDGET, &picture::LIMITS).unwrap().sheet;
        let file = write(&gif).unwrap();
        // An editor re-saving the picture keeps the pixels but drops the private chunks.
        let (_, plain) = picture::decode_all(&file, &picture::LIMITS).unwrap();
        let resaved = png_rgba(5, 12, &plain[0].0);
        assert!(read(&resaved).unwrap_err().contains("lost its frame list"));
        for cut in [10, file.len() / 3, file.len() - 20] {
            assert!(read(&file[..cut]).is_err());
        }
        // A frame list that claims more frames than the picture holds.
        let Pixels::Indexed { index, palettes, .. } = &gif.pixels else { panic!() };
        let mut out = vec![];
        {
            let mut enc = png::Encoder::new(&mut out, 5, 12);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut wr = enc.write_header().unwrap();
            let mut dl = vec![VERSION, 1];
            for v in [5u32, 4, 4] {
                dl.extend_from_slice(&v.to_be_bytes());
            }
            dl.extend_from_slice(&[0; 16]);
            wr.write_chunk(png::chunk::ChunkType(DL), &dl).unwrap();
            let mut pl = (palettes.len() as u32).to_be_bytes().to_vec();
            palettes.iter().for_each(|p| pl.extend_from_slice(p));
            pl.extend_from_slice(&[0; 8]);
            wr.write_chunk(png::chunk::ChunkType(PL), &pl).unwrap();
            wr.write_image_data(index).unwrap();
        }
        assert!(read(&out).unwrap_err().contains("doesn't match"));
        assert!(read(b"\x89PNG\r\n\x1a\n").is_err());
        assert!(read(b"GIF89a").is_err());
    }
}
