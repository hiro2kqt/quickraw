//! Preview loading on your own photos. Skipped unless FIV_SAMPLES is set:
//!
//!   $env:FIV_SAMPLES = 'G:\New folder'          # one or more folders, separated by ';'
//!   $env:FIV_SAMPLES_MAX = '300'                 # files per type (default 300, 0 = all)
//!   cargo test -p fiv-core --release --test real_photos -- --nocapture
//!
//! For every RAW (ARW, RAF, DNG, NEF, CR2) and JPEG found it checks that:
//!   * the embedded JPEG preview is found and is a complete JPEG;
//!   * reduced-size decoding works and keeps the aspect ratio (no crop);
//!   * the EXIF orientation is valid and swaps width/height when it should;
//!   * JPEG EXIF thumbnails decode when present;
//! and reports timings per type. Any failure is listed and fails the test.

use fiv_core::{raw, wic};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

const RAW: &[&str] = &["arw", "raf", "dng", "nef", "cr2"];
const JPG: &[&str] = &["jpg", "jpeg"];
const BOX: u32 = 256;

fn walk(dir: &Path, out: &mut BTreeMap<String, Vec<PathBuf>>, max: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out, max);
            continue;
        }
        let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
        let key = if RAW.contains(&ext.as_str()) || JPG.contains(&ext.as_str()) {
            if e.file_name().to_string_lossy().starts_with("._") { "._ (macOS)".to_string() } else { ext }
        } else {
            continue;
        };
        let v = out.entry(key).or_default();
        if max == 0 || v.len() < max {
            v.push(p);
        }
    }
}

/// Width and height from a JPEG header (no decoding).
fn jpeg_dims(j: &[u8]) -> Option<(u32, u32)> {
    image::ImageReader::new(Cursor::new(j)).with_guessed_format().ok()?.into_dimensions().ok()
}

fn head(path: &Path, n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    let got = File::open(path).and_then(|mut f| f.read(&mut b)).unwrap_or(0);
    b.truncate(got);
    b
}

/// Checks the scaled image against the source size, the box and the orientation.
fn check_fit(src: (u32, u32), img: &image::RgbaImage, orientation: Option<u16>) -> Result<(), String> {
    let (w, h) = src;
    let (iw, ih) = img.dimensions();
    let swapped = matches!(orientation, Some(5..=8));
    let (ew, eh) = if swapped { (h, w) } else { (w, h) };
    if iw.max(ih) > BOX {
        return Err(format!("{iw}x{ih} larger than {BOX}"));
    }
    let want = ew as f64 / eh as f64;
    let got = iw as f64 / ih as f64;
    // 1 px of rounding on the short side is fine
    let tol = 1.5 / iw.min(ih) as f64 * want.max(1.0);
    if (want - got).abs() / want > tol.max(0.01) {
        return Err(format!("aspect changed: source {ew}x{eh}, thumbnail {iw}x{ih}"));
    }
    if iw.max(ih) != BOX.min(ew.max(eh)) {
        return Err(format!("does not fill the box: source {ew}x{eh}, thumbnail {iw}x{ih}"));
    }
    Ok(())
}

#[derive(Default)]
struct Stat {
    files: usize,
    ok: usize,
    ms: Vec<f64>,
    preview_px: Vec<u32>,
    exif_thumbs: usize,
    rotated: usize,
    full_decodes: usize,
}

#[test]
fn real_photos() {
    let Ok(dirs) = std::env::var("FIV_SAMPLES") else {
        eprintln!("FIV_SAMPLES not set: skipping the real-photo test");
        return;
    };
    let max: usize = std::env::var("FIV_SAMPLES_MAX").ok().and_then(|v| v.parse().ok()).unwrap_or(300);
    wic::init_com();
    let mut files = BTreeMap::new();
    for d in dirs.split(';').filter(|d| !d.is_empty()) {
        walk(Path::new(d), &mut files, max);
    }
    let mut stats: BTreeMap<String, Stat> = BTreeMap::new();
    let mut failures: Vec<String> = vec![];

    for (kind, list) in &files {
        for path in list {
            let st = stats.entry(kind.clone()).or_default();
            st.files += 1;
            let fail = |why: String| format!("{}: {why}", path.display());
            let t = Instant::now();
            let res: Result<(), String> = (|| {
                if kind.starts_with("._") {
                    // AppleDouble files only look like photos: they must be rejected quietly
                    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                    let mut f = File::open(path).map_err(|e| e.to_string())?;
                    return match raw::preview(&mut f, size) {
                        None => Ok(()),
                        Some(_) => Err("._ file produced a preview".into()),
                    };
                }
                let h = head(path, 256 * 1024);
                if RAW.contains(&kind.as_str()) {
                    if !raw::is_supported_raw(&h) {
                        return Err("not recognised as a RAW we support".into());
                    }
                    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
                    let mut f = File::open(path).map_err(|e| e.to_string())?;
                    let p = raw::preview(&mut f, size).ok_or("no embedded preview found")?;
                    if !p.starts_with(&[0xFF, 0xD8]) {
                        return Err("preview does not start like a JPEG".into());
                    }
                    // the end-of-image marker must be near the end (DNG strips may carry some padding after it)
                    if !p[p.len().saturating_sub(4096)..].windows(2).any(|w| w == [0xFF, 0xD9]) {
                        return Err(format!("preview looks truncated ({} bytes, no end marker)", p.len()));
                    }
                    // every 10th file: decode the whole preview at full size, so truncation cannot hide
                    if st.files % 10 == 1 {
                        image::load_from_memory_with_format(&p, image::ImageFormat::Jpeg)
                            .map_err(|e| format!("full-size decode of the preview failed: {e}"))?;
                        st.full_decodes += 1;
                    }
                    let src = jpeg_dims(&p).ok_or("preview header unreadable")?;
                    st.preview_px.push(src.0.max(src.1));
                    let o = if kind == "raf" { wic::jpeg_orientation(&p) } else { wic::tiff_orientation(&h).or_else(|| wic::jpeg_orientation(&p)) };
                    if let Some(v) = o {
                        if !(1..=8).contains(&v) {
                            return Err(format!("invalid orientation {v}"));
                        }
                    }
                    let img = wic::decode_bytes(&p, BOX).ok_or("reduced-size decode failed")?;
                    let img = wic::orient(img, o);
                    if matches!(o, Some(5..=8)) {
                        st.rotated += 1;
                    }
                    check_fit(src, &img, o)
                } else {
                    let all = std::fs::read(path).map_err(|e| e.to_string())?;
                    let src = jpeg_dims(&all).ok_or("JPEG header unreadable")?;
                    let o = wic::jpeg_orientation(&h);
                    if let Some(v) = o {
                        if !(1..=8).contains(&v) {
                            return Err(format!("invalid orientation {v}"));
                        }
                    }
                    if let Some(t) = wic::exif_thumbnail(&h) {
                        wic::decode_bytes(t, 512).ok_or("EXIF thumbnail present but does not decode")?;
                        st.exif_thumbs += 1;
                    }
                    let img = wic::decode_file(path, BOX).ok_or("reduced-size decode failed")?;
                    let img = wic::orient(img, o);
                    if matches!(o, Some(5..=8)) {
                        st.rotated += 1;
                    }
                    check_fit(src, &img, o)
                }
            })();
            st.ms.push(t.elapsed().as_secs_f64() * 1000.0);
            match res {
                Ok(()) => st.ok += 1,
                Err(e) => failures.push(fail(e)),
            }
        }
    }

    println!("\n{:<12} {:>6} {:>6} {:>9} {:>9} {:>9} {:>12} {:>8} {:>8} {:>6}", "type", "files", "ok", "avg ms", "p95 ms", "max ms", "preview px", "EXIFthm", "rotated", "full");
    for (k, s) in &stats {
        let mut ms = s.ms.clone();
        ms.sort_by(|a, b| a.total_cmp(b));
        let avg = ms.iter().sum::<f64>() / ms.len().max(1) as f64;
        let p95 = ms.get(((ms.len() as f64 * 0.95) as usize).min(ms.len().saturating_sub(1))).copied().unwrap_or(0.0);
        let px = if s.preview_px.is_empty() {
            "-".to_string()
        } else {
            format!("{}-{}", s.preview_px.iter().min().unwrap(), s.preview_px.iter().max().unwrap())
        };
        println!(
            "{:<12} {:>6} {:>6} {:>9.1} {:>9.1} {:>9.1} {:>12} {:>8} {:>8} {:>6}",
            k, s.files, s.ok, avg, p95, ms.last().copied().unwrap_or(0.0), px, s.exif_thumbs, s.rotated, s.full_decodes
        );
    }
    if !failures.is_empty() {
        println!("\n{} failure(s):", failures.len());
        for f in failures.iter().take(40) {
            println!("  {f}");
        }
    }
    assert!(failures.is_empty(), "{} file(s) failed, see the list above", failures.len());
}
