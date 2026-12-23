//! Thumbnails for the web UI.
//!
//! Built on fiv-core (shared with fiv and the Explorer thumbnail provider):
//! RAW files use their embedded JPEG preview, every JPEG is decoded straight to
//! the requested size by WIC (no full-size decode), EXIF orientation is applied.
//! The `image` crate is only a fallback for files WIC cannot read.

use fiv_core::{raw, wic};
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage};
use md5::{Digest, Md5};
use std::fs::File;
use std::io::{BufReader, Cursor, Seek};
use std::path::{Path, PathBuf};

const RAW_EXT: &[&str] = &[".arw", ".raf", ".dng", ".cr2", ".nef", ".orf", ".rw2"];
const IMG_EXT: &[&str] = &[".jpg", ".jpeg", ".png", ".webp", ".bmp", ".gif", ".tif", ".tiff", ".heic"];

/// Full decode with the `image` crate (fallback), orientation applied, then scaled.
fn fallback<R: std::io::BufRead + Seek>(reader: ImageReader<R>, s: u32) -> Option<RgbaImage> {
    let mut dec = reader.with_guessed_format().ok()?.into_decoder().ok()?;
    let orientation = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec).ok()?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Some(img.thumbnail(s, s).to_rgba8())
}

/// Thumbnail pixels of at most `s` x `s` (full aspect ratio, never cropped).
pub fn render(path: &str, ext: &str, s: u32) -> Option<RgbaImage> {
    let p = Path::new(path);
    if RAW_EXT.contains(&ext) {
        let bytes = raw::raw_preview_bytes(p).or_else(|| raw::scan_for_jpeg(p))?;
        // Fuji keeps the orientation in the preview's EXIF; TIFF-based RAWs in the file header
        let o = if ext == ".raf" { wic::jpeg_orientation(&bytes) } else { wic::file_orientation(p).or_else(|| wic::jpeg_orientation(&bytes)) };
        match wic::decode_bytes(&bytes, s) {
            Some(img) => Some(wic::orient(img, o)),
            None => fallback(ImageReader::new(Cursor::new(bytes)), s),
        }
    } else if IMG_EXT.contains(&ext) {
        match wic::decode_file(p, s) {
            Some(img) => Some(wic::orient(img, wic::file_orientation(p))),
            None => fallback(ImageReader::new(BufReader::new(File::open(p).ok()?)), s),
        }
    } else {
        None
    }
}

/// Path of a cached JPEG thumbnail of at most `s` px, creating it if needed.
/// Cache keys match the Python version, so existing thumbnails are reused.
pub fn thumb(thumbs: &Path, path: &str, ext: &str, mtime: i64, size: i64, s: u32) -> Option<PathBuf> {
    let key = hex::encode(Md5::digest(format!("{path}|{mtime}|{size}|{s}").as_bytes()));
    let out = thumbs.join(format!("{key}.jpg"));
    if out.exists() {
        return Some(out);
    }
    let rgb = DynamicImage::ImageRgba8(render(path, ext, s)?).to_rgb8();
    // unique temp name: two requests for the same thumbnail may run at once
    let tmp = thumbs.join(format!("{key}.{:?}.tmp", std::thread::current().id()).replace(['(', ')'], ""));
    {
        let w = std::io::BufWriter::new(File::create(&tmp).ok()?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(w, 82).encode_image(&rgb).ok()?;
    }
    std::fs::rename(&tmp, &out).ok()?;
    Some(out)
}
