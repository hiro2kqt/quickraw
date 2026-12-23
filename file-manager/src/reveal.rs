//! "Open in location": show files selected in File Explorer.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;

#[link(name = "shell32")]
extern "system" {
    fn SHParseDisplayName(name: *const u16, bc: *mut c_void, pidl: *mut *mut c_void, sfgao_in: u32, sfgao_out: *mut u32) -> i32;
    fn ILFindLastID(pidl: *const c_void) -> *mut c_void;
    fn SHOpenFolderAndSelectItems(folder: *const c_void, n: u32, items: *const *const c_void, flags: u32) -> i32;
    fn ShellExecuteW(hwnd: *mut c_void, op: *const u16, file: *const u16, params: *const u16, dir: *const u16, show: i32) -> isize;
}
#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
    fn CoTaskMemFree(p: *mut c_void);
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

fn explorer_select(path: &str) {
    // raw_arg keeps the quoting exactly as Explorer expects: /select,"C:\a b\c.jpg"
    let _ = Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
}

/// Open File Explorer with the given files selected: one window per folder, at most 5.
/// Returns the number of windows opened.
pub fn reveal_many(paths: &[String]) -> usize {
    let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for p in paths {
        by.entry(crate::db::dirname(p)).or_default().push(p);
    }
    if paths.len() == 1 {
        explorer_select(&paths[0]);
        return 1;
    }
    unsafe {
        CoInitializeEx(std::ptr::null_mut(), 0x2); // COINIT_APARTMENTTHREADED
        for (folder, items) in by.iter().take(5) {
            let mut pf: *mut c_void = std::ptr::null_mut();
            if SHParseDisplayName(wide(folder).as_ptr(), std::ptr::null_mut(), &mut pf, 0, std::ptr::null_mut()) != 0 {
                explorer_select(items[0]);
                continue;
            }
            let mut kids = vec![];
            for it in items {
                let mut pi: *mut c_void = std::ptr::null_mut();
                if SHParseDisplayName(wide(it).as_ptr(), std::ptr::null_mut(), &mut pi, 0, std::ptr::null_mut()) == 0 {
                    kids.push(pi);
                }
            }
            let rel: Vec<*const c_void> = kids.iter().map(|k| ILFindLastID(*k) as *const c_void).collect();
            if SHOpenFolderAndSelectItems(pf, rel.len() as u32, rel.as_ptr(), 0) != 0 {
                explorer_select(items[0]);
            }
            for k in kids {
                CoTaskMemFree(k);
            }
            CoTaskMemFree(pf);
        }
    }
    by.len().min(5)
}

/// Open a folder itself in File Explorer. Only existing directories are accepted.
pub fn open_folder(path: &str) -> bool {
    if !std::path::Path::new(path).is_dir() {
        return false;
    }
    unsafe {
        CoInitializeEx(std::ptr::null_mut(), 0x2);
        let r = ShellExecuteW(std::ptr::null_mut(), wide("explore").as_ptr(), wide(path).as_ptr(), std::ptr::null(), std::ptr::null(), 1);
        r > 32
    }
}
