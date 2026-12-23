//! fiv RAW thumbnail provider for Windows Explorer.
//!
//! Explorer hands us the file as a stream (IInitializeWithStream) and asks for a
//! thumbnail of at most `cx` pixels (IThumbnailProvider). We return the JPEG preview
//! the camera embedded in the RAW file, decoded at reduced size through WIC, rotated
//! per EXIF and scaled to fit - full aspect ratio, never cropped.
//! If a file has no usable preview we hand it to Windows' own Photo Thumbnail
//! Provider, so nothing ever loses its thumbnail.
//!
//! Windows runs thumbnail providers in a separate COM Surrogate process, so a
//! problem here cannot take Explorer down.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io::{Read, Seek, SeekFrom};
use windows::core::{implement, Interface, GUID, HRESULT, IUnknown, Result};
use windows::Win32::Foundation::{BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, S_FALSE};
use windows::Win32::Graphics::Gdi::{CreateDIBSection, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC};
use windows::Win32::System::Com::{
    CoCreateInstance, IClassFactory, IClassFactory_Impl, IStream, CLSCTX_INPROC_SERVER, STREAM_SEEK_CUR, STREAM_SEEK_END,
    STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithStream, IInitializeWithStream_Impl};
use windows::Win32::UI::Shell::{IThumbnailProvider, IThumbnailProvider_Impl, WTSAT_RGB, WTS_ALPHATYPE};

/// {04EFCAAC-1F8C-4C6B-9E3F-DBA3D653A9A6}
pub const CLSID_FIV_THUMBS: GUID = GUID::from_u128(0x04efcaac_1f8c_4c6b_9e3f_dba3d653a9a6);
/// Windows' built-in Photo Thumbnail Provider, used as a fallback.
const CLSID_WINDOWS_PHOTO_THUMBS: GUID = GUID::from_u128(0xc7657c4a_9f68_40fa_a4df_96bc08eb3551);

/// Read + Seek over a COM IStream, so the shared RAW parser can use it.
struct StreamIo<'a>(&'a IStream);

impl Read for StreamIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut n = 0u32;
        let hr = unsafe { self.0.Read(buf.as_mut_ptr() as *mut c_void, buf.len() as u32, Some(&mut n)) };
        if hr.is_err() {
            return Err(std::io::Error::other(format!("IStream::Read {hr:?}")));
        }
        Ok(n as usize)
    }
}

impl Seek for StreamIo<'_> {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        let (off, origin) = match pos {
            SeekFrom::Start(o) => (o as i64, STREAM_SEEK_SET),
            SeekFrom::Current(o) => (o, STREAM_SEEK_CUR),
            SeekFrom::End(o) => (o, STREAM_SEEK_END),
        };
        let mut newpos = 0u64;
        unsafe { self.0.Seek(off, origin, Some(&mut newpos)) }.map_err(|e| std::io::Error::other(e.message()))?;
        Ok(newpos)
    }
}

#[implement(IThumbnailProvider, IInitializeWithStream)]
#[derive(Default)]
struct Provider {
    stream: RefCell<Option<IStream>>,
}

impl IInitializeWithStream_Impl for Provider_Impl {
    fn Initialize(&self, pstream: Option<&IStream>, _grfmode: u32) -> Result<()> {
        *self.stream.borrow_mut() = pstream.cloned();
        Ok(())
    }
}

/// Our own thumbnail: embedded preview -> reduced-size decode -> EXIF rotation -> fit in cx.
fn own_thumbnail(stream: &IStream, cx: u32) -> Option<image::RgbaImage> {
    let mut io = StreamIo(stream);
    let size = io.seek(SeekFrom::End(0)).ok()?;
    let mut head = vec![0u8; (256 * 1024).min(size as usize)];
    io.seek(SeekFrom::Start(0)).ok()?;
    io.read_exact(&mut head).ok()?;
    if !fiv_core::raw::is_supported_raw(&head) {
        return None;
    }
    let jpeg = fiv_core::raw::preview(&mut io, size)?;
    // Fuji keeps the orientation in the preview's EXIF; TIFF-based RAWs in the file header
    let orientation = if head.starts_with(b"FUJIFILMCCD-RAW") {
        fiv_core::wic::jpeg_orientation(&jpeg)
    } else {
        fiv_core::wic::tiff_orientation(&head).or_else(|| fiv_core::wic::jpeg_orientation(&jpeg))
    };
    let img = fiv_core::wic::decode_bytes(&jpeg, cx)?;
    Some(fiv_core::wic::orient(img, orientation))
}

/// Top-down 32-bit DIB section from RGBA pixels (opaque).
fn to_hbitmap(img: &image::RgbaImage) -> Option<HBITMAP> {
    let (w, h) = (img.width() as i32, img.height() as i32);
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbm = unsafe { CreateDIBSection(HDC::default(), &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        return None;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize) };
    for (d, s) in dst.chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = 255;
    }
    Some(hbm)
}

/// Let Windows' own provider handle files we cannot (no preview, unknown layout).
fn windows_thumbnail(stream: &IStream, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> Result<()> {
    unsafe {
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let p: IThumbnailProvider = CoCreateInstance(&CLSID_WINDOWS_PHOTO_THUMBS, None, CLSCTX_INPROC_SERVER)?;
        p.cast::<IInitializeWithStream>()?.Initialize(stream, 0)?;
        p.GetThumbnail(cx, phbmp, pdwalpha)
    }
}

impl IThumbnailProvider_Impl for Provider_Impl {
    fn GetThumbnail(&self, cx: u32, phbmp: *mut HBITMAP, pdwalpha: *mut WTS_ALPHATYPE) -> Result<()> {
        if phbmp.is_null() || pdwalpha.is_null() {
            return Err(E_POINTER.into());
        }
        let stream = self.stream.borrow().clone().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        // a panic must never cross the COM boundary
        let own = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| own_thumbnail(&stream, cx))).ok().flatten();
        match own.as_ref().and_then(to_hbitmap) {
            Some(hbm) => unsafe {
                *phbmp = hbm;
                *pdwalpha = WTSAT_RGB;
                Ok(())
            },
            None => windows_thumbnail(&stream, cx, phbmp, pdwalpha),
        }
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Option<&IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let unk: IUnknown = Provider::default().into();
        unsafe { unk.query(riid, ppv) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

#[no_mangle]
pub extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return E_POINTER;
    }
    unsafe {
        *ppv = std::ptr::null_mut();
        if *rclsid != CLSID_FIV_THUMBS {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory.into();
        f.query(riid, ppv)
    }
}

/// Stay loaded for the life of the surrogate process (simplest and safe).
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
