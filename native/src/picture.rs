//! Reading the pictures `omasim image` turns into formations: PNG, JPEG, GIF, WebP and
//! SVG. Every frame comes out as the whole picture a viewer would show at that moment (a
//! GIF's frames composited with their disposal modes, an animated WebP's with its
//! blending), in RGBA with straight alpha, with how long it shows. An SVG is drawn at
//! `SVG_SIDE` pixels across its longer side, whatever size it says it is, so even a small
//! icon has detail to spare for its dots. Pictures come from anywhere, so the decoders run
//! with limits on size, frame count and total work, an SVG may not reach outside itself
//! for files, and a bad file is an error, never a crash.

use std::io::Cursor;
use std::num::NonZeroU64;

/// How big a picture may be.
pub struct Limits {
    /// Widest or tallest, in pixels.
    pub max_side: u32,
    /// Pixels in one frame (the RGBA canvas is four bytes each).
    pub max_pixels: u64,
    /// Frames in a GIF: two minutes at 60 frames a second.
    pub max_frames: usize,
    /// Pixels over all frames, which bounds the time spent decoding: 7200 frames of up to
    /// about 740 x 740. Measured at the cap (2026-12): 25-60 s for an APNG or animated
    /// WebP, at under 300 MB. Only the import waits; the wallpaper reads the finished
    /// frames, never the picture.
    pub max_work: u64,
}

pub const LIMITS: Limits = Limits {
    max_side: 8192,
    max_pixels: 40_000_000,
    max_frames: 7200,
    max_work: 4_000_000_000,
};

/// With `--force`: animations (GIF, video, WebP, PNG) past the usual length, at the
/// user's peril. The GPU's budget still holds (a longer one gets fewer dots a frame), and
/// so does a ceiling, so a file can't ask for unbounded work or memory.
pub const FORCED: Limits = Limits { max_frames: 100_000, max_work: 40_000_000_000, ..LIMITS };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Png,
    Jpeg,
    Gif,
    Webp,
    Svg,
    Bmp,
    Ico,
    Tga,
    Tiff,
    Qoi,
    Pnm,
    /// MP4, MOV, WebM, MKV or AVI, decoded by ffmpeg.
    Video,
}

impl Kind {
    /// Its name, as messages say it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Png => "PNG",
            Kind::Jpeg => "JPEG",
            Kind::Gif => "GIF",
            Kind::Webp => "WebP",
            Kind::Svg => "SVG",
            Kind::Bmp => "BMP",
            Kind::Ico => "ICO",
            Kind::Tga => "TGA",
            Kind::Tiff => "TIFF",
            Kind::Qoi => "QOI",
            Kind::Pnm => "PNM",
            Kind::Video => "video",
        }
    }
}

pub use video::{GIT_BUILD, MIN_FFMPEG, TESTED_FFMPEG, run as run_tool, version as ffmpeg_version};

/// What Omasim reads, for messages.
pub const READS: &str = "a PNG, JPEG, GIF, WebP, SVG, BMP, ICO, TGA, TIFF, QOI or PNM picture, or an MP4, MOV, WebM or MKV video";

/// The longer side, in pixels, an SVG is drawn at.
pub const SVG_SIDE: u32 = 1024;
/// The biggest SVG file read.
pub const SVG_MAX_BYTES: usize = 16 << 20;
/// The biggest picture, GIF or video file read at all (a video's own limit).
pub const MAX_FILE: u64 = video::MAX_BYTES as u64;
const SVG_ERR: &str = "unreadable SVG";

/// What a file is, from its first bytes rather than its name.
pub fn kind(bytes: &[u8]) -> Option<Kind> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Kind::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(Kind::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Kind::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(Kind::Webp)
    } else if is_svg(bytes) {
        Some(Kind::Svg)
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") || bytes.starts_with(b"II+\0") || bytes.starts_with(b"MM\0+") {
        Some(Kind::Tiff)
    } else if bytes.starts_with(b"qoif") {
        Some(Kind::Qoi)
    } else if bytes.len() >= 18
        && bytes.starts_with(b"BM")
        && [12, 40, 52, 56, 64, 108, 124].contains(&u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]))
    {
        Some(Kind::Bmp)
    } else if is_ico(bytes) {
        Some(Kind::Ico)
    } else if bytes.len() >= 3 && bytes[0] == b'P' && (b'1'..=b'7').contains(&bytes[1]) && bytes[2].is_ascii_whitespace() {
        Some(Kind::Pnm)
    } else if is_video(bytes) {
        Some(Kind::Video)
    } else if is_tga(bytes) {
        Some(Kind::Tga)
    } else {
        None
    }
}

/// An icon (or cursor) file: a count of entries, each with a sane size and offset.
fn is_ico(b: &[u8]) -> bool {
    if b.len() < 22 || !(b.starts_with(&[0, 0, 1, 0]) || b.starts_with(&[0, 0, 2, 0])) {
        return false;
    }
    let n = u16::from_le_bytes([b[4], b[5]]) as usize;
    (1..=256).contains(&n)
        && b.len() >= 6 + 16 * n
        && (0..n).all(|i| {
            let e = &b[6 + 16 * i..6 + 16 * i + 16];
            let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
            let at = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
            size > 0 && at >= 6 + 16 * n && at.saturating_add(size) <= b.len()
        })
}

/// A video ffmpeg can read: MP4 or MOV (an `ftyp` box, but not HEIC or AVIF pictures,
/// which share it), WebM or MKV (EBML), or AVI.
fn is_video(b: &[u8]) -> bool {
    if b.len() >= 12 && &b[4..8] == b"ftyp" {
        return !matches!(&b[8..12], b"heic" | b"heix" | b"hevc" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"avif" | b"avis");
    }
    b.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) || (b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"AVI ")
}

/// A TGA picture, which has no magic number of its own: the footer newer ones carry, or
/// a header whose fields all make sense (formation code, which starts with text, never
/// does).
fn is_tga(b: &[u8]) -> bool {
    if b.len() >= 44 && b.ends_with(b"TRUEVISION-XFILE.\0") {
        return true;
    }
    if b.len() < 19 {
        return false;
    }
    let map = b[1];
    let w = u16::from_le_bytes([b[12], b[13]]);
    let h = u16::from_le_bytes([b[14], b[15]]);
    let mapped = matches!(b[2], 1 | 9);
    map <= 1
        && matches!(b[2], 1 | 2 | 3 | 9 | 10 | 11)
        && (map == 1) == mapped
        && (map == 1 || b[3..8].iter().all(|&x| x == 0))
        && w > 0
        && h > 0
        && matches!(b[16], 8 | 15 | 16 | 24 | 32)
        && b[17] & 0xc0 == 0
}

/// Bytes enough to tell an SVG by: its `<svg` comes after at most this much of XML
/// declaration, comments and doctype.
pub const SNIFF: usize = 64 << 10;

/// An SVG file: an `<svg` element first, after an optional byte order mark, whitespace,
/// XML declaration, comments and doctype (as editors write them).
fn is_svg(bytes: &[u8]) -> bool {
    let mut s = &bytes[..bytes.len().min(SNIFF)];
    s = s.strip_prefix(b"\xef\xbb\xbf").unwrap_or(s);
    loop {
        while let [c, rest @ ..] = s
            && c.is_ascii_whitespace()
        {
            s = rest;
        }
        let end = if s.starts_with(b"<?") {
            find(s, b"?>").map(|i| i + 2)
        } else if s.starts_with(b"<!--") {
            find(s, b"-->").map(|i| i + 3)
        } else if s.starts_with(b"<!DOCTYPE") || s.starts_with(b"<!doctype") {
            // A doctype may carry an internal subset in [ ], with '>'s of its own.
            let gt = find(s, b">");
            let after = match find(s, b"[") {
                Some(open) if gt.is_some_and(|g| open < g) => find(&s[open..], b"]").map(|c| open + c),
                _ => Some(0),
            };
            after.and_then(|a| find(&s[a..], b">").map(|i| a + i + 1))
        } else {
            break;
        };
        match end {
            Some(e) => s = &s[e..],
            None => return false,
        }
    }
    // `<svg`, or with a namespace prefix as in `<svg:svg`, then the end of the name.
    let Some(name) = s.strip_prefix(b"<") else { return false };
    let len = name.iter().position(|c| !(c.is_ascii_alphanumeric() || b":_-.".contains(c))).unwrap_or(name.len());
    let tag = &name[..len];
    (tag == b"svg" || tag.ends_with(b":svg")) && len < name.len()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub frames: usize,
}

/// How long a GIF frame shows, from its delay in hundredths of a second. Like browsers,
/// a delay under 20 ms counts as 100 ms: many GIFs say 0 and mean "the default".
pub fn gif_delay_ms(centis: u16) -> u32 {
    if centis < 2 {
        100
    } else {
        centis as u32 * 10
    }
}

/// Decodes `bytes`, calling `frame` with each frame in order: `width * height * 4` RGBA
/// bytes and how many milliseconds it shows (0 for a still picture). Frames are handed
/// over one at a time, so a long GIF never needs every full-size frame in memory at once.
pub fn decode(
    bytes: &[u8],
    limits: &Limits,
    frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    match kind(bytes) {
        Some(Kind::Png) => png_frame(bytes, limits, frame),
        Some(Kind::Jpeg) => jpeg_frame(bytes, limits, frame),
        Some(Kind::Gif) => gif_frames(bytes, limits, frame),
        Some(Kind::Webp) => webp_frames(bytes, limits, frame),
        Some(Kind::Svg) => svg_frame(bytes, limits, frame),
        Some(Kind::Video) => video::frames(bytes, limits, frame),
        Some(k) => raster_frame(bytes, k, limits, frame),
        None => Err(format!("not {}", READS)),
    }
}

/// A decoded frame and how many milliseconds it shows.
#[cfg(test)]
pub type Frame = (Vec<u8>, u32);

/// A picture's size from its header, before decoding it.
pub fn size(bytes: &[u8]) -> Result<(u32, u32), String> {
    match kind(bytes) {
        Some(Kind::Png) => {
            let mut dec = png::Decoder::new(Cursor::new(bytes));
            let h = dec.read_header_info().map_err(|e| format!("unreadable PNG: {}", e))?;
            Ok((h.width, h.height))
        }
        Some(Kind::Jpeg) => {
            use zune_jpeg::zune_core::bytestream::ZCursor;
            let mut dec = zune_jpeg::JpegDecoder::new(ZCursor::new(bytes));
            dec.decode_headers().map_err(|e| format!("unreadable JPEG: {:?}", e))?;
            let (w, h) = dec.dimensions().ok_or("unreadable JPEG: no size")?;
            Ok((w as u32, h as u32))
        }
        Some(Kind::Gif) => {
            let mut opts = gif::DecodeOptions::new();
            opts.skip_frame_decoding(true);
            let dec = opts.read_info(Cursor::new(bytes)).map_err(|e| format!("unreadable GIF: {}", e))?;
            Ok((dec.width() as u32, dec.height() as u32))
        }
        Some(Kind::Webp) => Ok(webp_decoder(bytes, &LIMITS)?.dimensions()),
        Some(Kind::Svg) => in_time(bytes, |b| Ok(svg_tree(b)?.1)),
        Some(Kind::Video) => Ok(video::probe(bytes, &LIMITS)?.size),
        Some(k) => std::panic::catch_unwind(|| match k {
            Kind::Bmp => crate::raster::bmp_size(bytes),
            Kind::Ico => crate::raster::ico_size(bytes),
            Kind::Tga => crate::raster::tga_size(bytes),
            Kind::Qoi => crate::raster::qoi_size(bytes),
            Kind::Pnm => crate::raster::pnm_size(bytes),
            Kind::Tiff => crate::tiff::size(bytes),
            _ => Err("no reader for this picture".into()),
        })
        .unwrap_or_else(|_| Err(format!("unreadable {}", k.name()))),
        None => Err(format!("not {}", READS)),
    }
}

/// How many frames a picture has, without decoding them (GIF frames are counted without
/// unpacking their pixels), so the sheet's size can be chosen before decoding. Stops
/// counting just past `limits.max_frames`, which `decode` would refuse anyway.
pub fn frame_count(bytes: &[u8], limits: &Limits) -> Result<usize, String> {
    match kind(bytes) {
        Some(Kind::Gif) => {}
        Some(Kind::Png) => {
            let err = |e: png::DecodingError| format!("unreadable PNG: {}", e);
            let reader = png::Decoder::new(Cursor::new(bytes)).read_info().map_err(err)?;
            let n = reader.info().animation_control.map_or(1, |a| a.num_frames.max(1) as usize);
            return Ok(n.min(limits.max_frames + 1));
        }
        Some(Kind::Video) => return Ok(video::probe(bytes, limits)?.frames.min(limits.max_frames + 1)),
        Some(Kind::Webp) => {
            let dec = webp_decoder(bytes, limits)?;
            let n = if dec.is_animated() { dec.num_frames() as usize } else { 1 };
            return Ok(n.min(limits.max_frames + 1));
        }
        _ => return Ok(1),
    }
    let mut opts = gif::DecodeOptions::new();
    opts.skip_frame_decoding(true);
    let err = |e: gif::DecodingError| format!("unreadable GIF: {}", e);
    let mut dec = opts.read_info(Cursor::new(bytes)).map_err(err)?;
    let mut n = 0;
    while dec.read_next_frame().map_err(err)?.is_some() {
        n += 1;
        if n > limits.max_frames {
            break;
        }
    }
    Ok(n)
}

/// Every frame, with its time, for when they're all wanted (tests, small pictures).
#[cfg(test)]
pub fn decode_all(bytes: &[u8], limits: &Limits) -> Result<(Picture, Vec<Frame>), String> {
    let mut out = vec![];
    let p = decode(bytes, limits, |px, ms| out.push((px.to_vec(), ms)))?;
    Ok((p, out))
}

pub fn check_size(w: u32, h: u32, limits: &Limits) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("the picture is empty".into());
    }
    if w > limits.max_side || h > limits.max_side {
        return Err(format!(
            "the picture is {}x{}; the most is {} pixels a side",
            w, h, limits.max_side
        ));
    }
    if w as u64 * h as u64 > limits.max_pixels {
        return Err(format!(
            "the picture is {}x{}; the most is {} megapixels",
            w,
            h,
            limits.max_pixels / 1_000_000
        ));
    }
    Ok(())
}

/// A PNG. An animated PNG gives its first frame, as a viewer without APNG support would.
fn png_frame(
    bytes: &[u8],
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    let budget = (limits.max_pixels * 8 + (1 << 20)) as usize;
    let mut dec = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: budget });
    dec.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let err = |e: png::DecodingError| format!("unreadable PNG: {}", e);
    let header = dec.read_header_info().map_err(err)?;
    let (w, h) = (header.width, header.height);
    check_size(w, h, limits)?;
    let mut reader = dec.read_info().map_err(err)?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the PNG is too big")?];
    if let Some(ac) = reader.info().animation_control
        && ac.num_frames > 1
    {
        return apng_frames(reader, buf, ac.num_frames as usize, (w, h), limits, frame);
    }
    let info = reader.next_frame(&mut buf).map_err(err)?;
    let (fw, fh) = (info.width, info.height);
    let rgba = png_rgba(&info, &buf)?;
    let mut canvas = vec![0u8; (w * h * 4) as usize];
    blit(&mut canvas, w, h, &rgba, 0, 0, fw, fh);
    frame(&canvas, 0);
    Ok(Picture { kind: Kind::Png, width: w, height: h, frames: 1 })
}

/// A PNG decoder's output as RGBA (it expands palettes and adds alpha, but greys stay
/// grey).
fn png_rgba(info: &png::OutputInfo, buf: &[u8]) -> Result<Vec<u8>, String> {
    let src = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => src.to_vec(),
        png::ColorType::Rgb => src.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => src.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => src.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("unreadable PNG: palette not expanded".into()),
    };
    if rgba.len() != (info.width * info.height * 4) as usize {
        return Err("unreadable PNG: wrong amount of pixel data".into());
    }
    Ok(rgba)
}

/// An animated PNG: each frame put on the canvas with its blend and dispose operations,
/// as a browser shows it.
fn apng_frames(
    mut reader: png::Reader<Cursor<&[u8]>>,
    mut buf: Vec<u8>,
    n: usize,
    (w, h): (u32, u32),
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    let err = |e: png::DecodingError| format!("unreadable PNG: {}", e);
    if n > limits.max_frames {
        return Err(format!("the PNG has more than {} frames", limits.max_frames));
    }
    if n as u64 * w as u64 * h as u64 > limits.max_work {
        return Err("the PNG is too long to convert".into());
    }
    // A picture that isn't part of the animation (shown only by viewers without APNG) is
    // skipped.
    if reader.info().frame_control.is_none() {
        reader.next_frame(&mut buf).map_err(err)?;
    }
    let mut canvas = vec![0u8; (w * h * 4) as usize];
    let mut saved: Vec<u8> = vec![];
    for k in 0..n {
        let info = reader.next_frame(&mut buf).map_err(err)?;
        let fc = reader.info().frame_control.ok_or("unreadable PNG: a frame without its fcTL")?;
        let (fx, fy, fw, fh) = (fc.x_offset, fc.y_offset, info.width, info.height);
        if fx.saturating_add(fw) > w || fy.saturating_add(fh) > h {
            return Err("unreadable PNG: a frame outside the picture".into());
        }
        let rgba = png_rgba(&info, &buf)?;
        // "Previous" on the first frame means "background" (APNG spec).
        let dispose = match fc.dispose_op {
            png::DisposeOp::Previous if k == 0 => png::DisposeOp::Background,
            d => d,
        };
        if dispose == png::DisposeOp::Previous {
            saved.clone_from(&canvas);
        }
        for row in 0..fh {
            for col in 0..fw {
                let s = ((row * fw + col) * 4) as usize;
                let d = (((fy + row) * w + fx + col) * 4) as usize;
                let src: [u8; 4] = rgba[s..s + 4].try_into().unwrap();
                let out = match fc.blend_op {
                    png::BlendOp::Source => src,
                    png::BlendOp::Over => over(src, canvas[d..d + 4].try_into().unwrap()),
                };
                canvas[d..d + 4].copy_from_slice(&out);
            }
        }
        let den = if fc.delay_den == 0 { 100 } else { fc.delay_den as u32 };
        frame(&canvas, webp_delay_ms(fc.delay_num as u32 * 1000 / den));
        match dispose {
            png::DisposeOp::Background => clear(&mut canvas, w, h, fx, fy, fw, fh),
            png::DisposeOp::Previous => std::mem::swap(&mut canvas, &mut saved),
            png::DisposeOp::None => {}
        }
    }
    Ok(Picture { kind: Kind::Png, width: w, height: h, frames: n })
}

/// `src` over `dst`, straight alpha.
fn over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = src[3] as u32;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = dst[3] as u32 * (255 - sa) / 255;
    let a = sa + da;
    let c = |i: usize| ((src[i] as u32 * sa + dst[i] as u32 * da) / a) as u8;
    [c(0), c(1), c(2), a as u8]
}

/// The pictures Omasim's own readers decode (BMP, ICO, TGA, TIFF, QOI, PNM): one frame,
/// the first full-size page of a TIFF, the largest picture in an icon.
fn raster_frame(
    bytes: &[u8],
    k: Kind,
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    // The readers check every index; this catches anything they missed, so a damaged
    // file is an error rather than a crash.
    let read = std::panic::catch_unwind(|| match k {
        Kind::Bmp => crate::raster::bmp(bytes, limits),
        Kind::Ico => crate::raster::ico(bytes, limits),
        Kind::Tga => crate::raster::tga(bytes, limits),
        Kind::Qoi => crate::raster::qoi(bytes, limits),
        Kind::Pnm => crate::raster::pnm(bytes, limits),
        Kind::Tiff => crate::tiff::decode(bytes, limits),
        _ => Err("no reader for this picture".into()),
    });
    let (w, h, px) = read.unwrap_or_else(|_| Err(format!("unreadable {}", k.name())))?;
    check_size(w, h, limits)?;
    if px.len() != w as usize * h as usize * 4 {
        return Err(format!("unreadable {}: wrong amount of pixel data", k.name()));
    }
    frame(&px, 0);
    Ok(Picture { kind: k, width: w, height: h, frames: 1 })
}

fn jpeg_frame(
    bytes: &[u8],
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default()
        .set_max_width(limits.max_side as usize)
        .set_max_height(limits.max_side as usize)
        // RGB rather than RGBA: zune-jpeg can't add alpha to a JPEG marked as plain RGB
        // (as a TIFF's often are), and a JPEG has none to give.
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    let err = |e: zune_jpeg::errors::DecodeErrors| format!("unreadable JPEG: {:?}", e);
    dec.decode_headers().map_err(err)?;
    let (w, h) = dec.dimensions().ok_or("unreadable JPEG: no size")?;
    check_size(w as u32, h as u32, limits)?;
    let px = dec.decode().map_err(err)?;
    let n = w * h;
    // RGB was asked for, but a decoder may still hand back another number of channels.
    let rgba: Vec<u8> = if px.len() == n * 4 {
        px
    } else if px.len() == n * 3 {
        px.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect()
    } else if px.len() == n {
        px.iter().flat_map(|&g| [g, g, g, 255]).collect()
    } else {
        return Err("unreadable JPEG: wrong amount of pixel data".into());
    };
    frame(&rgba, 0);
    Ok(Picture { kind: Kind::Jpeg, width: w as u32, height: h as u32, frames: 1 })
}

fn gif_frames(
    bytes: &[u8],
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    opts.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(limits.max_pixels * 4).unwrap_or(NonZeroU64::MIN),
    ));
    let err = |e: gif::DecodingError| format!("unreadable GIF: {}", e);
    let mut dec = opts.read_info(Cursor::new(bytes)).map_err(err)?;
    let (w, h) = (dec.width() as u32, dec.height() as u32);
    check_size(w, h, limits)?;
    let mut canvas = vec![0u8; (w * h * 4) as usize];
    let mut saved: Vec<u8> = vec![];
    let mut count = 0usize;
    while let Some(f) = dec.read_next_frame().map_err(err)? {
        count += 1;
        if count > limits.max_frames {
            return Err(format!("the GIF has more than {} frames", limits.max_frames));
        }
        if count as u64 * w as u64 * h as u64 > limits.max_work {
            return Err("the GIF is too long to convert".into());
        }
        let (fx, fy, fw, fh) = (f.left as u32, f.top as u32, f.width as u32, f.height as u32);
        if f.buffer.len() != (fw * fh * 4) as usize {
            return Err("unreadable GIF: wrong amount of pixel data".into());
        }
        // "Restore to previous" puts back what was under this frame once it's shown.
        if f.dispose == gif::DisposalMethod::Previous {
            saved.clone_from(&canvas);
        }
        blit(&mut canvas, w, h, &f.buffer, fx, fy, fw, fh);
        frame(&canvas, gif_delay_ms(f.delay));
        match f.dispose {
            gif::DisposalMethod::Background => clear(&mut canvas, w, h, fx, fy, fw, fh),
            gif::DisposalMethod::Previous => std::mem::swap(&mut canvas, &mut saved),
            _ => {}
        }
    }
    if count == 0 {
        return Err("the GIF has no frames".into());
    }
    Ok(Picture { kind: Kind::Gif, width: w, height: h, frames: count })
}

fn webp_decoder<B: AsRef<[u8]>>(bytes: B, limits: &Limits) -> Result<image_webp::WebPDecoder<Cursor<B>>, String> {
    let len = bytes.as_ref().len();
    let mut dec = image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(webp_err)?;
    // Room for a whole canvas and the frame being blended onto it, and the file.
    dec.set_memory_limit((limits.max_pixels * 8) as usize + len);
    Ok(dec)
}

fn webp_err(e: image_webp::DecodingError) -> String {
    format!("unreadable WebP: {}", e)
}

/// How long an animated WebP frame shows: like a GIF's, under 20 ms counts as 100 ms, as
/// browsers do.
pub fn webp_delay_ms(ms: u32) -> u32 {
    if ms < 20 { 100 } else { ms }
}

/// A WebP, still or animated. The decoder blends an animated one's frames onto the
/// canvas itself, so each frame comes out whole.
fn webp_frames(
    bytes: &[u8],
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    // An animation is blended in RGBA, as browsers do, even when the file doesn't say it
    // has alpha (the flag is only a hint, and ImageMagick leaves it out): frames can still
    // be cleared to see-through. Setting it on a copy makes the decoder hand back RGBA.
    let mut copy;
    let bytes = if bytes.len() > 20 && &bytes[12..16] == b"VP8X" && bytes[20] & 0x02 != 0 {
        copy = bytes.to_vec();
        copy[20] |= 0x10;
        &copy[..]
    } else {
        bytes
    };
    let mut dec = webp_decoder(bytes, limits)?;
    let (w, h) = dec.dimensions();
    check_size(w, h, limits)?;
    let alpha = dec.has_alpha();
    let mut buf = vec![0u8; dec.output_buffer_size().ok_or("the WebP is too big")?];
    let mut rgba = if alpha { vec![] } else { vec![0u8; (w * h * 4) as usize] };
    let mut emit = |buf: &[u8], ms: u32| {
        if alpha {
            frame(buf, ms);
        } else {
            for (d, s) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(buf.as_chunks::<3>().0) {
                *d = [s[0], s[1], s[2], 255];
            }
            frame(&rgba, ms);
        }
    };
    if !dec.is_animated() {
        dec.read_image(&mut buf).map_err(webp_err)?;
        emit(&buf, 0);
        return Ok(Picture { kind: Kind::Webp, width: w, height: h, frames: 1 });
    }
    let n = dec.num_frames() as usize;
    if n == 0 {
        return Err("the WebP has no frames".into());
    }
    if n > limits.max_frames {
        return Err(format!("the WebP has more than {} frames", limits.max_frames));
    }
    if n as u64 * w as u64 * h as u64 > limits.max_work {
        return Err("the WebP is too long to convert".into());
    }
    // Disposing a frame clears it to see-through, as browsers do. (The decoder would use
    // the file's background colour, and without one, leave the frame in place.)
    dec.set_background_color([0, 0, 0, 0]).map_err(webp_err)?;
    for _ in 0..n {
        let ms = dec.read_frame(&mut buf).map_err(webp_err)?;
        emit(&buf, webp_delay_ms(ms));
    }
    Ok(Picture { kind: Kind::Webp, width: w, height: h, frames: n })
}

/// An SVG, parsed with nothing fetched from outside it (pictures inside it must be
/// embedded as data: URLs), and the size it's drawn at.
fn svg_tree(bytes: &[u8]) -> Result<(resvg::usvg::Tree, (u32, u32)), String> {
    use resvg::usvg;
    if bytes.len() > SVG_MAX_BYTES {
        return Err(format!("the SVG is over {} MB", SVG_MAX_BYTES >> 20));
    }
    // Embedded pictures (data: URLs) are decoded by resvg, past Omasim's own decoders,
    // so their size is checked first: a small PNG can claim to be 30000 pixels square,
    // gigabytes once decoded.
    let text = svg_text_len(bytes);
    if text > SVG_TEXT_MAX {
        return Err(format!(
            "the SVG holds about {} characters of text; the most is {} (convert the text to outlines)",
            text, SVG_TEXT_MAX
        ));
    }
    let embedded = usvg::ImageHrefResolver::default_data_resolver();
    // Counted over every decode, as each use of a picture decodes it again.
    let spent = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut opt = usvg::Options {
        resources_dir: None,
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(move |mime, data, opts| {
                // An SVG inside an SVG would be read with none of these checks on its own
                // text and pictures (and can nest again): not drawn.
                if kind(&data) == Some(Kind::Svg) {
                    return None;
                }
                let raster = matches!(kind(&data), Some(Kind::Png | Kind::Jpeg | Kind::Gif | Kind::Webp));
                if raster {
                    let Ok((w, h)) = size(&data) else { return None };
                    if check_size(w, h, &LIMITS).is_err() {
                        return None;
                    }
                    let px = w as u64 * h as u64;
                    if spent.fetch_add(px, std::sync::atomic::Ordering::Relaxed) + px > SVG_EMBEDDED_MAX {
                        return None;
                    }
                }
                embedded(mime, data, opts)
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    // Text is drawn with the fonts installed, which are only looked up when there's some.
    if find(bytes, b"<text").is_some() || find(bytes, b":text").is_some() {
        opt.fontdb_mut().load_system_fonts();
    }
    let tree = usvg::Tree::from_data(bytes, &opt).map_err(|e| format!("{}: {}", SVG_ERR, e))?;
    let size = tree.size();
    let (sw, sh) = (size.width() as f64, size.height() as f64);
    if !(sw > 0.0 && sh > 0.0 && sw.is_finite() && sh.is_finite()) {
        return Err("the SVG has no size".into());
    }
    let scale = SVG_SIDE as f64 / sw.max(sh);
    svg_filters_ok(tree.root(), scale as f32)?;
    let w = ((sw * scale).round() as u32).clamp(1, SVG_SIDE);
    let h = ((sh * scale).round() as u32).clamp(1, SVG_SIDE);
    Ok((tree, (w, h)))
}

/// Cells a filter may read for each pixel it draws (morphology's and convolution's
/// kernels): enough for any real effect at the size SVGs are drawn here.
const SVG_KERNEL_MAX: f64 = 4096.0;
/// Turbulence octaves: past about ten each adds less than a level of colour.
const SVG_OCTAVES_MAX: u32 = 24;

/// Refuses filters whose cost has no bound in the file's size: resvg runs them on the
/// CPU for every pixel, so a 200-byte SVG asking for a morphology radius of 100000 (or a
/// hundred million turbulence octaves) would never finish. `scale` is how many pixels a
/// unit of the group's parent draws as.
fn svg_filters_ok(g: &resvg::usvg::Group, scale: f32) -> Result<(), String> {
    use resvg::usvg::{ImageKind, Node, filter::Kind as F};
    let (sx, sy) = g.abs_transform().get_scale();
    let (sx, sy) = ((sx * scale) as f64, (sy * scale) as f64);
    for f in g.filters() {
        for p in f.primitives() {
            let kernel = match p.kind() {
                F::Morphology(m) => (2.0 * m.radius_x().get() as f64 * sx + 1.0) * (2.0 * m.radius_y().get() as f64 * sy + 1.0),
                F::ConvolveMatrix(c) => c.matrix().columns() as f64 * c.matrix().rows() as f64,
                F::Turbulence(t) if t.num_octaves() > SVG_OCTAVES_MAX => {
                    return Err(format!("the SVG's turbulence filter has {} octaves; the most is {}", t.num_octaves(), SVG_OCTAVES_MAX));
                }
                _ => 0.0,
            };
            if kernel.is_nan() || kernel > SVG_KERNEL_MAX {
                return Err("the SVG has a filter too big to draw (a morphology or convolution far wider than the picture needs)".into());
            }
        }
    }
    for n in g.children() {
        match n {
            Node::Group(c) => svg_filters_ok(c, scale)?,
            Node::Image(i) => {
                if let ImageKind::SVG(t) = i.kind() {
                    let inner = i.size().width().max(i.size().height()) / t.size().width().max(t.size().height());
                    // Drawn into the image's box: its own units at that box's scale.
                    svg_filters_ok(t.root(), sx.max(sy) as f32 * inner)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// How long reading and drawing an SVG may take. resvg's work isn't bounded by the
/// file's size everywhere (text, nested pictures): past this the picture is refused.
const SVG_TIME: std::time::Duration = std::time::Duration::from_secs(60);
/// Characters of text an SVG may hold: each is shaped and outlined with the system's
/// fonts, at a cost that grows faster than the text (100,000 took 30 s and gigabytes).
const SVG_TEXT_MAX: usize = 10_000;
/// Pixels of embedded pictures one SVG may decode, over every use of them (a picture
/// drawn 300 times by `<use>` is decoded 300 times).
const SVG_EMBEDDED_MAX: u64 = 200_000_000;

/// Runs `f` on its own thread, giving up after `SVG_TIME`. The thread is left to finish
/// on its own; the command that asked ends soon after with the error.
fn in_time<T: Send + 'static>(bytes: &[u8], f: fn(&[u8]) -> Result<T, String>) -> Result<T, String> {
    let owned = bytes.to_vec();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(f(&owned));
        })
        .map_err(|e| format!("{}: {}", SVG_ERR, e))?;
    rx.recv_timeout(SVG_TIME)
        .unwrap_or_else(|_| Err(format!("the SVG took over {} s to draw; it may be built never to finish", SVG_TIME.as_secs())))
}

/// Characters of text an SVG asks to lay out: the text inside its `<text>` elements
/// (tspans, textPaths, CDATA and entities included, as the parser sees them), times one
/// more than its `<use>` elements, as each use can lay the same text out again. Style
/// sheets and titles don't count. A file the parser refuses counts nothing here and is
/// refused by usvg next.
fn svg_text_len(bytes: &[u8]) -> usize {
    use resvg::usvg::roxmltree;
    let Ok(text) = std::str::from_utf8(bytes) else { return 0 };
    if !text.contains("text") {
        return 0;
    }
    // No entity resolver: external entities (files) are never read.
    let opt = roxmltree::ParsingOptions { allow_dtd: true, nodes_limit: 1_000_000, ..Default::default() };
    let Ok(doc) = roxmltree::Document::parse_with_options(text, opt) else { return 0 };
    let mut chars = 0usize;
    let mut uses = 0usize;
    for n in doc.descendants() {
        if n.is_element() && n.tag_name().name() == "use" {
            uses += 1;
        } else if n.is_text()
            && n.ancestors().any(|a| a.is_element() && a.tag_name().name() == "text")
        {
            chars += n.text().map_or(0, |t| t.chars().filter(|c| !c.is_whitespace()).count());
        }
    }
    chars.saturating_mul(uses + 1)
}

/// Draws an SVG at `SVG_SIDE` across: straight-alpha RGBA and its size.
fn svg_render(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    use resvg::tiny_skia;
    let (tree, (w, h)) = svg_tree(bytes)?;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("the SVG is too big")?;
    let size = tree.size();
    let t = tiny_skia::Transform::from_scale(w as f32 / size.width(), h as f32 / size.height());
    resvg::render(&tree, t, &mut pixmap.as_mut());
    // The pixmap's colours are premultiplied by alpha; pictures here aren't.
    let rgba: Vec<u8> = pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    Ok((rgba, w, h))
}

fn svg_frame(
    bytes: &[u8],
    limits: &Limits,
    mut frame: impl FnMut(&[u8], u32),
) -> Result<Picture, String> {
    let (rgba, w, h) = in_time(bytes, svg_render)?;
    check_size(w, h, limits)?;
    if rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        return Err("nothing in the SVG is drawn (pictures it links to aren't read, nor embedded ones too big to import on their own: embed smaller ones, or export it as a PNG)".into());
    }
    frame(&rgba, 0);
    Ok(Picture { kind: Kind::Svg, width: w, height: h, frames: 1 })
}

/// Videos, through ffmpeg (Omarchy has it; it isn't linked, so nothing is added to
/// Omasim for it). ffprobe gives the size, frame rate and length, then ffmpeg hands over
/// the frames as raw RGBA, already shrunk and at most 30 a second. It reads only the file
/// (no network, no playlists), with no audio, and stops at the frame limit.
mod video {
    use super::{Limits, Picture, Kind, check_size};
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// The longer side the frames are shrunk to: plenty for the dots.
    pub const SIDE: u32 = 640;
    /// Frames a second, at most.
    pub const FPS: f64 = 30.0;
    /// The biggest video file read.
    pub const MAX_BYTES: usize = 512 << 20;

    pub struct Probe {
        pub size: (u32, u32),
        pub frames: usize,
        pub fps: f64,
    }

    /// The video in a private file while ffmpeg reads it (an MP4's index can be at the
    /// end, so it can't always be streamed), removed afterwards.
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new(bytes: &[u8]) -> Result<Temp, String> {
            if bytes.len() > MAX_BYTES {
                return Err(format!("the video is over {} MB", MAX_BYTES >> 20));
            }
            use std::os::unix::fs::OpenOptionsExt;
            let dir = crate::paths::private_dir()?;
            let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let p = dir.join(format!("omasim-video-{}-{}", std::process::id(), n));
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
            // Owned from the moment it exists, so a failed write (a full disk) removes it too.
            let t = Temp(p);
            std::io::Write::write_all(&mut f, bytes).map_err(|e| format!("{}: {}", t.0.display(), e))?;
            Ok(t)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// The system's ffmpeg (pacman's `ffmpeg` package, which Omasim's package depends
    /// on), by its full path: a same-named program earlier on PATH is never run, so the
    /// version checked is the version used.
    pub const FFMPEG: &str = "/usr/bin/ffmpeg";
    pub const FFPROBE: &str = "/usr/bin/ffprobe";
    /// The oldest ffmpeg Omasim is tested with (its package's `ffmpeg>=` dependency says
    /// the same), and the newest. A newer one is used, and `omasim version` says it's
    /// untested; an older one is refused.
    pub const MIN_FFMPEG: (u32, u32) = (9, 0);
    pub const TESTED_FFMPEG: &str = "9.0.2";
    /// What `version` gives for a build from ffmpeg's git.
    pub const GIT_BUILD: (u32, u32, u32) = (u32::MAX, 0, 0);
    /// How long ffprobe may take, and ffmpeg for the whole conversion. A crafted file
    /// can't make either run forever.
    const PROBE_TIME: Duration = Duration::from_secs(30);
    const CONVERT_TIME: Duration = Duration::from_secs(600);
    /// The most of ffprobe's answer (and of either tool's messages) kept.
    const MAX_ANSWER: usize = 1 << 20;

    fn tool(path: &str) -> Command {
        let mut c = Command::new(path);
        c.stdin(Stdio::null());
        c
    }

    fn missing(path: &str, e: std::io::Error) -> String {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("videos need {} (install ffmpeg)", path)
        } else {
            format!("{}: {}", path, e)
        }
    }

    /// "ffmpeg version n9.0.2 ..." or "ffmpeg version 9.0.2-1 ...": the numbers.
    pub fn parse_version(line: &str) -> Option<(u32, u32, u32)> {
        let v = line.split_whitespace().nth(2)?.trim_start_matches('n');
        let mut it = v.split(|c: char| !c.is_ascii_digit());
        let major = it.next()?.parse().ok()?;
        let minor = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
        let patch = it.next().and_then(|m| m.parse().ok()).unwrap_or(0);
        Some((major, minor, patch))
    }

    /// The installed ffmpeg's version, asked once.
    pub fn version() -> Result<(u32, u32, u32), String> {
        static V: std::sync::OnceLock<Result<(u32, u32, u32), String>> = std::sync::OnceLock::new();
        V.get_or_init(|| {
            let (out, _, _) = run(crate::paths::confined(&mut tool(FFMPEG), &[]).arg("-version"), Duration::from_secs(10)).map_err(|e| missing(FFMPEG, e))?;
            let first = String::from_utf8_lossy(&out).lines().next().unwrap_or("").to_string();
            // A build from ffmpeg's git ("N-118000-g…") has no release number: newer
            // than any release, so newer than the oldest tested.
            if first.split_whitespace().nth(2).is_some_and(|v| v.starts_with("N-")) {
                return Ok(GIT_BUILD);
            }
            parse_version(&first).ok_or_else(|| format!("can't tell which ffmpeg this is: {:?}", first))
        })
        .clone()
    }

    /// Videos need an ffmpeg at least as new as the oldest tested.
    fn check_version() -> Result<(), String> {
        let v = version()?;
        if (v.0, v.1) < MIN_FFMPEG {
            return Err(format!(
                "videos need ffmpeg {}.{} or newer (this is {}.{}.{})",
                MIN_FFMPEG.0, MIN_FFMPEG.1, v.0, v.1, v.2
            ));
        }
        Ok(())
    }

    /// Reads a pipe to its end on its own thread, keeping the first `MAX_ANSWER` bytes and
    /// throwing the rest away, so the tool never blocks on a full pipe.
    fn drain(mut r: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let mut buf = [0u8; 8192];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let room = MAX_ANSWER.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
            kept
        })
    }

    /// Runs a tool to the end with a time limit: (stdout, stderr, whether it finished
    /// in time). Each output keeps at most `MAX_ANSWER` bytes.
    pub fn run(c: &mut Command, limit: Duration) -> std::io::Result<(Vec<u8>, Vec<u8>, bool)> {
        let mut child = crate::paths::own_group(c).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let out = drain(child.stdout.take().expect("piped"));
        let err = drain(child.stderr.take().expect("piped"));
        let end = Instant::now() + limit;
        let finished = loop {
            if child.try_wait()?.is_some() {
                break true;
            }
            if Instant::now() >= end {
                crate::paths::kill_group(child.id());
                let _ = child.wait();
                break false;
            }
            // Quick tools (owe answers in a few ms, on the frame loop) aren't kept waiting
            // for a long sleep; slow ones are checked less often.
            let waited = limit.saturating_sub(end.saturating_duration_since(Instant::now()));
            std::thread::sleep(if waited < Duration::from_millis(50) { Duration::from_millis(1) } else { Duration::from_millis(10) });
        };
        // Anything it left running would hold its pipes open: gone with the group. (Its ID
        // can't name anyone else's group: Linux reuses no ID while a group by it has a
        // member, and with none left this signal finds nobody; IDs cycle through millions,
        // so this moment can't see it reused.)
        crate::paths::kill_group(child.id());
        Ok((out.join().unwrap_or_default(), err.join().unwrap_or_default(), finished))
    }

    /// The one demuxer ffmpeg may use, from the same magic numbers `is_video` checks: the
    /// container is never guessed, so a file can't pass as a playlist or concat list that
    /// points ffmpeg at other files.
    pub fn demuxer(b: &[u8]) -> Option<&'static str> {
        if !super::is_video(b) {
            None
        } else if b.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
            Some("matroska")
        } else if b.starts_with(b"RIFF") {
            Some("avi")
        } else {
            Some("mov")
        }
    }

    /// Options that keep a container to itself: a MOV/MP4 may name other files to read
    /// its tracks from ("external data references"); ffmpeg doesn't follow them by
    /// default, and this says so outright, whatever the default becomes.
    fn no_links(demuxer: &str) -> &'static [&'static str] {
        if demuxer == "mov" { &["-enable_drefs", "0"] } else { &[] }
    }

    fn rate(s: &str) -> Option<f64> {
        let (n, d) = s.split_once('/').unwrap_or((s, "1"));
        let r = n.trim().parse::<f64>().ok()? / d.trim().parse::<f64>().ok()?;
        (r.is_finite() && r > 0.0).then_some(r)
    }

    fn probe_file(path: &std::path::Path, demuxer: &str, limits: &Limits) -> Result<Probe, String> {
        check_version()?;
        let (stdout, stderr, finished) = run(
            crate::paths::confined(&mut tool(FFPROBE), &[path])
                .args(["-v", "error", "-protocol_whitelist", "file", "-f", demuxer])
                .args(no_links(demuxer))
                .args(["-select_streams", "v:0", "-show_entries",
                    "stream=width,height,avg_frame_rate,r_frame_rate,nb_frames,duration:stream_side_data=rotation:stream_tags=rotate,DURATION:format=duration",
                    "-of", "json"])
                .arg(path),
            PROBE_TIME,
        )
        .map_err(|e| missing(FFPROBE, e))?;
        if !finished {
            return Err(format!("unreadable video: ffprobe took over {} s", PROBE_TIME.as_secs()));
        }
        // ffmpeg names the file it read: the private copy's path means nothing to the user.
        let err = || format!("unreadable video: {}", String::from_utf8_lossy(&stderr).lines().next().unwrap_or("ffprobe found no picture in it").replace(&path.display().to_string(), "the video").chars().take(300).collect::<String>());
        let v: serde_json::Value = serde_json::from_slice(&stdout).map_err(|_| err())?;
        let st = v["streams"].get(0).ok_or_else(err)?;
        let (mut w, mut h) = (st["width"].as_u64().unwrap_or(0) as u32, st["height"].as_u64().unwrap_or(0) as u32);
        if w == 0 || h == 0 {
            return Err(err());
        }
        // A phone video filmed upright is stored sideways with a rotation; ffmpeg turns
        // it upright, so the size swaps.
        let rot = st["side_data_list"].as_array().and_then(|l| l.iter().find_map(|d| d["rotation"].as_f64()))
            .or_else(|| st["tags"]["rotate"].as_str().and_then(|r| r.parse::<f64>().ok()))
            .unwrap_or(0.0);
        if (rot.abs() as i64 / 90) % 2 == 1 {
            std::mem::swap(&mut w, &mut h);
        }
        let src_fps = st["avg_frame_rate"].as_str().and_then(rate).or_else(|| st["r_frame_rate"].as_str().and_then(rate)).unwrap_or(FPS);
        let fps = src_fps.min(FPS);
        // The video stream's own length: Matroska/WebM keep it in a DURATION tag
        // ("00:00:02.000000000"), not the stream's duration; the container's (which an
        // audio track longer than the picture stretches) only when neither is there.
        let tag_secs = st["tags"]["DURATION"].as_str().and_then(|t| {
            let mut secs = 0.0;
            for part in t.split(':') {
                secs = secs * 60.0 + part.parse::<f64>().ok()?;
            }
            Some(secs)
        });
        let secs = st["duration"].as_str().and_then(|d| d.parse::<f64>().ok())
            .or(tag_secs)
            .or_else(|| v["format"]["duration"].as_str().and_then(|d| d.parse::<f64>().ok()))
            .filter(|d| d.is_finite() && *d > 0.0);
        let frames = match secs {
            Some(d) => (d * fps).ceil() as usize,
            None => st["nb_frames"].as_str().and_then(|n| n.parse::<usize>().ok()).map(|n| (n as f64 * fps / src_fps).ceil() as usize).unwrap_or(1),
        }
        .max(1);
        // Shrunk to SIDE on its longer side, even sizes (some of ffmpeg's scalers want them).
        let k = (SIDE as f64 / w.max(h) as f64).min(1.0);
        let even = |x: u32| ((x as f64 * k / 2.0).round() as u32 * 2).max(2);
        let size = (even(w), even(h));
        check_size(size.0, size.1, limits)?;
        Ok(Probe { size, frames, fps })
    }

    pub fn probe(bytes: &[u8], limits: &Limits) -> Result<Probe, String> {
        let d = demuxer(bytes).ok_or("not a video")?;
        let t = Temp::new(bytes)?;
        probe_file(&t.0, d, limits)
    }

    pub fn frames(bytes: &[u8], limits: &Limits, mut frame: impl FnMut(&[u8], u32)) -> Result<Picture, String> {
        let d = demuxer(bytes).ok_or("not a video")?;
        let t = Temp::new(bytes)?;
        let p = probe_file(&t.0, d, limits)?;
        let (w, h) = p.size;
        // The same limits as a GIF's.
        if p.frames > limits.max_frames {
            return Err(format!(
                "the video is more than {} frames ({:.0} s at {:.0} frames a second)",
                limits.max_frames,
                limits.max_frames as f64 / p.fps,
                p.fps
            ));
        }
        if p.frames as u64 * w as u64 * h as u64 > limits.max_work {
            return Err("the video is too long to convert".into());
        }
        let mut ff = tool(FFMPEG);
        crate::paths::confined(&mut ff, &[&t.0]);
        let mut child = crate::paths::own_group(&mut ff)
            .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-f", d])
            .args(no_links(d))
            .arg("-i")
            .arg(&t.0)
            .args(["-an", "-sn", "-dn", "-frames:v", &p.frames.to_string(), "-vf",
                &format!("fps={},scale={}:{}:flags=area", p.fps, w, h),
                "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| missing(FFMPEG, e))?;
        let mut out = child.stdout.take().ok_or("ffmpeg gave no output")?;
        // Its messages are read alongside, or a file that makes it say a lot would fill
        // the pipe and stall it (and Omasim with it); and it's stopped if it runs too long.
        let messages = drain(child.stderr.take().ok_or("ffmpeg gave no output")?);
        let child = std::sync::Arc::new(std::sync::Mutex::new(child));
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let watchdog = {
            let child = child.clone();
            std::thread::spawn(move || {
                let late = wait.recv_timeout(CONVERT_TIME).is_err_and(|e| e == std::sync::mpsc::RecvTimeoutError::Timeout);
                if late && let Ok(c) = child.lock() {
                    crate::paths::kill_group(c.id());
                }
                late
            })
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let ms = (1000.0 / p.fps).round() as u32;
        let mut n = 0;
        while n < p.frames {
            match out.read_exact(&mut buf) {
                Ok(()) => {
                    frame(&buf, ms.max(1));
                    n += 1;
                }
                Err(_) => break,
            }
        }
        drop(out);
        let mut status = None;
        if let Ok(mut c) = child.lock() {
            // Its output is closed or complete, so it ends by itself in a moment: its exit
            // status says whether the video was read to the end.
            let end = Instant::now() + Duration::from_secs(2);
            while status.is_none() && Instant::now() < end {
                match c.try_wait() {
                    Ok(Some(s)) => status = Some(s),
                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
            // Done: it (and anything it started) gets no more say.
            crate::paths::kill_group(c.id());
            let _ = c.wait();
        }
        let _ = done.send(());
        let late = watchdog.join().unwrap_or(false);
        let msg = String::from_utf8_lossy(&messages.join().unwrap_or_default()).into_owned();
        let said = |or: &str| {
            msg.lines()
                .next()
                .unwrap_or(or)
                .replace(&t.0.display().to_string(), "the video")
                .chars()
                .take(300)
                .collect::<String>()
        };
        if late {
            return Err(format!("unreadable video: ffmpeg took over {} s", CONVERT_TIME.as_secs()));
        }
        if n == 0 {
            return Err(format!("unreadable video: {}", said("ffmpeg gave no frames")));
        }
        // Stopped partway: an error, or far fewer frames than the video says it has (a
        // few short is only its frame count being an estimate).
        // ffmpeg exits 0 on a file cut short ("File ended prematurely"), so anything it
        // said at -v error counts too.
        let failed = status.is_none_or(|s| !s.success()) || !msg.trim().is_empty();
        if n < p.frames && (failed || n < p.frames - p.frames / 10) {
            return Err(format!(
                "unreadable video: ffmpeg stopped after {} of its {} frames{}",
                n,
                p.frames,
                if failed { format!(" ({})", said("it failed")) } else { String::new() }
            ));
        }
        Ok(Picture { kind: Kind::Video, width: w, height: h, frames: n })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn ffmpeg_versions_read() {
            assert_eq!(parse_version("ffmpeg version n9.0.2 Copyright (c) 2000-2026"), Some((9, 0, 2)));
            assert_eq!(parse_version("ffmpeg version 7.1.1-1ubuntu1 Copyright"), Some((7, 1, 1)));
            assert_eq!(parse_version("ffmpeg version 10.0 Copyright"), Some((10, 0, 0)));
            assert_eq!(parse_version("ffmpeg version N-118000-gdeadbeef"), None);
            assert_eq!(parse_version(""), None);
        }

        #[test]
        fn tools_are_stopped_and_never_stall_on_messages() {
            // One that runs too long is killed at its limit.
            let t = Instant::now();
            let (_, _, finished) = run(Command::new("sleep").arg("20"), Duration::from_millis(200)).unwrap();
            assert!(!finished && t.elapsed() < Duration::from_secs(5));
            // So is one whose child keeps its output open: the whole group goes.
            let t = Instant::now();
            let (_, _, finished) = run(Command::new("sh").args(["-c", "sleep 30 & sleep 30"]), Duration::from_millis(200)).unwrap();
            assert!(!finished && t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
            // And one that finishes but leaves a child holding its pipes doesn't hold us.
            let t = Instant::now();
            let (out, _, finished) = run(Command::new("sh").args(["-c", "sleep 30 & echo hi"]), Duration::from_secs(10)).unwrap();
            assert!(finished && out == b"hi\n" && t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
            // One that floods both outputs (far past a pipe's 64 KiB) finishes, keeping
            // only the first MAX_ANSWER bytes of each.
            let (out, err, finished) = run(
                Command::new("sh").args(["-c", "head -c 8000000 /dev/zero; head -c 8000000 /dev/zero >&2"]),
                Duration::from_secs(20),
            )
            .unwrap();
            assert!(finished);
            assert_eq!((out.len(), err.len()), (MAX_ANSWER, MAX_ANSWER));
        }
    }
}

/// Draws an RGBA patch onto the canvas at (x, y), leaving the canvas where the patch is
/// see-through and clipping whatever falls outside it.
#[allow(clippy::too_many_arguments)]
fn blit(canvas: &mut [u8], cw: u32, ch: u32, src: &[u8], x: u32, y: u32, w: u32, h: u32) {
    for row in 0..h {
        let cy = y + row;
        if cy >= ch {
            break;
        }
        for col in 0..w {
            let cx = x + col;
            if cx >= cw {
                break;
            }
            let s = ((row * w + col) * 4) as usize;
            if src[s + 3] == 0 {
                continue;
            }
            let d = ((cy * cw + cx) * 4) as usize;
            canvas[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
}

/// "Restore to background": browsers clear to transparent rather than the background colour.
fn clear(canvas: &mut [u8], cw: u32, ch: u32, x: u32, y: u32, w: u32, h: u32) {
    for cy in y..(y + h).min(ch) {
        for cx in x..(x + w).min(cw) {
            let d = ((cy * cw + cx) * 4) as usize;
            canvas[d..d + 4].fill(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: [u8; 4] = [255, 0, 0, 255];
    const G: [u8; 4] = [0, 255, 0, 255];
    const B: [u8; 4] = [0, 0, 255, 255];
    const CLEAR: [u8; 4] = [0, 0, 0, 0];
    /// Palette indices 0..3: red, green, blue, and 3 for the transparent one.
    const PALETTE: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9];

    fn px(frame: &[u8], i: usize) -> [u8; 4] {
        frame[i * 4..i * 4 + 4].try_into().unwrap()
    }

    struct F {
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        pixels: Vec<u8>,
        delay: u16,
        dispose: gif::DisposalMethod,
    }

    fn gif_bytes(w: u16, h: u16, frames: &[F]) -> Vec<u8> {
        let mut out = vec![];
        {
            let mut enc = gif::Encoder::new(&mut out, w, h, &PALETTE).unwrap();
            for f in frames {
                let mut fr = gif::Frame::from_palette_pixels(f.w, f.h, f.pixels.clone(), PALETTE, Some(3));
                fr.left = f.x;
                fr.top = f.y;
                fr.delay = f.delay;
                fr.dispose = f.dispose;
                enc.write_frame(&fr).unwrap();
            }
        }
        out
    }

    fn png_bytes(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        {
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(color);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().unwrap().write_image_data(data).unwrap();
        }
        out
    }

    #[test]
    fn kinds_come_from_the_bytes() {
        assert_eq!(kind(b"\x89PNG\r\n\x1a\nrest"), Some(Kind::Png));
        assert_eq!(kind(&[0xff, 0xd8, 0xff, 0xe0]), Some(Kind::Jpeg));
        assert_eq!(kind(b"GIF89a..."), Some(Kind::Gif));
        assert_eq!(kind(b"GIF87a..."), Some(Kind::Gif));
        assert_eq!(kind(b"<html>"), None);
        assert!(decode(b"hello", &LIMITS, |_, _| {}).is_err());
    }

    #[test]
    fn png_colour_types_all_become_rgba() {
        let rgba = png_bytes(2, 1, png::ColorType::Rgba, &[1, 2, 3, 4, 5, 6, 7, 8]);
        let (p, f) = decode_all(&rgba, &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Png, 2, 1, 1));
        assert_eq!(f[0], (vec![1, 2, 3, 4, 5, 6, 7, 8], 0));
        let rgb = png_bytes(1, 1, png::ColorType::Rgb, &[10, 20, 30]);
        assert_eq!(decode_all(&rgb, &LIMITS).unwrap().1[0].0, vec![10, 20, 30, 255]);
        let gray = png_bytes(2, 1, png::ColorType::Grayscale, &[0, 200]);
        assert_eq!(decode_all(&gray, &LIMITS).unwrap().1[0].0, vec![0, 0, 0, 255, 200, 200, 200, 255]);
        let ga = png_bytes(1, 1, png::ColorType::GrayscaleAlpha, &[50, 128]);
        assert_eq!(decode_all(&ga, &LIMITS).unwrap().1[0].0, vec![50, 50, 50, 128]);
    }

    #[test]
    fn png_palette_expands() {
        let mut out = vec![];
        {
            let mut enc = png::Encoder::new(&mut out, 2, 1);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(vec![255, 0, 0, 0, 0, 255]);
            enc.set_trns(vec![255, 0]);
            enc.write_header().unwrap().write_image_data(&[0, 1]).unwrap();
        }
        let f = decode_all(&out, &LIMITS).unwrap().1;
        assert_eq!(px(&f[0].0, 0), R);
        assert_eq!(px(&f[0].0, 1)[3], 0, "the transparent entry stays see-through");
    }

    #[test]
    fn jpeg_decodes_to_rgba() {
        // 16x8: red on the left half, blue on the right (made with ImageMagick, quality 95).
        let (p, f) = decode_all(include_bytes!("testdata/red-blue.jpg"), &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Jpeg, 16, 8, 1));
        let left = px(&f[0].0, 4 * 16 + 2);
        let right = px(&f[0].0, 4 * 16 + 13);
        assert!(left[0] > 200 && left[2] < 60 && left[3] == 255, "{:?}", left);
        assert!(right[2] > 200 && right[0] < 60 && right[3] == 255, "{:?}", right);
    }

    #[test]
    fn gif_frames_composite_with_their_disposal() {
        use gif::DisposalMethod::*;
        let g = gif_bytes(
            3,
            1,
            &[
                // Red across, shown with no delay given (counts as 100 ms).
                F { x: 0, y: 0, w: 3, h: 1, pixels: vec![0, 0, 0], delay: 0, dispose: Keep },
                // Green in the middle, cleared once shown.
                F { x: 1, y: 0, w: 1, h: 1, pixels: vec![1], delay: 5, dispose: Background },
                // Blue on the right, and a see-through pixel that leaves what's under it.
                F { x: 1, y: 0, w: 2, h: 1, pixels: vec![3, 2], delay: 12, dispose: Keep },
            ],
        );
        let (p, f) = decode_all(&g, &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Gif, 3, 1, 3));
        assert_eq!(frame_count(&g, &LIMITS), Ok(3));
        assert_eq!(f.iter().map(|x| x.1).collect::<Vec<_>>(), vec![100, 50, 120]);
        assert_eq!([px(&f[0].0, 0), px(&f[0].0, 1), px(&f[0].0, 2)], [R, R, R]);
        assert_eq!([px(&f[1].0, 0), px(&f[1].0, 1), px(&f[1].0, 2)], [R, G, R]);
        assert_eq!([px(&f[2].0, 0), px(&f[2].0, 1), px(&f[2].0, 2)], [R, CLEAR, B]);
    }

    #[test]
    fn gif_restore_to_previous() {
        use gif::DisposalMethod::*;
        let g = gif_bytes(
            2,
            1,
            &[
                F { x: 0, y: 0, w: 2, h: 1, pixels: vec![0, 0], delay: 10, dispose: Keep },
                F { x: 0, y: 0, w: 1, h: 1, pixels: vec![1], delay: 10, dispose: Previous },
                F { x: 1, y: 0, w: 1, h: 1, pixels: vec![2], delay: 10, dispose: Keep },
            ],
        );
        let f = decode_all(&g, &LIMITS).unwrap().1;
        assert_eq!([px(&f[1].0, 0), px(&f[1].0, 1)], [G, R]);
        assert_eq!([px(&f[2].0, 0), px(&f[2].0, 1)], [R, B], "green went back to red");
    }

    #[test]
    fn gif_frames_outside_the_canvas_are_clipped() {
        let g = gif_bytes(
            2,
            2,
            &[F { x: 1, y: 1, w: 3, h: 3, pixels: vec![2; 9], delay: 10, dispose: gif::DisposalMethod::Keep }],
        );
        // The decoder may refuse the frame or clip it; either way, no panic and a sane canvas.
        if let Ok((_, f)) = decode_all(&g, &LIMITS) {
            assert_eq!(f[0].0.len(), 2 * 2 * 4);
            assert_eq!(px(&f[0].0, 3), B);
            assert_eq!(px(&f[0].0, 0), CLEAR);
        }
    }

    #[test]
    fn webp_stills_and_animations_decode() {
        // 2x1: red, and a see-through pixel (lossless, made with ImageMagick).
        let (p, f) = decode_all(include_bytes!("testdata/still-alpha.webp"), &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Webp, 2, 1, 1));
        assert_eq!((px(&f[0].0, 0), px(&f[0].0, 1)[3], f[0].1), (R, 0, 0));
        // 16x8, red then blue, lossy with no alpha: RGB comes out as opaque RGBA.
        let (p, f) = decode_all(include_bytes!("testdata/still-lossy.webp"), &LIMITS).unwrap();
        assert_eq!((p.width, p.height, p.frames, f[0].0.len()), (16, 8, 1, 16 * 8 * 4));
        let (left, right) = (px(&f[0].0, 4 * 16 + 2), px(&f[0].0, 4 * 16 + 13));
        assert!(left[0] > 200 && left[2] < 60 && left[3] == 255, "{:?}", left);
        assert!(right[2] > 200 && right[0] < 60 && right[3] == 255, "{:?}", right);
        // 2x1, three frames: a 1x1 red patch at the left (100 ms); green, blue (50 ms),
        // disposed to clear once shown; the red patch again, blended on (120 ms). The file
        // doesn't say it has alpha (ImageMagick made it), and it's blended in RGBA anyway.
        let anim = include_bytes!("testdata/anim.webp");
        let (p, f) = decode_all(anim, &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Webp, 2, 1, 3));
        assert_eq!(frame_count(anim, &LIMITS), Ok(3));
        assert_eq!(f.iter().map(|x| x.1).collect::<Vec<_>>(), vec![100, 50, 120]);
        assert_eq!((px(&f[0].0, 0), px(&f[0].0, 1)[3]), (R, 0));
        // (ImageMagick stored this frame lossy, so its colours are a shade off.)
        let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2);
        assert!(near(px(&f[1].0, 0), G) && near(px(&f[1].0, 1), B), "{:?}", f[1].0);
        assert!(near(px(&f[2].0, 0), R) && px(&f[2].0, 1)[3] == 0, "green and blue were cleared: {:?}", f[2].0);
        assert_eq!((webp_delay_ms(0), webp_delay_ms(19), webp_delay_ms(20)), (100, 100, 20));
        let small = Limits { max_frames: 2, ..LIMITS };
        assert!(decode(anim, &small, |_, _| {}).unwrap_err().contains("more than 2 frames"));
        let work = Limits { max_work: 5, ..LIMITS };
        assert!(decode(anim, &work, |_, _| {}).unwrap_err().contains("too long"));
    }

    const SVG: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!-- Made in an editor -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10" viewBox="0 0 2 1">
  <style>.b { fill: #0000ff }</style>
  <rect x="0" y="0" width="1" height="1" fill="red"/>
  <rect class="b" x="1" y="0" width="1" height="0.5"/>
</svg>"##;

    #[test]
    fn svgs_are_drawn_large_whatever_their_size() {
        let (p, f) = decode_all(SVG.as_bytes(), &LIMITS).unwrap();
        assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Svg, SVG_SIDE, SVG_SIDE / 2, 1));
        assert_eq!(size(SVG.as_bytes()), Ok((SVG_SIDE, SVG_SIDE / 2)));
        let at = |x: u32, y: u32| px(&f[0].0, (y * p.width + x) as usize);
        assert_eq!(at(100, 100), R);
        assert_eq!(at(900, 100), B, "the class rule in <style> applies");
        assert_eq!(at(900, 400)[3], 0, "undrawn is see-through");
        // Through the sheet: still, full colour, the picture's shape.
        let b = crate::sheet::build(SVG.as_bytes(), 200, crate::sheet::BUDGET, &LIMITS).unwrap();
        assert_eq!((b.sheet.w, b.sheet.h, b.sheet.frames()), (20, 10, 1));
    }

    #[test]
    fn svgs_are_told_apart_from_other_text() {
        for yes in [
            "<svg/>",
            "\u{feff}  \n<svg width='1'>",
            "<?xml version='1.0'?><!-- <html> --><svg>",
            "<!DOCTYPE svg [ <!ENTITY a '>'> ]>\n<svg xmlns='http://www.w3.org/2000/svg'>",
            "<svg:svg xmlns:svg='http://www.w3.org/2000/svg'>",
        ] {
            assert_eq!(kind(yes.as_bytes()), Some(Kind::Svg), "{:?}", yes);
        }
        for no in [
            "<svgfoo>",
            "<svg",
            "<html><svg>",
            "// @name x\nconst svg = '<svg>';",
            "<?xml version='1.0'?>",
            "<!-- <svg> -->",
            "",
        ] {
            assert_eq!(kind(no.as_bytes()), None, "{:?}", no);
        }
    }

    #[test]
    fn svgs_reach_no_files() {
        // A picture of a real file beside it, or anywhere, is left out, not read.
        let dir = std::env::temp_dir().join(format!("omasim-svg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = png_bytes(1, 1, png::ColorType::Rgb, &[0, 255, 0]);
        let file = dir.join("g.png");
        std::fs::write(&file, &png).unwrap();
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4">
              <image width="4" height="4" xlink:href="{}"/><image width="4" height="4" href="file://{}"/></svg>"#,
            file.display(),
            file.display()
        );
        let e = decode(svg.as_bytes(), &LIMITS, |_, _| {}).unwrap_err();
        assert!(e.contains("nothing in the SVG is drawn"), "{}", e);
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
        // An embedded picture still is drawn.
        let b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNg+M8AAAICAQB7CYF4AAAAAElFTkSuQmCC";
        let embedded = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><image width="4" height="4" href="data:image/png;base64,{}"/></svg>"#,
            b64
        );
        let f = decode_all(embedded.as_bytes(), &LIMITS).unwrap().1;
        assert_eq!(px(&f[0].0, 512 * 1024 + 512), G);
        // Huge, empty or broken ones are errors.
        let huge = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1e30 1e30" width="1e30" height="1"><rect width="1e30" height="1e30"/></svg>"#;
        let _ = decode(huge.as_bytes(), &LIMITS, |_, _| {});
        assert!(decode(b"<svg xmlns='http://www.w3.org/2000/svg' width='0' height='0'/>", &LIMITS, |_, _| {}).is_err());
        assert!(decode(b"<svg xmlns='http://www.w3.org/2000/svg'><rect", &LIMITS, |_, _| {}).is_err());
        let mut big = b"<svg>".to_vec();
        big.resize(SVG_MAX_BYTES + 1, b' ');
        assert!(decode(&big, &LIMITS, |_, _| {}).unwrap_err().contains("MB"));
    }

    #[test]
    fn more_picture_formats_decode() {
        // 2x1: red, then see-through (ImageMagick made each from one PNG); the PPM is a
        // 16-bit blue pair with no alpha.
        let cases: [(&[u8], Kind, bool); 7] = [
            (include_bytes!("testdata/rc.bmp"), Kind::Bmp, true),
            (include_bytes!("testdata/rc.ico"), Kind::Ico, true),
            (include_bytes!("testdata/rc.tga"), Kind::Tga, true),
            (include_bytes!("testdata/rc.tiff"), Kind::Tiff, true),
            (include_bytes!("testdata/rc.qoi"), Kind::Qoi, true),
            (include_bytes!("testdata/rc.pam"), Kind::Pnm, true),
            (include_bytes!("testdata/rc.ppm"), Kind::Pnm, false),
        ];
        for (bytes, k, clear) in cases {
            assert_eq!(kind(bytes), Some(k), "{:?}", k);
            assert_eq!(size(bytes), Ok((2, 1)), "{:?}", k);
            let (p, f) = decode_all(bytes, &LIMITS).unwrap_or_else(|e| panic!("{:?}: {}", k, e));
            assert_eq!((p.kind, p.width, p.height, p.frames), (k, 2, 1, 1));
            if clear {
                assert_eq!(px(&f[0].0, 0), R, "{:?}", k);
                assert_eq!(px(&f[0].0, 1)[3], 0, "{:?} keeps its see-through pixel", k);
            } else {
                assert_eq!([px(&f[0].0, 0), px(&f[0].0, 1)], [B, B]);
            }
            // Cut short or scrambled, they're errors, not crashes.
            for cut in [3, bytes.len() / 2] {
                let _ = decode(&bytes[..cut], &LIMITS, |_, _| {});
            }
        }
        // Formation code and other text is none of them.
        for t in ["// @name x\ntarget.set(i, 0, 0);", "P1x", "BMx", "\0\0\x01\0\0\0"] {
            assert_eq!(kind(t.as_bytes()), None, "{:?}", t);
        }
        // HEIC and AVIF share MP4's box but aren't videos.
        assert_eq!(kind(b"\0\0\0\x18ftypheic\0\0\0\0"), None);
        assert_eq!(kind(b"\0\0\0\x18ftypavif\0\0\0\0"), None);
    }

    /// Every file in `testdata/corpus` (or `$OMASIM_CORPUS`, a bigger set) that has a
    /// `.tol` beside it (the most any channel may differ), against ImageMagick's or
    /// libtiff's own decoding of it (`.rgba` or `.rgba.gz`, and `.dim`). Colours of pixels
    /// both see as fully see-through don't count.
    #[test]
    fn corpus_matches_imagemagick() {
        let dir = std::env::var_os("OMASIM_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata/corpus"));
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "tol")).collect();
        names.sort();
        let mut bad = vec![];
        for tol_file in &names {
            let file = tol_file.with_extension("");
            let name = file.file_name().unwrap().to_string_lossy().into_owned();
            let tol: u8 = std::fs::read_to_string(tol_file).unwrap().trim().parse().unwrap();
            let want = std::fs::read(format!("{}.rgba", file.display())).unwrap_or_else(|_| {
                let gz = std::fs::read(format!("{}.rgba.gz", file.display())).unwrap();
                let mut out = vec![];
                std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut out).unwrap();
                out
            });
            let dim = std::fs::read_to_string(format!("{}.dim", file.display())).unwrap();
            let mut it = dim.split_whitespace().map(|v| v.parse::<u32>().unwrap());
            let (w, h) = (it.next().unwrap(), it.next().unwrap());
            let bytes = std::fs::read(&file).unwrap();
            let got = match decode_all(&bytes, &LIMITS) {
                Ok((p, f)) if (p.width, p.height) == (w, h) => f.into_iter().next().unwrap().0,
                Ok((p, _)) => {
                    bad.push(format!("{}: {}x{} rather than {}x{}", name, p.width, p.height, w, h));
                    continue;
                }
                Err(e) => {
                    bad.push(format!("{}: {}", name, e));
                    continue;
                }
            };
            if size(&bytes) != Ok((w, h)) {
                bad.push(format!("{}: size() says {:?}", name, size(&bytes)));
            }
            let (mut worst, mut at) = (0u8, 0);
            for i in 0..(w * h) as usize {
                let (g, e) = (&got[i * 4..i * 4 + 4], &want[i * 4..i * 4 + 4]);
                let d = if g[3] == 0 && e[3] == 0 { 0 } else { (0..4).map(|k| g[k].abs_diff(e[k])).max().unwrap() };
                if d > worst {
                    (worst, at) = (d, i);
                }
            }
            if worst > tol {
                let i = at * 4;
                bad.push(format!("{}: off by {} at ({}, {}): {:?} vs {:?}", name, worst, at as u32 % w, at as u32 / w, &got[i..i + 4], &want[i..i + 4]));
            }
        }
        assert!(bad.is_empty(), "{} of {} differ:\n{}", bad.len(), names.len(), bad.join("\n"));
    }

    /// Damaged copies of the corpus (cut short, bytes changed) through Omasim's own
    /// readers, without the safety net: none may panic. Set OMASIM_FUZZ to a number of
    /// rounds.
    #[test]
    fn readers_survive_damage() {
        let (Some(dir), Some(rounds)) = (std::env::var_os("OMASIM_CORPUS"), std::env::var("OMASIM_FUZZ").ok().and_then(|r| r.parse::<u64>().ok())) else { return };
        let small = Limits { max_side: 4096, max_pixels: 4_000_000, ..LIMITS };
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "tol")).map(|p| p.with_extension("")).collect();
        let mut seed = std::env::var("OMASIM_SEED").ok().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0x9e3779b97f4a7c15) | 1;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for f in &files {
            let orig = std::fs::read(f).unwrap();
            let Some(k) = kind(&orig) else { continue };
            let read = |b: &[u8]| {
                let _ = match k {
                    Kind::Bmp => crate::raster::bmp(b, &small).map(|_| ()),
                    Kind::Ico => crate::raster::ico(b, &small).map(|_| ()),
                    Kind::Tga => crate::raster::tga(b, &small).map(|_| ()),
                    Kind::Qoi => crate::raster::qoi(b, &small).map(|_| ()),
                    Kind::Pnm => crate::raster::pnm(b, &small).map(|_| ()),
                    Kind::Tiff => crate::tiff::decode(b, &small).map(|_| ()),
                    _ => Ok(()),
                };
            };
            for round in 0..rounds {
                let mut b = orig.clone();
                if round % 3 == 0 {
                    b.truncate(rand() as usize % b.len().max(1));
                } else {
                    for _ in 0..1 + rand() % 8 {
                        let i = rand() as usize % b.len();
                        b[i] = if rand() % 2 == 0 { rand() as u8 } else { [0, 0xff, 0x7f, 0x80][rand() as usize % 4] };
                    }
                }
                let r = std::panic::catch_unwind(|| read(&b));
                if r.is_err() {
                    let out = format!("{}/crash-{}-{}", std::env::temp_dir().display(), f.file_name().unwrap().to_string_lossy(), round);
                    std::fs::write(&out, &b).unwrap();
                    panic!("{} round {} panicked; saved as {}", f.display(), round, out);
                }
            }
        }
    }

    #[test]
    fn animated_pngs_play() {
        // 2x1: red, green, blue at 5 frames a second (ffmpeg made it).
        let a = include_bytes!("testdata/anim.apng");
        assert_eq!(frame_count(a, &LIMITS), Ok(3));
        let (p, f) = decode_all(a, &LIMITS).unwrap();
        assert_eq!((p.kind, p.frames), (Kind::Png, 3));
        assert_eq!(f.iter().map(|x| x.1).collect::<Vec<_>>(), vec![200, 200, 200]);
        // ImageMagick, which made it, shifts the colours a level or two.
        for (got, want) in [px(&f[0].0, 1), px(&f[1].0, 1), px(&f[2].0, 1)].iter().zip([R, G, B]) {
            assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3), "{:?} vs {:?}", got, want);
        }
        let short = Limits { max_frames: 2, ..LIMITS };
        assert!(decode(a, &short, |_, _| {}).unwrap_err().contains("more than 2 frames"));
        assert_eq!(over([255, 0, 0, 128], [0, 0, 255, 255]), [128, 0, 127, 255]);
        assert_eq!(over([9, 9, 9, 0], B), B);
    }

    #[test]
    fn svg_text_is_counted_as_the_parser_sees_it() {
        let svg = |inner: &str| format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100\" height=\"100\">{}</svg>", inner);
        // A logo: short text, then a long style sheet and titled paths, isn't text.
        let style = format!("<style>{}</style>", ".a{fill:#123456;stroke:none}".repeat(1000));
        let titles = "<path d=\"M0 0h1v1z\"><title>A described path</title></path>".repeat(400);
        assert_eq!(svg_text_len(svg(&format!("<text>ACME</text>{}{}", style, titles)).as_bytes()), 4);
        // Text hidden in CDATA or entities counts.
        let w = "W".repeat(20_000);
        assert_eq!(svg_text_len(svg(&format!("<text><![CDATA[{}]]></text>", w)).as_bytes()), 20_000);
        let ent = format!("<!DOCTYPE svg [<!ENTITY w \"{}\">]>{}", "W".repeat(1000), svg(&format!("<text>{}</text>", "&w;".repeat(20))));
        assert_eq!(svg_text_len(ent.as_bytes()), 20_000);
        // Each <use> can lay it out again.
        let used = svg(&format!("<defs><text id=\"t\">{}</text></defs>{}", "W".repeat(100), "<use href=\"#t\"/>".repeat(200)));
        assert!(svg_text_len(used.as_bytes()) > SVG_TEXT_MAX);
        assert!(decode_all(used.as_bytes(), &LIMITS).unwrap_err().contains("characters of text"));
    }

    #[test]
    fn videos_decode_through_ffmpeg() {
        // 32x16: half a second red then half blue, 10 frames a second (ffmpeg made both).
        if video::version().is_err() {
            return;
        }
        for v in [&include_bytes!("testdata/clip.mp4")[..], &include_bytes!("testdata/clip.webm")[..]] {
            assert_eq!(kind(v), Some(Kind::Video));
            assert_eq!(size(v), Ok((32, 16)));
            assert_eq!(frame_count(v, &LIMITS), Ok(10));
            let (p, f) = decode_all(v, &LIMITS).unwrap();
            assert_eq!((p.kind, p.width, p.height, p.frames), (Kind::Video, 32, 16, 10));
            assert!(f.iter().all(|x| x.1 == 100));
            let (first, last) = (px(&f[0].0, 8 * 32 + 16), px(&f[9].0, 8 * 32 + 16));
            assert!(first[0] > 200 && first[2] < 60, "{:?}", first);
            assert!(last[2] > 200 && last[0] < 60, "{:?}", last);
            // The same limits as a GIF's, and --force's past them.
            let short = Limits { max_frames: 4, ..LIMITS };
            assert!(decode(v, &short, |_, _| {}).unwrap_err().contains("more than 4 frames"));
            let forced = Limits { max_frames: 40, ..short };
            assert_eq!(decode_all(v, &forced).unwrap().0.frames, 10);
        }
        assert!(decode(b"\0\0\0\x18ftypisom\0\0\0\0junk", &LIMITS, |_, _| {}).unwrap_err().contains("video"));
        // A video cut off partway (12 of its 50 frames there) is refused, not imported short.
        let cut = include_bytes!("testdata/cut.webm");
        assert!(decode_all(cut, &LIMITS).unwrap_err().contains("stopped after 12 of its 50 frames"));
        // Sound that outlasts the picture doesn't make a whole video look cut off.
        assert_eq!(decode_all(include_bytes!("testdata/long-audio.webm"), &LIMITS).unwrap().0.frames, 20);
        // Never a guessed container: a playlist or concat list is refused before ffmpeg
        // runs, whatever ffmpeg's own checks would make of it.
        assert_eq!(video::demuxer(include_bytes!("testdata/clip.webm")), Some("matroska"));
        assert_eq!(video::demuxer(include_bytes!("testdata/clip.mp4")), Some("mov"));
        for text in [&b"#EXTM3U\n#EXTINF:1,\nclip.mp4\n"[..], b"ffconcat version 1.0\nfile 'clip.mp4'\n"] {
            assert_eq!(video::demuxer(text), None);
            assert!(video::probe(text, &LIMITS).is_err());
        }
    }

    #[test]
    fn limits_are_kept() {
        let small = Limits { max_side: 4, max_pixels: 12, max_frames: 2, max_work: 1_000 };
        let wide = png_bytes(5, 1, png::ColorType::Rgb, &[0; 15]);
        assert!(decode(&wide, &small, |_, _| {}).unwrap_err().contains("pixels a side"));
        let big = png_bytes(4, 4, png::ColorType::Rgb, &[0; 48]);
        assert!(decode(&big, &small, |_, _| {}).unwrap_err().contains("megapixels"));
        let f = |d| F { x: 0, y: 0, w: 1, h: 1, pixels: vec![0], delay: d, dispose: gif::DisposalMethod::Keep };
        let long = gif_bytes(1, 1, &[f(1), f(1), f(1)]);
        assert!(decode(&long, &small, |_, _| {}).unwrap_err().contains("more than 2 frames"));
        let work = Limits { max_work: 2, max_frames: 100, ..small };
        assert!(decode(&long, &work, |_, _| {}).unwrap_err().contains("too long"));
    }

    #[test]
    fn svg_filters_and_pictures_with_no_bound_are_refused() {
        let svg = |inner: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">{}<rect width="50" height="50" fill="red"/></svg>"#, inner);
        let filtered = |f: &str| svg(&format!(r#"<filter id="f">{}</filter><rect width="100" height="100" fill="blue" filter="url(#f)"/>"#, f));
        // Each of these is a few hundred bytes that would take resvg minutes or forever.
        let convolve = format!(r#"<feConvolveMatrix order="100" kernelMatrix="{}"/>"#, "1 ".repeat(100 * 100));
        for (f, why) in [
            (r#"<feMorphology operator="dilate" radius="100000"/>"#, "too big"),
            (r#"<feTurbulence baseFrequency="0.05" numOctaves="100000000"/>"#, "octaves"),
            (convolve.as_str(), "too big"),
        ] {
            let t = std::time::Instant::now();
            let r = decode(filtered(f).as_bytes(), &LIMITS, |_, _| {});
            assert!(r.as_ref().is_err_and(|e| e.contains(why)), "{}: {:?}", &f[..40], r.map(|p| p.width));
            assert!(t.elapsed().as_secs() < 2);
        }
        // Ordinary amounts of the same filters still draw; and under a transform that
        // blows a small radius up, the radius is judged at the size it's drawn.
        for f in [r#"<feMorphology operator="dilate" radius="2"/>"#, r#"<feTurbulence baseFrequency="0.05" numOctaves="4"/>"#, r#"<feGaussianBlur stdDeviation="3"/>"#] {
            decode(filtered(f).as_bytes(), &LIMITS, |_, _| {}).unwrap();
        }
        let blown = svg(r#"<filter id="f"><feMorphology radius="1"/></filter><g transform="scale(500)"><rect width="1" height="1" filter="url(#f)"/></g>"#);
        assert!(decode(blown.as_bytes(), &LIMITS, |_, _| {}).unwrap_err().contains("too big"));
        // An embedded picture claiming 30000 pixels square (gigabytes decoded) is left
        // out before resvg decodes it; a small one stays.
        fn count(g: &resvg::usvg::Group) -> usize {
            g.children().iter().map(|n| match n {
                resvg::usvg::Node::Image(_) => 1,
                resvg::usvg::Node::Group(c) => count(c),
                _ => 0,
            }).sum()
        }
        let images = |b: &[u8]| count(svg_tree(b).unwrap().0.root());
        let embed = |w: u32, h: u32| {
            // A real 4x4 PNG, its header then claiming w x h (with a matching checksum).
            let mut png = png_bytes(4, 4, png::ColorType::Rgb, &[0; 48]);
            png[16..20].copy_from_slice(&w.to_be_bytes());
            png[20..24].copy_from_slice(&h.to_be_bytes());
            let mut crc = flate2::Crc::new();
            crc.update(&png[12..29]);
            png[29..33].copy_from_slice(&crc.sum().to_be_bytes());
            let b64 = |b: &[u8]| {
                const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
                b.chunks(3).flat_map(|c| {
                    let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
                    (0..4).map(move |k| if k <= c.len() { A[(n >> (18 - 6 * k)) as usize & 63] as char } else { '=' })
                }).collect::<String>()
            };
            svg(&format!(r#"<image width="10" height="10" href="data:image/png;base64,{}"/>"#, b64(&png)))
        };
        assert_eq!(images(embed(30000, 30000).as_bytes()), 0);
        assert_eq!(images(embed(4, 4).as_bytes()), 1);
    }

    #[test]
    fn broken_files_are_errors() {
        let g = gif_bytes(
            2,
            2,
            &[F { x: 0, y: 0, w: 2, h: 2, pixels: vec![0, 1, 2, 0], delay: 10, dispose: gif::DisposalMethod::Keep }],
        );
        let p = png_bytes(2, 2, png::ColorType::Rgb, &[7; 12]);
        let j = include_bytes!("testdata/red-blue.jpg").to_vec();
        for bytes in [g, p, j] {
            for cut in [8, bytes.len() / 2, bytes.len() - 3] {
                // A truncated file must not panic. (A JPEG cut near its end can still decode.)
                let _ = decode(&bytes[..cut], &LIMITS, |_, _| {});
            }
            let mut junk = bytes.clone();
            for b in junk.iter_mut().skip(12) {
                *b = b.wrapping_mul(31).wrapping_add(7);
            }
            let _ = decode(&junk, &LIMITS, |_, _| {});
        }
        assert!(decode(b"GIF89a", &LIMITS, |_, _| {}).is_err());
    }
}

