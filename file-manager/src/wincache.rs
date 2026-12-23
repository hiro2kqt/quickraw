//! Windows' thumbnail cache (the thumbcache_*.db files Explorer keeps).
//!
//! Clearing goes through the same cleaner Disk Cleanup uses for "Thumbnails"
//! (registered under VolumeCaches\Thumbnail Cache), so Explorer does not have
//! to be restarted and Windows rebuilds thumbnails as folders are opened again.

use crate::db::Res;
use serde_json::{json, Value};
use std::path::PathBuf;
use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{CLSIDFromString, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ};
use windows::Win32::UI::LegacyWindowsEnvironmentFeatures::{IEmptyVolumeCache, EMPTY_VOLUME_CACHE_FLAGS};

const CLEANER_KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VolumeCaches\\Thumbnail Cache");

fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Explorer"))
}

/// Total size and number of thumbcache_*.db files.
pub fn size() -> (u64, usize) {
    let Some(dir) = cache_dir() else { return (0, 0) };
    let Ok(rd) = std::fs::read_dir(dir) else { return (0, 0) };
    rd.flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.starts_with("thumbcache_") && n.ends_with(".db")
        })
        .fold((0, 0), |(b, n), e| (b + e.metadata().map(|m| m.len()).unwrap_or(0), n + 1))
}

/// The system drive root the cache lives on, e.g. "C:\".
fn volume() -> Vec<u16> {
    let d = cache_dir().map(|p| p.to_string_lossy().chars().take(2).collect::<String>()).unwrap_or_else(|| "C:".into());
    format!("{d}\\").encode_utf16().chain(Some(0)).collect()
}

/// Open the cleaner Disk Cleanup uses for thumbnails. Runs `f` with it and its registry key.
fn with_cleaner<T>(f: impl FnOnce(&IEmptyVolumeCache, HKEY, &[u16]) -> Res<T>) -> Res<T> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, CLEANER_KEY, 0, KEY_READ, &mut key) != ERROR_SUCCESS {
            return Err("Disk Cleanup's thumbnail cleaner is not registered on this PC".into());
        }
        let mut buf = [0u16; 64];
        let mut len = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(key, PCWSTR::null(), None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len)) == ERROR_SUCCESS;
        let res = if !ok {
            Err("cannot read the thumbnail cleaner's CLSID".into())
        } else {
            match CLSIDFromString(PCWSTR(buf.as_ptr())) {
                Ok::<GUID, _>(clsid) => match CoCreateInstance::<_, IEmptyVolumeCache>(&clsid, None, CLSCTX_INPROC_SERVER) {
                    Ok(c) => f(&c, key, &volume()),
                    Err(e) => Err(format!("cannot start the thumbnail cleaner: {e}").into()),
                },
                Err(e) => Err(format!("bad CLSID: {e}").into()),
            }
        };
        let _ = RegCloseKey(key);
        res
    }
}

unsafe fn init(c: &IEmptyVolumeCache, key: HKEY, vol: &[u16]) -> Res<()> {
    let (mut name, mut desc) = (PWSTR::null(), PWSTR::null());
    let mut flags = EMPTY_VOLUME_CACHE_FLAGS(0);
    let r = c.Initialize(key, PCWSTR(vol.as_ptr()), &mut name, &mut desc, &mut flags);
    for p in [name, desc] {
        if !p.is_null() {
            CoTaskMemFree(Some(p.0 as *const _));
        }
    }
    r.map_err(|e| format!("thumbnail cleaner: {e}").into())
}

/// Size of the cache and how much the cleaner says it can free (nothing is deleted).
pub fn status() -> Res<Value> {
    let (bytes, files) = size();
    let freeable = with_cleaner(|c, key, vol| unsafe {
        init(c, key, vol)?;
        let mut used = 0u64;
        c.GetSpaceUsed(&mut used, None).map_err(|e| format!("GetSpaceUsed: {e}"))?;
        Ok(used)
    });
    Ok(json!({
        "bytes": bytes, "files": files,
        "freeable": freeable.as_ref().ok(),
        "error": freeable.err().map(|e| e.to_string()),
        "dir": cache_dir().map(|d| d.display().to_string()),
    }))
}

/// Clear Windows' thumbnail cache, exactly like Disk Cleanup > Thumbnails.
pub fn clear() -> Res<Value> {
    let (before, _) = size();
    with_cleaner(|c, key, vol| unsafe {
        init(c, key, vol)?;
        c.Purge(u64::MAX, None).map_err(|e| format!("Purge: {e}"))?;
        Ok(())
    })?;
    let (after, files) = size();
    Ok(json!({"before": before, "after": after, "freed": before.saturating_sub(after), "files": files}))
}
