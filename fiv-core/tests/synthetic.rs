//! Preview-loading tests that need no photos: we build small files with the same
//! layout as real ones (Fuji RAF, TIFF-based RAW like ARW/DNG, JPEG with EXIF)
//! and check every step - extraction, reduced-size decoding, orientation,
//! EXIF thumbnails, aspect ratio - plus broken and hostile input.

use fiv_core::{raw, wic};
use image::{codecs::jpeg::JpegEncoder, ImageEncoder, RgbImage};
use std::io::Cursor;

// ------------------------------------------------------------------ builders

/// A JPEG of w x h with a noisy pattern (so it is never tiny) and a marker:
/// the top-left quarter is red, so rotations can be checked.
fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbImage::new(w, h);
    let mut seed = 12345u32;
    for (x, y, p) in img.enumerate_pixels_mut() {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        let n = (seed >> 24) as u8 / 4;
        *p = if x < w / 2 && y < h / 2 { image::Rgb([220, n, n]) } else { image::Rgb([n, 120 + n / 2, 200]) };
    }
    let mut out = vec![];
    JpegEncoder::new_with_quality(&mut out, 90).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgb8).unwrap();
    out
}

fn le16(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}
fn le32(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// One 12-byte TIFF IFD entry (little endian).
fn entry(tag: u16, typ: u16, count: u32, value: u32) -> Vec<u8> {
    let mut e = vec![];
    e.extend(le16(tag));
    e.extend(le16(typ));
    e.extend(le32(count));
    if typ == 3 && count == 1 {
        e.extend(le16(value as u16));
        e.extend([0, 0]);
    } else {
        e.extend(le32(value));
    }
    e
}

/// TIFF block with IFD0 { orientation } -> IFD1 { thumbnail offset/length } + thumbnail bytes.
fn exif_tiff(orientation: u16, thumb: &[u8]) -> Vec<u8> {
    let ifd0 = 8u32;
    let ifd1 = ifd0 + 2 + 12 + 4;
    let data = ifd1 + 2 + 2 * 12 + 4;
    let mut t = b"II*\0".to_vec();
    t.extend(le32(ifd0));
    t.extend(le16(1));
    t.extend(entry(0x112, 3, 1, orientation as u32));
    t.extend(le32(ifd1));
    t.extend(le16(2));
    t.extend(entry(0x201, 4, 1, data));
    t.extend(entry(0x202, 4, 1, thumb.len() as u32));
    t.extend(le32(0));
    t.extend(thumb);
    t
}

/// Insert an EXIF APP1 segment right after the JPEG's SOI marker.
fn with_exif(jpeg: &[u8], orientation: u16, thumb: &[u8]) -> Vec<u8> {
    let tiff = exif_tiff(orientation, thumb);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend(((2 + 6 + tiff.len()) as u16).to_be_bytes());
    app1.extend(b"Exif\0\0");
    app1.extend(&tiff);
    let mut out = jpeg[..2].to_vec();
    out.extend(app1);
    out.extend(&jpeg[2..]);
    out
}

/// Fuji RAF layout: magic, then at byte 84/88 the big-endian offset/length of the JPEG preview.
fn raf(preview: &[u8]) -> Vec<u8> {
    let mut f = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
    f.resize(160, 0);
    let off = f.len() as u32;
    f[84..88].copy_from_slice(&off.to_be_bytes());
    f[88..92].copy_from_slice(&(preview.len() as u32).to_be_bytes());
    f.extend(preview);
    f.extend(vec![0u8; 4096]); // "raw sensor data"
    f
}

/// TIFF-based RAW (like ARW/DNG/NEF): IFD0 has orientation and a small JPEG,
/// a SubIFD (tag 0x14A) has the big preview. The big one must win.
fn tiff_raw(orientation: u16, small: &[u8], big: &[u8]) -> Vec<u8> {
    let ifd0 = 8u32;
    let sub = ifd0 + 2 + 4 * 12 + 4;
    let small_at = sub + 2 + 2 * 12 + 4;
    let big_at = small_at + small.len() as u32;
    let mut t = b"II*\0".to_vec();
    t.extend(le32(ifd0));
    t.extend(le16(4));
    t.extend(entry(0x112, 3, 1, orientation as u32));
    t.extend(entry(0x14A, 4, 1, sub));
    t.extend(entry(0x201, 4, 1, small_at));
    t.extend(entry(0x202, 4, 1, small.len() as u32));
    t.extend(le32(0));
    t.extend(le16(2));
    t.extend(entry(0x201, 4, 1, big_at));
    t.extend(entry(0x202, 4, 1, big.len() as u32));
    t.extend(le32(0));
    t.extend(small);
    t.extend(big);
    t.extend(vec![0u8; 4096]);
    t
}

fn preview_of(file: &[u8]) -> Option<Vec<u8>> {
    raw::preview(&mut Cursor::new(file), file.len() as u64)
}

/// Is the pixel at (x, y) the red marker?
fn red(img: &image::RgbaImage, x: u32, y: u32) -> bool {
    let p = img.get_pixel(x, y);
    p[0] > 150 && p[1] < 120 && p[2] < 120
}

// ------------------------------------------------------------------ extraction

#[test]
fn raf_preview_is_extracted_byte_for_byte() {
    let p = jpeg(640, 427);
    let file = raf(&p);
    assert!(raw::is_supported_raw(&file));
    assert_eq!(preview_of(&file).as_deref(), Some(&p[..]));
}

#[test]
fn tiff_raw_picks_the_largest_preview() {
    let (small, big) = (jpeg(160, 120), jpeg(1200, 800));
    let file = tiff_raw(1, &small, &big);
    assert!(raw::is_supported_raw(&file));
    assert_eq!(preview_of(&file).as_deref(), Some(&big[..]));
}

#[test]
fn big_endian_tiff_is_recognised() {
    assert!(raw::is_supported_raw(b"MM\0*\0\0\0\x08"));
}

// ------------------------------------------------------------------ decoding, aspect ratio, no crop

#[test]
fn reduced_decode_keeps_aspect_ratio_and_never_crops() {
    wic::init_com();
    for (w, h, max) in [(1200, 800, 256), (800, 1200, 256), (4000, 1000, 300), (300, 200, 1024), (1000, 1000, 77)] {
        let img = wic::decode_bytes(&jpeg(w, h), max).expect("decodes");
        let (iw, ih) = img.dimensions();
        assert!(iw <= max && ih <= max, "{w}x{h} -> {iw}x{ih} exceeds {max}");
        // the long side fills the box (or the image is kept at its own size when smaller)
        assert_eq!(iw.max(ih), max.min(w.max(h)), "{w}x{h} -> {iw}x{ih}");
        let want = w as f64 / h as f64;
        let got = iw as f64 / ih as f64;
        assert!((want - got).abs() / want < 0.02, "aspect {w}x{h} -> {iw}x{ih}");
        // full frame: the red top-left quarter is still there, so nothing was cropped off
        assert!(red(&img, 1, 1), "top-left marker lost for {w}x{h}");
        assert!(!red(&img, iw - 2, ih - 2), "bottom-right should not be red for {w}x{h}");
    }
}

#[test]
fn raw_preview_decodes_through_the_whole_pipeline() {
    wic::init_com();
    let file = raf(&jpeg(1920, 1280));
    let p = preview_of(&file).unwrap();
    let img = wic::decode_bytes(&p, 256).unwrap();
    assert_eq!(img.dimensions(), (256, 171));
}

// ------------------------------------------------------------------ orientation

#[test]
fn orientation_is_read_from_jpeg_exif_and_tiff_header() {
    let j = with_exif(&jpeg(400, 300), 6, &jpeg(160, 120));
    assert_eq!(wic::jpeg_orientation(&j), Some(6));
    assert_eq!(wic::head_orientation(&j), Some(6));
    let t = tiff_raw(8, &jpeg(160, 120), &jpeg(800, 600));
    assert_eq!(wic::tiff_orientation(&t), Some(8));
    assert_eq!(wic::head_orientation(&t), Some(8));
    assert_eq!(wic::jpeg_orientation(&jpeg(10, 10)), None, "no EXIF -> no orientation");
}

#[test]
fn every_exif_orientation_ends_up_upright() {
    wic::init_com();
    let base = wic::decode_bytes(&jpeg(400, 300), 400).unwrap();
    // expected size and where the red marker (stored top-left) must end up after correction
    let cases: [(u16, (u32, u32), (bool, bool)); 8] = [
        (1, (400, 300), (false, false)),
        (2, (400, 300), (true, false)),
        (3, (400, 300), (true, true)),
        (4, (400, 300), (false, true)),
        (5, (300, 400), (false, false)),
        (6, (300, 400), (true, false)),
        (7, (300, 400), (true, true)),
        (8, (300, 400), (false, true)),
    ];
    for (o, size, (right, bottom)) in cases {
        let img = wic::orient(base.clone(), Some(o));
        assert_eq!(img.dimensions(), size, "orientation {o}");
        let x = if right { img.width() - 2 } else { 1 };
        let y = if bottom { img.height() - 2 } else { 1 };
        assert!(red(&img, x, y), "orientation {o}: marker not at the expected corner");
    }
    assert_eq!(wic::orient(base.clone(), None).dimensions(), (400, 300));
    assert_eq!(wic::orient(base, Some(99)).dimensions(), (400, 300), "invalid value is ignored");
}

// ------------------------------------------------------------------ EXIF thumbnails

#[test]
fn exif_thumbnail_is_found_and_decodes() {
    wic::init_com();
    let thumb = jpeg(160, 120);
    let j = with_exif(&jpeg(1200, 900), 1, &thumb);
    let t = wic::exif_thumbnail(&j).expect("thumbnail present");
    assert_eq!(t, &thumb[..]);
    // only the start of the file is needed
    let head = &j[..(thumb.len() + 200).min(j.len())];
    assert_eq!(wic::exif_thumbnail(head), Some(&thumb[..]));
    assert_eq!(wic::decode_bytes(t, 512).unwrap().dimensions(), (160, 120));
}

#[test]
fn no_exif_thumbnail_when_there_is_none() {
    assert_eq!(wic::exif_thumbnail(&jpeg(300, 200)), None);
}

// ------------------------------------------------------------------ broken and hostile input

#[test]
fn garbage_never_panics_and_yields_nothing() {
    wic::init_com();
    let mut seed = 7u32;
    let mut noise = vec![0u8; 64 * 1024];
    for b in noise.iter_mut() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (seed >> 24) as u8;
    }
    let apple_double = [0u8, 5, 22, 7, 0, 2, 0, 0, b'M', b'a', b'c', b' ', b'O', b'S', b' ', b'X'];
    let inputs: Vec<(&str, Vec<u8>)> = vec![
        ("empty", vec![]),
        ("noise", noise.clone()),
        ("macOS ._ file", apple_double.to_vec()),
        ("truncated RAF", raf(&jpeg(400, 300))[..120].to_vec()),
        ("RAF pointing past the end", {
            let mut f = raf(&jpeg(64, 64));
            f[88..92].copy_from_slice(&u32::MAX.to_be_bytes());
            f
        }),
        ("TIFF with a looping IFD chain", {
            let mut t = b"II*\0".to_vec();
            t.extend(le32(8));
            t.extend(le16(0));
            t.extend(le32(8)); // next IFD = itself
            t
        }),
        ("TIFF with absurd entry count", {
            let mut t = b"II*\0".to_vec();
            t.extend(le32(8));
            t.extend(le16(60000));
            t
        }),
        ("TIFF preview offset out of range", {
            let mut t = b"II*\0".to_vec();
            t.extend(le32(8));
            t.extend(le16(2));
            t.extend(entry(0x201, 4, 1, 0x7FFF_FFF0));
            t.extend(entry(0x202, 4, 1, 50_000));
            t.extend(le32(0));
            t
        }),
    ];
    for (name, data) in inputs {
        assert_eq!(preview_of(&data), None, "{name}");
        assert_eq!(wic::exif_thumbnail(&data), None, "{name}");
        let _ = wic::jpeg_orientation(&data);
        let _ = wic::tiff_orientation(&data);
        assert!(wic::decode_bytes(&data, 256).is_none(), "{name}");
    }
}

#[test]
fn truncated_jpeg_does_not_crash_the_decoder() {
    wic::init_com();
    let j = jpeg(800, 600);
    for cut in [10, 100, j.len() / 3, j.len() - 10] {
        // may decode partially or fail, but must never panic or hang
        let _ = wic::decode_bytes(&j[..cut], 256);
    }
}
