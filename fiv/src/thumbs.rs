//! Thumbnails that already exist, so the viewer can show something instantly:
//! Windows' thumbnail cache (the one Explorer fills) and the small EXIF thumbnail
//! inside JPEGs and Fuji RAF previews. Plus developer probes of Windows' thumbnail machinery.

use eframe::egui::ColorImage;
use std::cell::RefCell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;
use windows::core::HSTRING;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{IShellItem, ISharedBitmap, IThumbnailCache, LocalThumbnailCache, SHCreateItemFromParsingName, WTS_INCACHEONLY};

/// Every worker thread is its own COM apartment.
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
}

pub const RAW_EXT: &[&str] = &["arw", "raf", "dng", "cr2", "cr3", "nef", "nrw", "orf", "rw2", "pef", "srw"];
pub const IMG_EXT: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "heic", "heif", "avif", "jxl"];
pub const VID_EXT: &[&str] = &["mp4", "mov", "m4v", "avi", "mkv", "mts", "m2ts", "wmv", "webm", "3gp"];

pub fn is_media(ext: &str) -> bool {
    RAW_EXT.contains(&ext) || IMG_EXT.contains(&ext) || VID_EXT.contains(&ext)
}

/// Explorer's path: force Windows to (re)extract a thumbnail through the registered
/// provider and store it in the thumbnail cache. Returns (ms, real size).
pub fn force_extract(path: &Path, size: u32) -> Option<(f32, u32, u32)> {
    use windows::Win32::UI::Shell::WTS_FORCEEXTRACTION;
    unsafe {
        let cache: IThumbnailCache = CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER).ok()?;
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let t = Instant::now();
        let mut bmp: Option<ISharedBitmap> = None;
        let flags = std::env::var("FIV_WTS").ok().and_then(|v| i32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
            .map(windows::Win32::UI::Shell::WTS_FLAGS).unwrap_or(WTS_FORCEEXTRACTION);
        if let Err(e) = cache.GetThumbnail(&item, size, flags, Some(&mut bmp), None, None) {
            eprintln!("  {}: {e:?}", path.display());
            return None;
        }
        let ms = t.elapsed().as_secs_f32() * 1000.0;
        let s = bmp?.GetSize().ok()?;
        Some((ms, s.cx as u32, s.cy as u32))
    }
}

/// Debug helper: properties the thumbnail cache needs to key a file.
pub fn probe_props(path: &Path) -> String {
    use windows::Win32::UI::Shell::IShellItem2;
    use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, PROPERTYKEY};
    let key = |g: u128, pid: u32| PROPERTYKEY { fmtid: windows::core::GUID::from_u128(g), pid };
    unsafe {
        let item: IShellItem2 = match SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) {
            Ok(i) => i,
            Err(e) => return format!("item: {e:?}"),
        };
        let cache_id = item.GetUInt64(&key(0x446d16b1_8dad_4870_a748_402ea43d788c, 100));
        let store: windows::core::Result<windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore> = item.GetPropertyStore(GPS_DEFAULT);
        format!("ThumbnailCacheId={cache_id:?}  default property store={}", match &store { Ok(_) => "ok".to_string(), Err(e) => format!("{e:?}") })
    }
}

/// Debug helper: which thumbnail handler does the shell resolve for this file, and does it work?
pub fn probe_handler(path: &Path) -> String {
    use windows::Win32::UI::Shell::{IThumbnailProvider, BHID_ThumbnailHandler, WTS_ALPHATYPE};
    unsafe {
        let item: IShellItem = match SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) {
            Ok(i) => i,
            Err(e) => return format!("item: {e:?}"),
        };
        let p: IThumbnailProvider = match item.BindToHandler(None, &BHID_ThumbnailHandler) {
            Ok(p) => p,
            Err(e) => return format!("BindToHandler(ThumbnailHandler): {e:?}"),
        };
        let mut hbm = HBITMAP::default();
        let mut a = WTS_ALPHATYPE::default();
        match p.GetThumbnail(256, &mut hbm, &mut a) {
            Ok(()) => {
                let s = hbitmap_to_image(hbm).map(|i| format!("{}x{}", i.size[0], i.size[1])).unwrap_or_default();
                let _ = DeleteObject(HGDIOBJ(hbm.0));
                format!("handler ok, thumbnail {s}")
            }
            Err(e) => format!("GetThumbnail: {e:?}"),
        }
    }
}

/// Debug helper: why does the Windows cache lookup fail for this file?
pub fn probe_cache(path: &Path, size: u32) -> String {
    unsafe {
        let cache: IThumbnailCache = match CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER) {
            Ok(c) => c,
            Err(e) => return format!("CoCreateInstance: {e:?}"),
        };
        let item: IShellItem = match SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) {
            Ok(i) => i,
            Err(e) => return format!("SHCreateItemFromParsingName: {e:?}"),
        };
        let mut bmp: Option<ISharedBitmap> = None;
        if let Err(e) = cache.GetThumbnail(&item, size, WTS_INCACHEONLY, Some(&mut bmp), None, None) {
            return format!("GetThumbnail: {e:?}");
        }
        let Some(b) = bmp else { return "no bitmap".into() };
        let sz = b.GetSize().map(|s| format!("{}x{}", s.cx, s.cy)).unwrap_or_default();
        let hbm = match b.GetSharedBitmap() {
            Ok(h) => h,
            Err(e) => return format!("size {sz}, GetSharedBitmap: {e:?}"),
        };
        let mut bm = BITMAP::default();
        let n = GetObjectW(HGDIOBJ(hbm.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void));
        let img = hbitmap_to_image(hbm).map(|i| format!("{}x{}", i.size[0], i.size[1]));
        format!("size {sz}, GetObject={n} {}x{} {}bpp bits={:?}, image={img:?}", bm.bmWidth, bm.bmHeight, bm.bmBitsPixel, bm.bmBits)
    }
}

thread_local! {
    static THUMB_CACHE: RefCell<Option<IThumbnailCache>> = const { RefCell::new(None) };
}

/// Windows' thumbnail cache at its REAL stored size (often 96 or 160 px for photos
/// whose thumbnail Windows took from EXIF) - never upscaled, so we know if it is sharp enough.
pub fn cache_thumb(path: &Path, size: u32) -> Option<ColorImage> {
    let cache = THUMB_CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.is_none() {
            *c = match unsafe { CoCreateInstance(&LocalThumbnailCache, None, CLSCTX_INPROC_SERVER) } {
                Ok(x) => Some(x),
                Err(e) => {
                    if std::env::var("FIV_DEBUG").is_ok() {
                        eprintln!("thumbnail cache unavailable: {e:?}");
                    }
                    None
                }
            };
        }
        c.clone()
    })?;
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let mut bmp: Option<ISharedBitmap> = None;
        if let Err(e) = cache.GetThumbnail(&item, size, WTS_INCACHEONLY, Some(&mut bmp), None, None) {
            if std::env::var("FIV_DEBUG").is_ok() {
                eprintln!("cache miss {}: {e:?}", path.display());
            }
            return None;
        }
        // the HBITMAP belongs to the shared bitmap: keep `shared` alive while reading it, never delete it
        let shared = bmp?;
        let hbm = shared.GetSharedBitmap().ok()?;
        let img = hbitmap_to_image(hbm);
        drop(shared);
        img
    }
}

/// The ~160 px thumbnail stored in the EXIF block of JPEGs and of Fuji RAF previews.
/// Reads only ~128 KB of the file instead of several MB.
pub fn exif_thumb(path: &Path) -> Option<ColorImage> {
    use fiv_core::wic;
    let ext = ext_of(path);
    const HEAD: usize = 128 * 1024;
    let mut f = File::open(path).ok()?;
    let mut head = vec![0u8; HEAD];
    if ext == "raf" {
        let mut h = [0u8; 100];
        f.read_exact(&mut h).ok()?;
        if !h.starts_with(b"FUJIFILMCCD-RAW") {
            return None;
        }
        let off = u32::from_be_bytes(h[84..88].try_into().ok()?) as u64;
        let len = u32::from_be_bytes(h[88..92].try_into().ok()?) as usize;
        f.seek(SeekFrom::Start(off)).ok()?;
        head.truncate(len.min(HEAD));
    } else if !matches!(ext.as_str(), "jpg" | "jpeg") {
        return None;
    }
    let n = f.read(&mut head).ok()?;
    head.truncate(n);
    let t = wic::exif_thumbnail(&head)?;
    let img = wic::decode_bytes(t, 512)?;
    let img = wic::orient(img, wic::jpeg_orientation(&head));
    Some(ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw()))
}

/// HBITMAP -> image (used by the provider benchmark too).
pub unsafe fn hbitmap_image(hbm: HBITMAP) -> Option<ColorImage> {
    hbitmap_to_image(hbm)
}

unsafe fn hbitmap_to_image(hbm: HBITMAP) -> Option<ColorImage> {
    let mut bm = BITMAP::default();
    if GetObjectW(HGDIOBJ(hbm.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h, // top-down rows
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let dc = CreateCompatibleDC(HDC::default());
    let n = GetDIBits(dc, hbm, 0, h as u32, Some(buf.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    if n == 0 {
        return None;
    }
    // BGRA -> RGBA. Photos come back with alpha 0 everywhere (no alpha channel): make them opaque.
    let has_alpha = buf.chunks_exact(4).any(|p| p[3] != 0);
    for p in buf.chunks_exact_mut(4) {
        p.swap(0, 2);
        if !has_alpha {
            p[3] = 255;
        }
    }
    let size = [w as usize, h as usize];
    Some(if has_alpha { ColorImage::from_rgba_premultiplied(size, &buf) } else { ColorImage::from_rgba_unmultiplied(size, &buf) })
}

pub fn ext_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}
