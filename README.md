# quickraw

Windows tools for photographers with big drives full of RAW photos and videos, written in Rust.

Download the latest build from [Releases](https://github.com/hiro2kqt/quickraw/releases) (unzip and run, no installer).

| Crate | What it is |
|---|---|
| [`file-manager`](file-manager) | Duplicate finder and drive cleaner. Scans a folder into SQLite (content hashes), shows duplicates and junk files in a local web UI, moves or deletes copies safely. One `.exe`, UI built in. |
| [`fiv`](fiv) | Fast photo viewer for JPEG and RAW (Sony ARW, Fuji RAF, DNG): instant next/previous, zoom, lossless rotate, crop. 1.7-3.8x faster to open than ImageGlass. |
| [`fiv-shell`](fiv-shell) | Explorer thumbnail provider (COM DLL) for `.arw`, `.raf`, `.dng`: Explorer shows RAW thumbnails from the embedded preview, 20-35% faster than Windows' built-in provider. |
| [`fiv-core`](fiv-core) | Shared code: RAW preview extraction (Sony ARW, Fuji RAF, DNG and other TIFF-based RAWs), reduced-size decoding through WIC, EXIF orientation and thumbnails. |

## Build

Needs Rust (stable) and, for the bundled SQLite in `file-manager`, a C compiler.
With the GNU toolchain (`x86_64-pc-windows-gnu`) MinGW-w64 gcc must be on `PATH`;
the MSVC toolchain works out of the box.

```powershell
cargo build --release
```

Outputs in `target\release\`: `file-manager.exe`, `fiv.exe`, `fiv_shell.dll`.

## file-manager

```powershell
file-manager.exe scan "D:\Photos"   # index a folder (re-run any time; unchanged files are not re-hashed)
file-manager.exe                    # open the UI at http://localhost:8765
```

`files.db` and the thumbnail cache live next to the exe (`FM_HOME` overrides; `FM_PORT` changes the port).

- **Duplicates**: byte-identical copies grouped, pick the copy to keep, approve, then move the others to `<drive>\_to_delete` (undoable) or delete them.
- **Duplicate folders**: every folder whose files also exist somewhere else, with how much of it is duplicate and where the other copies are. One click moves (undoable) or deletes all of that folder's duplicates; the copies elsewhere are kept and nothing outside the folder is touched.
- **Browse files**: folder tree with sizes, thumbnails, Explorer-style selection.
- **Junk files**: Capture One / Lightroom caches, macOS `._` files, temp and empty files, camera sidecars. Tick categories, press Clean.
- **Delete / D** deletes the selected photos and every identical copy. Each file is re-checked against the scan (size, mtime, content sample) right before deletion.

On first start the UI asks which folder or drive to scan; **Change folder** switches to another one and **Refresh DB** rescans the current one. The lists always show one folder at a time.

## fiv

A fast photo viewer (replaces ImageGlass for JPEG and RAW).

```powershell
fiv.exe "D:\Photos\DSC01234.ARW"
```

Each photo appears in steps: an existing thumbnail (Windows cache, Sony MPF preview or EXIF thumbnail),
then sharp at window size, then full size for zooming. The next and previous photos are loaded in the background,
so stepping through a folder is instant. Opening a photo is 1.7-3.8x faster than ImageGlass 9.6
(JPEG Fuji 583 vs 979 ms, JPEG Sony 340 vs 942, ARW 374 vs 1057, RAF 481 vs 1840, app start included).

Every feature is also a button on the toolbar (with its shortcut in the tooltip); in full screen the toolbar appears when the pointer reaches the top edge.

| Key / mouse | |
|---|---|
| ← → / PgUp PgDn / Space / Home End | previous / next / first / last photo in the folder |
| wheel, + − | zoom around the pointer |
| drag | pan |
| double-click, 0, 1 | fit / 100% |
| R, Shift+R | rotate 90°. JPEG: lossless (EXIF tag only), PNG/TIFF/WebP/BMP: rewritten. RAW files are never modified (view only) |
| C | crop: drag a box, pick Free/1:1/4:5/3:2/4:3/16:9, Enter saves `name_crop.jpg` next to the original, with the original's camera EXIF (orientation reset, new size). ARW crops use the full 24 MP sensor data |
| Full RAW (button) | shown for RAW files whose camera preview is small (Sony ARW: 1616 px): develops the full sensor data (about 1-3 s) and tone-matches it to the camera's JPEG look. Never automatic, so browsing stays fast |
| I | info bar (size, camera, lens, exposure, timings) |
| F / F11 / Enter | full screen; Esc leaves full screen, or closes |
| E | show the file in Explorer; Ctrl+Shift+C copies its path; Ctrl+O opens another photo |

Make it the default viewer (current user, no admin): `fiv\scripts\register-app.ps1` (next to `fiv.exe`),
then pick fiv in Settings > Apps > Default apps. Undo with `unregister-app.ps1`.

Developer commands: `--explorer-bench`, `--provider-bench`, `--decode-bench FILE`, `--raw-bench FILE OUTDIR`,
`--rotate FILE [ccw]`, `--crop FILE L T R B`, `--probe FILE`; env `FIV_TRACE=file`, `FIV_AUTOSTEP=N`.
The icon is drawn by `fiv/assets/make_icon.py` and embedded by `fiv/build.rs` (needs `windres`, part of MinGW, with the GNU toolchain).

## fiv-shell (Explorer thumbnails)

Copy `fiv_shell.dll` and the two scripts from `fiv-shell\scripts` into one install folder, e.g.

```
C:\Tools\fiv\shell\bin\fiv_shell.dll
C:\Tools\fiv\shell\register.ps1
C:\Tools\fiv\shell\unregister.ps1
```

then, in your own PowerShell (per-user, no admin rights needed):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File C:\Tools\fiv\shell\register.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File C:\Tools\fiv\shell\unregister.ps1   # undo
```

Windows runs thumbnail providers in a separate COM Surrogate process, so a failure cannot crash Explorer.
Files without a usable preview are handed to Windows' own Photo Thumbnail Provider.
Thumbnails already in Windows' cache stay until the cache is cleared (Disk Cleanup > Thumbnails).
