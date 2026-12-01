//! Any bytes through the picture readers (Omasim's own, and the crates it uses for GIF,
//! JPEG, PNG, WebP and SVG), with small limits so a run spends its time on parsing
//! rather than on big canvases. A panic, a hang or a huge allocation is a bug.
#![no_main]
#![allow(dead_code, unused_imports)]

#[path = "../../src/paths.rs"]
mod paths;
#[path = "../../src/picture.rs"]
mod picture;
#[path = "../../src/raster.rs"]
mod raster;
#[path = "../../src/sheet.rs"]
mod sheet;
#[path = "../../src/tiff.rs"]
mod tiff;

use libfuzzer_sys::fuzz_target;

const SMALL: picture::Limits = picture::Limits { max_side: 2048, max_pixels: 1_000_000, max_frames: 64, max_work: 20_000_000 };

fuzz_target!(|data: &[u8]| {
    // Videos go to ffmpeg, which isn't what's being tested here.
    if picture::kind(data) == Some(picture::Kind::Video) {
        return;
    }
    let _ = picture::size(data);
    let _ = picture::frame_count(data, &SMALL);
    let _ = picture::decode(data, &SMALL, |_, _| {});
    let _ = sheet::read(data);
});
