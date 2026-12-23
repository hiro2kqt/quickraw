//! Reduced-size decoding through WIC (Windows Imaging Component).
//!
//! WIC's JPEG decoder can decode straight to 1/2, 1/4 or 1/8 size (DCT scaling),
//! which is what makes Windows' own thumbnails fast. We ask for the smallest
//! size that is still >= the thumbnail, then finish with a cheap resize.

use image::{imageops, DynamicImage, RgbaImage};
use std::cell::RefCell;
use std::path::Path;
use windows::core::{Interface, GUID, HSTRING};
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat8bppGray,
    IWICBitmapDecoder, IWICBitmapSourceTransform, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICBitmapTransformRotate0, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

thread_local! {
    static FACTORY: RefCell<Option<IWICImagingFactory>> = const { RefCell::new(None) };
}

/// Make the calling thread a COM apartment (needed once per thread before using WIC).
pub fn init_com() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
}

fn factory() -> Option<IWICImagingFactory> {
    FACTORY.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_none() {
            *f = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
        }
        f.clone()
    })
}

/// Decode an image file to fit in `max` x `max` (no upscaling). Orientation is not applied.
pub fn decode_file(path: &Path, max: u32) -> Option<RgbaImage> {
    decode_file_sized(path, max).map(|r| r.0)
}

/// Like `decode_file`, also returning the source size (before scaling and orientation).
pub fn decode_file_sized(path: &Path, max: u32) -> Option<(RgbaImage, (u32, u32))> {
    let fac = factory()?;
    let dec = unsafe {
        fac.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?
    };
    from_decoder(&fac, &dec, max)
}

/// Decode in-memory image bytes (e.g. the JPEG preview inside a RAW file).
pub fn decode_bytes(bytes: &[u8], max: u32) -> Option<RgbaImage> {
    decode_bytes_sized(bytes, max).map(|r| r.0)
}

/// Like `decode_bytes`, also returning the source size (before scaling and orientation).
pub fn decode_bytes_sized(bytes: &[u8], max: u32) -> Option<(RgbaImage, (u32, u32))> {
    let fac = factory()?;
    unsafe {
        let stream = fac.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let dec = fac.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        from_decoder(&fac, &dec, max)
    }
}

/// Size of an image without decoding it (reads the header through WIC).
pub fn file_size(path: &Path) -> Option<(u32, u32)> {
    let fac = factory()?;
    unsafe {
        let dec = fac.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        Some((w, h))
    }
}

fn fit(w: u32, h: u32, max: u32) -> (u32, u32) {
    let s = (max as f64 / w.max(h) as f64).min(1.0);
    (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1))
}

/// BGRA/BGR/Gray rows (with stride) -> tightly packed RGBA.
fn to_rgba(buf: &[u8], stride: usize, w: usize, h: usize, bpp: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    for row in buf.chunks_exact(stride).take(h) {
        let row = &row[..w * bpp];
        match bpp {
            4 => row.chunks_exact(4).for_each(|p| out.extend_from_slice(&[p[2], p[1], p[0], p[3]])),
            3 => row.chunks_exact(3).for_each(|p| out.extend_from_slice(&[p[2], p[1], p[0], 255])),
            _ => row.iter().for_each(|&g| out.extend_from_slice(&[g, g, g, 255])),
        }
    }
    out
}

fn from_decoder(fac: &IWICImagingFactory, dec: &IWICBitmapDecoder, max: u32) -> Option<(RgbaImage, (u32, u32))> {
    unsafe {
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        let (tw, th) = fit(w, h, max);

        // fast path: let the codec decode at a reduced size itself (JPEG: 1/2, 1/4, 1/8 DCT scaling)
        if let Ok(st) = frame.cast::<IWICBitmapSourceTransform>() {
            let (mut cw, mut ch) = (tw, th);
            let ok = st.GetClosestSize(&mut cw, &mut ch).is_ok();
            if std::env::var("FIV_DEBUG").is_ok() {
                let mut fmt: GUID = GUID_WICPixelFormat32bppBGRA;
                let _ = st.GetClosestPixelFormat(&mut fmt);
                eprintln!("wic: source {w}x{h}, want {tw}x{th}, closest {cw}x{ch} ok={ok} format={fmt:?}");
            }
            if ok && cw > 0 && ch > 0 {
                let mut fmt: GUID = GUID_WICPixelFormat32bppBGRA;
                if st.GetClosestPixelFormat(&mut fmt).is_ok() {
                    let bpp = if fmt == GUID_WICPixelFormat32bppBGRA {
                        4
                    } else if fmt == GUID_WICPixelFormat24bppBGR {
                        3
                    } else if fmt == GUID_WICPixelFormat8bppGray {
                        1
                    } else {
                        0
                    };
                    if bpp > 0 {
                        let stride = (cw * bpp + 3) & !3;
                        let mut buf = vec![0u8; (stride * ch) as usize];
                        if st.CopyPixels(std::ptr::null(), cw, ch, &fmt, WICBitmapTransformRotate0, stride, &mut buf).is_ok() {
                            let img = RgbaImage::from_raw(cw, ch, to_rgba(&buf, stride as usize, cw as usize, ch as usize, bpp as usize))?;
                            let img = if cw > tw || ch > th { imageops::thumbnail(&img, tw, th) } else { img };
                            return Some((img, (w, h)));
                        }
                    }
                }
            }
        }

        // general path: WIC scaler (skipped at full size) + converter
        let conv = fac.CreateFormatConverter().ok()?;
        if (tw, th) == (w, h) {
            conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        } else {
            let scaler = fac.CreateBitmapScaler().ok()?;
            scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
            conv.Initialize(&scaler, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        }
        let stride = tw * 4;
        let mut buf = vec![0u8; (stride * th) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
        for p in buf.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
        Some((RgbaImage::from_raw(tw, th, buf)?, (w, h)))
    }
}

// ------------------------------------------------------------------ EXIF orientation

pub fn tiff_orientation(t: &[u8]) -> Option<u16> {
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |o: usize| {
        t.get(o..o + 4).map(|b| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) })
    };
    let ifd = u32_at(4)? as usize;
    let n = u16_at(ifd)? as usize;
    for i in 0..n.min(500) {
        let e = ifd + 2 + i * 12;
        if u16_at(e)? == 0x112 {
            return u16_at(e + 8);
        }
    }
    None
}

fn exif_tiff(j: &[u8]) -> Option<&[u8]> {
    if j.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= j.len() && j[i] == 0xFF {
        let marker = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        if marker == 0xE1 && j.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            return j.get(i + 10..(i + 2 + len).min(j.len()));
        }
        if marker == 0xDA {
            break;
        }
        i += 2 + len;
    }
    None
}

/// The small JPEG thumbnail stored in the EXIF block (IFD1) of JPEG bytes.
/// Only the first ~64 KB of the file are needed.
pub fn exif_thumbnail(j: &[u8]) -> Option<&[u8]> {
    let t = exif_tiff(j)?;
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| t.get(o..o + 2).map(|b| if le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) });
    let u32_at = |o: usize| {
        t.get(o..o + 4).map(|b| if le { u32::from_le_bytes([b[0], b[1], b[2], b[3]]) } else { u32::from_be_bytes([b[0], b[1], b[2], b[3]]) })
    };
    let ifd0 = u32_at(4)? as usize;
    let n0 = u16_at(ifd0)? as usize;
    let ifd1 = u32_at(ifd0 + 2 + n0 * 12)? as usize;
    if ifd1 == 0 {
        return None;
    }
    let n1 = u16_at(ifd1)? as usize;
    let (mut off, mut len) = (None, None);
    for k in 0..n1.min(100) {
        let e = ifd1 + 2 + k * 12;
        match u16_at(e)? {
            0x201 => off = u32_at(e + 8),
            0x202 => len = u32_at(e + 8),
            _ => {}
        }
    }
    let (o, l) = (off? as usize, len? as usize);
    let thumb = t.get(o..o + l)?;
    thumb.starts_with(&[0xFF, 0xD8]).then_some(thumb)
}

/// EXIF orientation (1-8) of JPEG bytes, if any.
pub fn jpeg_orientation(j: &[u8]) -> Option<u16> {
    if j.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut i = 2;
    while i + 4 <= j.len() && j[i] == 0xFF {
        let marker = j[i + 1];
        let len = u16::from_be_bytes([j[i + 2], j[i + 3]]) as usize;
        if marker == 0xE1 && j.get(i + 4..i + 10) == Some(b"Exif\0\0") {
            return tiff_orientation(j.get(i + 10..i + 2 + len)?);
        }
        if marker == 0xDA {
            break; // image data starts: no EXIF before it
        }
        i += 2 + len;
    }
    None
}

/// EXIF orientation from the first bytes of a file: JPEG (APP1) or TIFF-based RAW (IFD0).
pub fn head_orientation(head: &[u8]) -> Option<u16> {
    if head.starts_with(&[0xFF, 0xD8]) {
        jpeg_orientation(head)
    } else {
        tiff_orientation(head)
    }
}

/// EXIF orientation of a file: JPEG (APP1) or TIFF-based RAW (IFD0).
pub fn file_orientation(path: &Path) -> Option<u16> {
    use std::io::Read;
    let mut head = vec![0u8; 256 * 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    head.truncate(n);
    if head.starts_with(&[0xFF, 0xD8]) {
        jpeg_orientation(&head)
    } else {
        tiff_orientation(&head)
    }
}

pub fn orient(img: RgbaImage, o: Option<u16>) -> RgbaImage {
    match o.and_then(|o| image::metadata::Orientation::from_exif(o as u8)) {
        Some(or) if or != image::metadata::Orientation::NoTransforms => {
            let mut d = DynamicImage::ImageRgba8(img);
            d.apply_orientation(or);
            d.into_rgba8()
        }
        _ => img,
    }
}
