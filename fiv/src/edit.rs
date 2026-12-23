//! Saving edits: rotation and crop.
//!
//! Rotation of a JPEG is lossless and instant: only the EXIF orientation tag changes,
//! exactly like Windows Photos does. PNG/TIFF/BMP/WebP are rewritten losslessly.
//! RAW files are never modified. Crop always writes a NEW file next to the original.

use crate::decode;
use crate::thumbs::{ext_of, RAW_EXT};
use image::{DynamicImage, RgbaImage};
use std::path::{Path, PathBuf};

/// EXIF orientation <-> (quarter turns clockwise, mirrored first).
const TABLE: [(u16, u8, bool); 8] =
    [(1, 0, false), (6, 1, false), (3, 2, false), (8, 3, false), (2, 0, true), (7, 1, true), (4, 2, true), (5, 3, true)];

fn rotated_orientation(o: u16, clockwise: bool) -> u16 {
    let (_, k, m) = TABLE.iter().copied().find(|t| t.0 == o).unwrap_or((1, 0, false));
    let k = if clockwise { (k + 1) % 4 } else { (k + 3) % 4 };
    TABLE.iter().find(|t| t.1 == k && t.2 == m).map(|t| t.0).unwrap_or(1)
}

/// Can this file's rotation be saved?
pub fn can_save_rotation(path: &Path) -> bool {
    matches!(ext_of(path).as_str(), "jpg" | "jpeg" | "jfif" | "png" | "bmp" | "tif" | "tiff" | "webp")
}

/// Write `data` next to `path` and swap it in, so a failure never leaves a half-written photo.
fn replace(path: &Path, data: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("fiv-tmp");
    std::fs::write(&tmp, data).map_err(|e| format!("cannot write: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot replace the file: {e}")
    })
}

/// Rotate a photo 90 degrees and save it. Returns a short message for the user.
pub fn rotate_file(path: &Path, clockwise: bool) -> Result<String, String> {
    match ext_of(path).as_str() {
        "jpg" | "jpeg" | "jfif" => rotate_jpeg(path, clockwise),
        "png" | "bmp" | "tif" | "tiff" | "webp" => {
            let img = image::open(path).map_err(|e| format!("cannot read: {e}"))?;
            let img = if clockwise { img.rotate90() } else { img.rotate270() };
            let tmp = path.with_extension(format!("fiv-tmp.{}", ext_of(path)));
            img.save(&tmp).map_err(|e| format!("cannot save: {e}"))?;
            std::fs::rename(&tmp, path).map_err(|e| format!("cannot replace the file: {e}"))?;
            Ok("Rotated and saved".into())
        }
        _ => Err("this file type cannot be rotated in place".into()),
    }
}

/// Find the EXIF TIFF block in a JPEG: (offset of the TIFF header, its length).
fn exif_block(j: &[u8]) -> Option<(usize, usize)> {
    let mut i = 2;
    while i + 4 <= j.len() && j[i] == 0xFF {
        let marker = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        if marker == 0xE1 && j.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            return Some((i + 10, len.saturating_sub(8)));
        }
        if marker == 0xDA {
            break;
        }
        i += 2 + len;
    }
    None
}

fn rotate_jpeg(path: &Path, clockwise: bool) -> Result<String, String> {
    let mut j = std::fs::read(path).map_err(|e| format!("cannot read: {e}"))?;
    if !j.starts_with(&[0xFF, 0xD8]) {
        return Err("not a JPEG file".into());
    }
    if let Some((t, tlen)) = exif_block(&j) {
        let le = match j.get(t..t + 2) {
            Some(b"II") => true,
            Some(b"MM") => false,
            _ => return Err("unreadable EXIF block".into()),
        };
        let r16 = |b: &[u8], o: usize| -> Option<u16> {
            let s = b.get(o..o + 2)?;
            Some(if le { u16::from_le_bytes([s[0], s[1]]) } else { u16::from_be_bytes([s[0], s[1]]) })
        };
        let r32 = |b: &[u8], o: usize| -> Option<u32> {
            let s = b.get(o..o + 4)?;
            Some(if le { u32::from_le_bytes([s[0], s[1], s[2], s[3]]) } else { u32::from_be_bytes([s[0], s[1], s[2], s[3]]) })
        };
        let ifd = t + r32(&j, t + 4).ok_or("bad EXIF")? as usize;
        let n = r16(&j, ifd).ok_or("bad EXIF")? as usize;
        for k in 0..n.min(500) {
            let e = ifd + 2 + k * 12;
            if e + 12 > t + tlen {
                break;
            }
            if r16(&j, e) == Some(0x112) {
                // lossless: patch the orientation value in place
                let new = rotated_orientation(r16(&j, e + 8).unwrap_or(1), clockwise);
                let b = if le { new.to_le_bytes() } else { new.to_be_bytes() };
                j[e + 8..e + 10].copy_from_slice(&b);
                replace(path, &j)?;
                return Ok("Rotated (lossless, saved)".into());
            }
        }
        // EXIF without an orientation tag (rare): re-encode at high quality
        return reencode_rotated(path, clockwise);
    }
    // no EXIF at all: add a minimal EXIF block that only holds the orientation (still lossless)
    let o = rotated_orientation(1, clockwise);
    let mut tiff = b"II*\0".to_vec();
    tiff.extend(8u32.to_le_bytes());
    tiff.extend(1u16.to_le_bytes());
    tiff.extend(0x112u16.to_le_bytes());
    tiff.extend(3u16.to_le_bytes());
    tiff.extend(1u32.to_le_bytes());
    tiff.extend(o.to_le_bytes());
    tiff.extend([0, 0]);
    tiff.extend(0u32.to_le_bytes());
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
    app1.extend(b"Exif\0\0");
    app1.extend(tiff);
    let mut out = j[..2].to_vec();
    out.extend(app1);
    out.extend(&j[2..]);
    replace(path, &out)?;
    Ok("Rotated (lossless, saved)".into())
}

fn reencode_rotated(path: &Path, clockwise: bool) -> Result<String, String> {
    let d = decode::decode(path, u32::MAX).ok_or("cannot decode")?;
    let img = DynamicImage::ImageRgba8(to_image(&d.img));
    let img = if clockwise { img.rotate90() } else { img.rotate270() };
    let out = jpeg_with_exif(&img, path)?;
    replace(path, &out)?;
    Ok("Rotated and saved (re-encoded at quality 95)".into())
}

/// EXIF for an image derived from `src` (crop, re-encoded rotation): camera, lens, exposure,
/// dates and GPS are copied from the original; orientation becomes 1 (the pixels are upright)
/// and the size is the new one. MakerNotes and RAW-internal tags are deliberately left out.
/// Returns the TIFF block that goes after "Exif\0\0" in a JPEG APP1 segment.
pub fn derived_exif(src: &Path, w: u32, h: u32) -> Option<Vec<u8>> {
    use exif::{Context, Field, In, Reader, Tag, Value};
    let ex = if ext_of(src) == "raf" {
        Reader::new().read_from_container(&mut std::io::Cursor::new(fiv_core::raw::raw_preview_bytes(src)?)).ok()?
    } else {
        Reader::new().read_from_container(&mut std::io::BufReader::new(std::fs::File::open(src).ok()?)).ok()?
    };
    const KEEP: &[Tag] = &[
        Tag::Make, Tag::Model, Tag::DateTime, Tag::Artist, Tag::Copyright, Tag::ImageDescription,
        Tag::ExifVersion, Tag::ExposureTime, Tag::FNumber, Tag::ExposureProgram, Tag::PhotographicSensitivity,
        Tag::SensitivityType, Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::OffsetTime, Tag::OffsetTimeOriginal,
        Tag::OffsetTimeDigitized, Tag::SubSecTimeOriginal, Tag::ShutterSpeedValue, Tag::ApertureValue, Tag::BrightnessValue,
        Tag::ExposureBiasValue, Tag::MaxApertureValue, Tag::MeteringMode, Tag::LightSource, Tag::Flash, Tag::FocalLength,
        Tag::FocalLengthIn35mmFilm, Tag::WhiteBalance, Tag::ExposureMode, Tag::SceneCaptureType, Tag::Contrast,
        Tag::Saturation, Tag::Sharpness, Tag::ColorSpace, Tag::LensMake, Tag::LensModel, Tag::LensSpecification,
        Tag::BodySerialNumber, Tag::LensSerialNumber,
    ];
    let kept: Vec<&Field> = ex
        .fields()
        .filter(|f| f.ifd_num == In::PRIMARY && (KEEP.contains(&f.tag) || f.tag.context() == Context::Gps))
        .collect();
    let own = [
        Field { tag: Tag::Orientation, ifd_num: In::PRIMARY, value: Value::Short(vec![1]) },
        Field { tag: Tag::PixelXDimension, ifd_num: In::PRIMARY, value: Value::Long(vec![w]) },
        Field { tag: Tag::PixelYDimension, ifd_num: In::PRIMARY, value: Value::Long(vec![h]) },
        Field { tag: Tag::Software, ifd_num: In::PRIMARY, value: Value::Ascii(vec![b"fiv".to_vec()]) },
    ];
    let mut wr = exif::experimental::Writer::new();
    for f in kept.iter().copied().chain(own.iter()) {
        wr.push_field(f);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    wr.write(&mut out, ex.little_endian()).ok()?;
    let tiff = out.into_inner();
    (tiff.len() < 65000).then_some(tiff)
}

/// Put an EXIF APP1 segment (TIFF block from `derived_exif`) right after the JPEG's SOI marker.
fn with_exif(jpeg: Vec<u8>, tiff: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(jpeg.len() + tiff.len() + 10);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(tiff);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// High-quality JPEG of `img`, carrying the original's EXIF when it can be read.
fn jpeg_with_exif(img: &DynamicImage, src: &Path) -> Result<Vec<u8>, String> {
    let mut buf = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 95)
        .encode_image(&img.to_rgb8())
        .map_err(|e| format!("cannot encode: {e}"))?;
    Ok(match derived_exif(src, img.width(), img.height()) {
        Some(t) => with_exif(buf, &t),
        None => buf,
    })
}

pub fn to_image(c: &eframe::egui::ColorImage) -> RgbaImage {
    let raw: Vec<u8> = c.pixels.iter().flat_map(|p| p.to_srgba_unmultiplied()).collect();
    RgbaImage::from_raw(c.size[0] as u32, c.size[1] as u32, raw).expect("size matches")
}

/// A free file name next to `path`: name_crop.ext, name_crop2.ext, ...
fn crop_name(path: &Path, ext: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut n = 1;
    loop {
        let name = if n == 1 { format!("{stem}_crop.{ext}") } else { format!("{stem}_crop{n}.{ext}") };
        let p = dir.join(name);
        if !p.exists() {
            return p;
        }
        n += 1;
    }
}

/// Crop the photo (as displayed: EXIF orientation and view rotation applied) to `r` =
/// [left, top, right, bottom] as fractions, and save it as a new file. The original is untouched.
pub fn crop_save(path: &Path, view_rot: u8, r: [f32; 4]) -> Result<PathBuf, String> {
    // full RAW develop for cameras with small previews (Sony ARW), so crops keep all 24 MP
    let d = decode::decode_best(path).ok_or("cannot decode the photo")?;
    let mut img = DynamicImage::ImageRgba8(to_image(&d.img));
    for _ in 0..view_rot % 4 {
        img = img.rotate90();
    }
    let (w, h) = (img.width() as f32, img.height() as f32);
    let x0 = (r[0].clamp(0.0, 1.0) * w).round() as u32;
    let y0 = (r[1].clamp(0.0, 1.0) * h).round() as u32;
    let x1 = (r[2].clamp(0.0, 1.0) * w).round() as u32;
    let y1 = (r[3].clamp(0.0, 1.0) * h).round() as u32;
    if x1 <= x0 + 1 || y1 <= y0 + 1 {
        return Err("the crop area is empty".into());
    }
    let cropped = img.crop_imm(x0, y0, x1 - x0, y1 - y0);
    let ext = ext_of(path);
    let (out, lossless) = match ext.as_str() {
        "png" | "webp" | "tif" | "tiff" | "bmp" => (crop_name(path, &ext), true),
        _ => (crop_name(path, "jpg"), false),
    };
    if lossless {
        cropped.save(&out).map_err(|e| format!("cannot save: {e}"))?;
    } else {
        let buf = jpeg_with_exif(&cropped, path)?;
        std::fs::write(&out, buf).map_err(|e| format!("cannot save: {e}"))?;
    }
    Ok(out)
}

pub fn is_raw(path: &Path) -> bool {
    RAW_EXT.contains(&ext_of(path).as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_rotation_round_trips() {
        for o in 1..=8u16 {
            let mut x = o;
            for _ in 0..4 {
                x = rotated_orientation(x, true);
            }
            assert_eq!(x, o, "four clockwise turns return to {o}");
            assert_eq!(rotated_orientation(rotated_orientation(o, true), false), o);
        }
        assert_eq!(rotated_orientation(1, true), 6);
        assert_eq!(rotated_orientation(1, false), 8);
        assert_eq!(rotated_orientation(6, true), 3);
        assert_eq!(rotated_orientation(2, true), 7);
    }
}
