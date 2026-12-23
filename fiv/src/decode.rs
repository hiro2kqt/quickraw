//! Turning a file into pixels for the viewer, at a requested maximum size.

use crate::thumbs::{self, ext_of, RAW_EXT};
use eframe::egui::ColorImage;
use fiv_core::{raw, wic};
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::path::Path;

pub struct Decoded {
    pub img: ColorImage,
    /// size of the best source this file has (after EXIF rotation): what 100% zoom means
    pub full: (u32, u32),
    /// what the pixels come from, shown in the info bar
    pub kind: &'static str,
}

fn color(img: image::RgbaImage) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

fn finish(img: image::RgbaImage, src: (u32, u32), o: Option<u16>, kind: &'static str) -> Decoded {
    let full = if matches!(o, Some(5..=8)) { (src.1, src.0) } else { src };
    Decoded { img: color(wic::orient(img, o)), full, kind }
}

/// Decode `path` to fit in max x max (full size when max is u32::MAX).
pub fn decode(path: &Path, max: u32) -> Option<Decoded> {
    let ext = ext_of(path);
    if RAW_EXT.contains(&ext.as_str()) {
        // RAW: the camera's embedded JPEG preview (Fuji: near full size, Sony: 1616 px)
        let bytes = raw::raw_preview_bytes(path).or_else(|| raw::scan_for_jpeg(path))?;
        let o = if ext == "raf" { wic::jpeg_orientation(&bytes) } else { wic::file_orientation(path).or_else(|| wic::jpeg_orientation(&bytes)) };
        let (img, src) = wic::decode_bytes_sized(&bytes, max)?;
        return Some(finish(img, src, o, "RAW preview"));
    }
    if let Some((img, src)) = wic::decode_file_sized(path, max) {
        return Some(finish(img, src, wic::file_orientation(path), ""));
    }
    // files WIC cannot read: the image crate, full decode
    let mut dec = ImageReader::open(path).ok()?.with_guessed_format().ok()?.into_decoder().ok()?;
    let o = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec).ok()?;
    if let Some(o) = o {
        img.apply_orientation(o);
    }
    let full = (img.width(), img.height());
    let img = if full.0.max(full.1) > max { img.thumbnail(max, max) } else { img };
    Some(Decoded { img: color(img.to_rgba8()), full, kind: "" })
}

/// One line of camera settings: "ILCE-7M3 · FE 24-70mm · 1/250 s · f/4 · ISO 400 · 35 mm · 2026-03-31 14:22".
pub fn exif_summary(path: &Path) -> Option<String> {
    use exif::{In, Reader, Tag};
    let ex = if ext_of(path) == "raf" {
        // Fuji keeps EXIF inside the embedded preview
        Reader::new().read_from_container(&mut std::io::Cursor::new(raw::raw_preview_bytes(path)?)).ok()?
    } else {
        Reader::new().read_from_container(&mut std::io::BufReader::new(std::fs::File::open(path).ok()?)).ok()?
    };
    let get = |t: Tag| {
        ex.get_field(t, In::PRIMARY)
            .map(|f| f.display_value().with_unit(&ex).to_string().trim_matches('"').trim().to_string())
            // cameras leave some fields as lists of empty strings or 0/0 values: skip those
            .filter(|s| !s.chars().all(|c| matches!(c, '"' | ',' | ' ')) && !s.contains("NaN") && !s.contains("inf"))
    };
    let mut parts = vec![];
    let make = get(Tag::Make).unwrap_or_default();
    if let Some(m) = get(Tag::Model) {
        let m = m.trim_start_matches(&make).trim().to_string();
        parts.push(if m.is_empty() { make.clone() } else { m });
    }
    for (t, prefix) in [(Tag::LensModel, ""), (Tag::ExposureTime, ""), (Tag::FNumber, ""), (Tag::PhotographicSensitivity, "ISO "), (Tag::FocalLength, "")] {
        if let Some(v) = get(t) {
            parts.push(format!("{prefix}{v}"));
        }
    }
    if let Some(d) = get(Tag::DateTimeOriginal) {
        parts.push(d.chars().take(16).collect());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// Is the camera's preview too small to zoom into (Sony ARW: 1616 px)? Then a full RAW
/// develop is worth it.
pub fn needs_full_raw(path: &Path, preview_dims: Option<(u32, u32)>) -> bool {
    RAW_EXT.contains(&ext_of(path).as_str()) && preview_dims.is_some_and(|(w, h)| w.max(h) < crate::rawdev::PREVIEW_ENOUGH)
}

/// Full-resolution RAW development, made to look like the camera's own JPEG.
pub fn decode_raw_full(path: &Path) -> Option<Decoded> {
    let mut img = crate::rawdev::develop(path)?;
    let bytes = raw::raw_preview_bytes(path)?;
    if let Some(reference) = wic::decode_bytes(&bytes, 1024) {
        crate::rawdev::match_look(&mut img, &reference);
    }
    let o = if ext_of(path) == "raf" { wic::jpeg_orientation(&bytes) } else { wic::file_orientation(path).or_else(|| wic::jpeg_orientation(&bytes)) };
    let src = (img.width(), img.height());
    Some(finish(img, src, o, "RAW full"))
}

/// The best full-size pixels for saving edits: a full RAW develop when the preview is small.
pub fn decode_best(path: &Path) -> Option<Decoded> {
    let d = decode(path, u32::MAX)?;
    if needs_full_raw(path, Some(d.full)) {
        if let Some(full) = decode_raw_full(path) {
            return Some(full);
        }
    }
    Some(d)
}

/// Something to show instantly: Windows' cached thumbnail, else the EXIF thumbnail.
pub fn quick(path: &Path) -> Option<ColorImage> {
    // Sony JPEGs carry a sharp 1616 px preview (MPF): almost as good as the real thing, 20x cheaper
    if matches!(ext_of(path).as_str(), "jpg" | "jpeg") {
        if let Some(bytes) = raw::mpf_preview(path) {
            if let Some(img) = wic::decode_bytes(&bytes, 2048) {
                return Some(color(wic::orient(img, wic::file_orientation(path))));
            }
        }
    }
    // the biggest of what already exists (Windows may only have a 96 px one cached)
    let side = |i: &ColorImage| i.size[0].max(i.size[1]);
    let cached = thumbs::cache_thumb(path, 1024).or_else(|| thumbs::cache_thumb(path, 256));
    match cached {
        Some(c) if side(&c) >= 256 => Some(c),
        other => match (other, thumbs::exif_thumb(path)) {
            (Some(c), Some(e)) => Some(if side(&e) > side(&c) { e } else { c }),
            (c, e) => c.or(e),
        },
    }
}
