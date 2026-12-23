//! Native "Select folder" dialog, opened by the UI's Choose folder button.

use windows::core::Result;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// Show the folder picker on top of the browser window. `None` if cancelled.
pub fn folder() -> Option<String> {
    // a dialog needs a single-threaded apartment of its own: run it on a fresh thread
    std::thread::spawn(|| unsafe { show().ok().flatten() }).join().ok().flatten()
}

unsafe fn show() -> Result<Option<String>> {
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    dlg.SetOptions(dlg.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)?;
    dlg.SetTitle(windows::core::w!("Choose the folder or drive to scan"))?;
    // the browser tab that asked is the foreground window: own the dialog by it so it opens in front
    if dlg.Show(GetForegroundWindow()).is_err() {
        return Ok(None); // cancelled
    }
    let item = dlg.GetResult()?;
    let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0 as _));
    Ok(s)
}
