//! Full-resolution RAW development (Sony ARW, DNG, ... through `rawler`), for zooming
//! and cropping past the small JPEG preview some cameras embed (Sony: 1616 px).
//!
//! A plain development looks flat next to the camera's own JPEG (no picture style /
//! tone curve). The camera's preview is the reference for how the photo should look,
//! so each colour channel is tone-mapped to match the preview's histogram.

use image::RgbaImage;
use rawler::imgop::develop::RawDevelop;
use std::path::Path;

/// Previews at least this big are good enough; smaller ones are worth a full develop.
pub const PREVIEW_ENOUGH: u32 = 3000;

/// Decode and develop the RAW sensor data to 8-bit RGBA (orientation not applied).
pub fn develop(path: &Path) -> Option<RgbaImage> {
    let raw = rawler::decode_file(path).ok()?;
    let dev = RawDevelop::default().develop_intermediate(&raw).ok()?;
    Some(dev.to_dynamic_image()?.to_rgba8())
}

fn cdf(img: &RgbaImage, ch: usize, step: usize) -> [f64; 256] {
    let mut h = [0u64; 256];
    for p in img.as_raw().chunks_exact(4).step_by(step) {
        h[p[ch] as usize] += 1;
    }
    let total: u64 = h.iter().sum::<u64>().max(1);
    let mut out = [0f64; 256];
    let mut acc = 0u64;
    for (i, v) in h.iter().enumerate() {
        acc += v;
        out[i] = acc as f64 / total as f64;
    }
    out
}

/// Per-channel histogram matching of `img` to `reference` (lookup tables, in place).
pub fn match_look(img: &mut RgbaImage, reference: &RgbaImage) {
    // sample big images sparsely: a few million pixels are plenty for a histogram
    let step = ((img.width() as usize * img.height() as usize) / 2_000_000).max(1);
    let mut luts = [[0u8; 256]; 3];
    for ch in 0..3 {
        let src = cdf(img, ch, step);
        let dst = cdf(reference, ch, 1);
        let mut j = 0usize;
        for i in 0..256 {
            while j < 255 && dst[j] < src[i] {
                j += 1;
            }
            luts[ch][i] = j as u8;
        }
    }
    for p in img.chunks_exact_mut(4) {
        p[0] = luts[0][p[0] as usize];
        p[1] = luts[1][p[1] as usize];
        p[2] = luts[2][p[2] as usize];
    }
}
