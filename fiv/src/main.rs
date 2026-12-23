//! fiv - fast image viewer.
//!
//!   fiv.exe PHOTO                            open a photo (←/→ walk through its folder)
//!   fiv.exe FOLDER                           open the first photo of a folder
//!
//! Developer commands (see README): --explorer-bench, --provider-bench, --decode-bench,
//! --rotate, --crop, --probe; environment FIV_TRACE=file, FIV_AUTOSTEP=N.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod decode;
mod edit;
mod files;
mod loader;
mod provbench;
mod rawdev;
mod thumbs;
mod viewer;

use std::path::PathBuf;
use std::time::Instant;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        Some("--provider-bench") => {
            // fiv.exe --provider-bench DLL FOLDER [COUNT] [SIZE] [OUTDIR]
            let count = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(20);
            let size = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(256);
            let out = args.get(5).cloned().unwrap_or_else(|| ".".into());
            if let (Some(dll), Some(dir)) = (args.get(1), args.get(2)) {
                provbench::bench(dll, dir, count, size, &out);
            }
            return Ok(());
        }
        Some("--explorer-bench") => {
            // fiv.exe --explorer-bench FOLDER [COUNT] [SIZE]: force re-extraction like Explorer's refresh
            thumbs::com_init();
            let count = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20);
            let size = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(256);
            if let Some(dir) = args.get(1) {
                let files: Vec<PathBuf> = files::list_media(std::path::Path::new(dir))
                    .into_iter()
                    .filter(|p| thumbs::RAW_EXT.contains(&thumbs::ext_of(p).as_str()))
                    .take(count)
                    .collect();
                let (mut ok, mut total, mut dims) = (0, 0.0f32, String::new());
                for f in &files {
                    if let Some((ms, w, h)) = thumbs::force_extract(f, size) {
                        ok += 1;
                        total += ms;
                        if dims.is_empty() {
                            dims = format!("{w}x{h}");
                        }
                    }
                }
                println!("{dir}\n  {ok}/{} extracted at {size}px, {:.1} ms avg per file, e.g. {dims}", files.len(), total / ok.max(1) as f32);
            }
            return Ok(());
        }
        Some("--decode-bench") => {
            // fiv.exe --decode-bench FILE: time each decode step (run twice: disk cold, then warm)
            thumbs::com_init();
            if let Some(f) = args.get(1) {
                let p = std::path::Path::new(f);
                for round in ["first", "again"] {
                    let t = Instant::now();
                    let bytes = std::fs::read(p).map(|b| b.len()).unwrap_or(0);
                    let read = t.elapsed().as_secs_f64() * 1000.0;
                    let mut line = format!("{round:6} read {bytes} B {read:.0} ms");
                    for max in [1024u32, 1536, 2048, u32::MAX] {
                        let t = Instant::now();
                        let r = fiv_core::wic::decode_file_sized(p, max);
                        let ms = t.elapsed().as_secs_f64() * 1000.0;
                        let dims = r.map(|(i, _)| format!("{}x{}", i.width(), i.height())).unwrap_or_default();
                        line += &format!(" | max {} -> {dims} {ms:.0} ms", if max == u32::MAX { "full".into() } else { max.to_string() });
                    }
                    println!("{line}");
                }
            }
            return Ok(());
        }
        Some("--raw-bench") => {
            // fiv.exe --raw-bench FILE OUT_DIR: time a full RAW develop, save it next to the camera preview
            thumbs::com_init();
            if let (Some(f), Some(out)) = (args.get(1), args.get(2)) {
                let p = std::path::Path::new(f);
                let t = Instant::now();
                let dev = decode::decode_raw_full(p).map(|d| edit::to_image(&d.img));
                let ms = t.elapsed().as_millis();
                match dev {
                    Some(img) => {
                        println!("developed {}x{} in {ms} ms", img.width(), img.height());
                        let _ = img.save(std::path::Path::new(out).join("raw_full.png"));
                    }
                    None => println!("develop failed after {ms} ms"),
                }
                if let Some(d) = decode::decode(p, u32::MAX) {
                    let _ = edit::to_image(&d.img).save(std::path::Path::new(out).join("raw_preview.png"));
                    println!("camera preview {}x{}", d.full.0, d.full.1);
                }
            }
            return Ok(());
        }
        Some("--rotate") => {
            // fiv.exe --rotate FILE [ccw]: rotate 90 degrees and save, like R in the viewer
            thumbs::com_init();
            if let Some(f) = args.get(1) {
                println!("{:?}", edit::rotate_file(std::path::Path::new(f), args.get(2).map_or(true, |a| a != "ccw")));
            }
            return Ok(());
        }
        Some("--crop") => {
            // fiv.exe --crop FILE L T R B (fractions): save a cropped copy, like Enter in crop mode
            thumbs::com_init();
            let r: Vec<f32> = args[2..].iter().filter_map(|a| a.parse().ok()).collect();
            if let (Some(f), [l, t, rr, b]) = (args.get(1), r.as_slice()) {
                println!("{:?}", edit::crop_save(std::path::Path::new(f), 0, [*l, *t, *rr, *b]));
            }
            return Ok(());
        }
        Some("--probe") => {
            thumbs::com_init();
            for f in &args[1..] {
                println!("{f}:\n  cache: {}\n  handler: {}", thumbs::probe_cache(std::path::Path::new(f), 256), thumbs::probe_handler(std::path::Path::new(f)));
                println!("  props: {}", thumbs::probe_props(std::path::Path::new(f)));
            }
            return Ok(());
        }
        _ => {}
    }
    let started = Instant::now();
    trace(started, "main");
    // a folder opens its first photo
    let start = args.first().map(PathBuf::from).and_then(|p| if p.is_dir() { files::list_images(&p).into_iter().next() } else { Some(p) });
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_icon(window_icon())
            .with_inner_size([1400.0, 900.0])
            .with_min_inner_size([320.0, 240.0])
            .with_title("fiv")
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "fiv",
        options,
        Box::new(move |cc| {
            trace(started, "window created");
            cc.egui_ctx.set_visuals(eframe::egui::Visuals::dark());
            let mut v = viewer::Viewer::new(&cc.egui_ctx, started);
            if let Some(p) = start {
                v.open(&cc.egui_ctx, &p);
            }
            trace(started, "photo opened (folder listed)");
            Ok(Box::new(App(v)))
        }),
    )
}

struct App(viewer::Viewer);

impl eframe::App for App {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        self.0.ui(ctx);
    }
}

/// Developer timing: with FIV_TRACE=path set, append "ms since start  event" lines to that file.
pub fn trace(started: Instant, what: &str) {
    if let Ok(p) = std::env::var("FIV_TRACE") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{:8.1} ms  {what}", started.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

/// The window / taskbar icon (the same artwork as the .exe icon).
fn window_icon() -> std::sync::Arc<eframe::egui::IconData> {
    let img = image::load_from_memory(include_bytes!("../assets/fiv.png")).map(|i| i.to_rgba8()).ok();
    std::sync::Arc::new(match img {
        Some(i) => eframe::egui::IconData { width: i.width(), height: i.height(), rgba: i.into_raw() },
        None => eframe::egui::IconData::default(),
    })
}

/// Show a file selected in File Explorer.
pub fn reveal(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", path.display())).spawn();
}
