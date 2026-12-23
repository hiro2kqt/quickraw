//! Developer check: call thumbnail providers exactly like Explorer does (stream in,
//! HBITMAP out) and compare fiv's provider DLL with Windows' Photo Thumbnail Provider.
//! Nothing is registered and Windows' thumbnail cache is not touched.

use crate::thumbs;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Instant;
use windows::core::{Interface, GUID, HSTRING, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::System::Com::{CoCreateInstance, IClassFactory, IStream, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithStream;
use windows::Win32::UI::Shell::{IThumbnailProvider, SHCreateStreamOnFileEx, WTS_ALPHATYPE};

const CLSID_FIV: GUID = GUID::from_u128(0x04efcaac_1f8c_4c6b_9e3f_dba3d653a9a6);
const CLSID_WIN: GUID = GUID::from_u128(0xc7657c4a_9f68_40fa_a4df_96bc08eb3551);

type GetClassObject = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> windows::core::HRESULT;

fn fiv_provider(dll: HMODULE) -> Option<IThumbnailProvider> {
    unsafe {
        let f = GetProcAddress(dll, PCSTR(b"DllGetClassObject\0".as_ptr()))?;
        let f: GetClassObject = std::mem::transmute(f);
        let mut cf: *mut c_void = std::ptr::null_mut();
        f(&CLSID_FIV, &IClassFactory::IID, &mut cf).ok().ok()?;
        let cf = IClassFactory::from_raw(cf);
        cf.CreateInstance::<Option<&windows::core::IUnknown>, IThumbnailProvider>(None).ok()
    }
}

fn run(p: &IThumbnailProvider, file: &Path, cx: u32) -> Option<(HBITMAP, f32)> {
    unsafe {
        let t = Instant::now();
        let s: IStream = SHCreateStreamOnFileEx(&HSTRING::from(file.as_os_str()), STGM_READ.0, 0, false, None).ok()?;
        p.cast::<IInitializeWithStream>().ok()?.Initialize(&s, STGM_READ.0).ok()?;
        let mut hbm = HBITMAP::default();
        let mut alpha = WTS_ALPHATYPE::default();
        p.GetThumbnail(cx, &mut hbm, &mut alpha).ok()?;
        Some((hbm, t.elapsed().as_secs_f32() * 1000.0))
    }
}

fn save(hbm: HBITMAP, out: &Path) -> String {
    let r = match unsafe { thumbs::hbitmap_image(hbm) } {
        Some(img) => {
            let (w, h) = (img.size[0] as u32, img.size[1] as u32);
            let raw: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
            let _ = image::RgbaImage::from_raw(w, h, raw).map(|i| i.save(out));
            format!("{w}x{h}")
        }
        None => "?".into(),
    };
    unsafe {
        let _ = DeleteObject(HGDIOBJ(hbm.0));
    }
    r
}

pub fn bench(dll_path: &str, dir: &str, count: usize, cx: u32, out_dir: &str) {
    thumbs::com_init();
    let dll = match unsafe { LoadLibraryW(&HSTRING::from(dll_path)) } {
        Ok(d) => d,
        Err(e) => return println!("cannot load {dll_path}: {e:?}"),
    };
    let files: Vec<PathBuf> = crate::files::list_media(Path::new(dir))
        .into_iter()
        .filter(|p| thumbs::RAW_EXT.contains(&thumbs::ext_of(p).as_str()))
        .take(count)
        .collect();
    let ours = fiv_provider(dll);
    let win: Option<IThumbnailProvider> = unsafe { CoCreateInstance(&CLSID_WIN, None, CLSCTX_INPROC_SERVER).ok() };
    println!("{dir}: {} RAW files, {cx}px", files.len());
    for (name, p) in [("fiv", &ours), ("windows", &win)] {
        let Some(p) = p else {
            println!("  {name}: provider not available");
            continue;
        };
        let (mut ok, mut total, mut first) = (0, 0.0f32, String::new());
        for (i, f) in files.iter().enumerate() {
            if let Some((hbm, ms)) = run(p, f, cx) {
                ok += 1;
                total += ms;
                let out = Path::new(out_dir).join(format!("{name}_{i}.png"));
                let dims = save(hbm, &out);
                if i == 0 {
                    first = format!("first: {} -> {dims}", f.file_name().unwrap().to_string_lossy());
                }
            }
        }
        println!("  {name:8} {ok}/{} ok, {:.1} ms avg   {first}", files.len(), if ok > 0 { total / ok as f32 } else { 0.0 });
    }
    unsafe {
        let _ = FreeLibrary(dll);
    }
}
