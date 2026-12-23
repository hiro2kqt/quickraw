//! The image viewer: one photo at a time, the folder's other photos one key away.
//!
//! Each photo appears in up to three steps - an existing thumbnail (instant),
//! a sharp window-sized version, then everything the file has for zooming -
//! and the next/previous photos are prepared in the background.

use crate::decode::Decoded;
use crate::edit;
use crate::files;
use crate::loader::{Job, Level, Loader};
use eframe::egui::{
    self, epaint::Vertex, pos2, vec2, Align2, Color32, ColorImage, CursorIcon, FontId, ImageData, Key, Mesh, Pos2, Rect, Sense,
    Stroke, TextureHandle, TextureOptions, Vec2,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const AHEAD: usize = 3;
const BEHIND: usize = 2;
const BG: Color32 = Color32::from_rgb(18, 18, 18);

#[derive(Default)]
struct Slot {
    quick: Option<Arc<ColorImage>>,
    screen: Option<Arc<ColorImage>>,
    full: Option<Arc<ColorImage>>,
    /// full RAW development (cameras with small previews)
    raw: Option<Arc<ColorImage>>,
    /// size of the best source (after EXIF rotation)
    dims: Option<(u32, u32)>,
    /// size of the camera's embedded preview, for RAW files
    preview_dims: Option<(u32, u32)>,
    kind: &'static str,
    exif: Option<String>,
    tried: HashSet<Level>,
}

impl Slot {
    fn best(&self) -> Option<(Level, &Arc<ColorImage>)> {
        self.raw
            .as_ref()
            .map(|i| (Level::Raw, i))
            .or(self.full.as_ref().map(|i| (Level::Full, i)))
            .or(self.screen.as_ref().map(|i| (Level::Screen, i)))
            .or(self.quick.as_ref().map(|i| (Level::Quick, i)))
    }
    fn failed(&self) -> bool {
        self.tried.contains(&Level::Screen) && self.screen.is_none() && self.full.is_none()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Prev,
    Next,
    First,
    Last,
    Fit,
    Actual,
    ZoomIn,
    ZoomOut,
    RotateLeft,
    RotateRight,
    Crop,
    Info,
    Fullscreen,
    Reveal,
    CopyPath,
    Open,
    FullRaw,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    New(Pos2),
    Move,
    Edges { l: bool, t: bool, r: bool, b: bool },
}

/// Crop mode: the selection as fractions [left, top, right, bottom] of the displayed photo.
struct Crop {
    r: [f32; 4],
    /// width / height in displayed pixels; None = free
    aspect: Option<f32>,
    /// what is being dragged, the selection when it started, where the pointer started
    drag: Option<(Drag, [f32; 4], Pos2)>,
}

const ASPECTS: [(&str, Option<f32>); 6] =
    [("Free", None), ("1:1", Some(1.0)), ("4:5", Some(0.8)), ("3:2", Some(1.5)), ("4:3", Some(4.0 / 3.0)), ("16:9", Some(16.0 / 9.0))];

struct Shown {
    path: PathBuf,
    level: Level,
    tex: TextureHandle,
}

/// Timings of the current photo, for the info bar.
#[derive(Default)]
struct Timing {
    since: Option<Instant>,
    first: Option<Duration>,
    sharp: Option<Duration>,
}

pub struct Viewer {
    files: Vec<PathBuf>,
    idx: usize,
    slots: HashMap<PathBuf, Slot>,
    shown: Option<Shown>,
    loader: Loader,
    /// None = fit to window; Some(s) = s screen pixels per image pixel
    zoom: Option<f32>,
    /// image centre relative to the window centre, in points
    offset: Vec2,
    /// view rotation in quarter turns clockwise (not saved)
    rot: u8,
    info: bool,
    screen_px: u32,
    planned: Option<(usize, u32, usize)>,
    timing: Timing,
    startup: Option<Duration>,
    started: Instant,
    message: Option<(String, Instant)>,
    crop: Option<Crop>,
    last_scale: f32,
    /// the "Full RAW" button was pressed for the current photo
    raw_wanted: bool,
}

fn round_up(px: f32) -> u32 {
    // window size buckets, so resizing does not reload everything
    (((px / 512.0).ceil() as u32).max(2) * 512).min(8192)
}

impl Viewer {
    pub fn new(ctx: &egui::Context, started: Instant) -> Self {
        Viewer {
            files: vec![],
            idx: 0,
            slots: HashMap::new(),
            shown: None,
            loader: Loader::new(3, ctx.clone()),
            zoom: None,
            offset: Vec2::ZERO,
            rot: 0,
            info: true,
            screen_px: 2048,
            planned: None,
            timing: Timing::default(),
            startup: None,
            started,
            message: None,
            crop: None,
            last_scale: 1.0,
            raw_wanted: false,
        }
    }

    /// Open a photo; its folder becomes the list ←/→ walks through.
    pub fn open(&mut self, ctx: &egui::Context, path: &Path) {
        let path = path.to_path_buf();
        // start decoding before listing the folder: the first pixel matters most
        self.files = vec![path.clone()];
        self.idx = 0;
        self.go(ctx, 0);
        self.plan(true);
        if let Some(dir) = path.parent() {
            let mut list = files::list_images(dir);
            if !list.contains(&path) {
                list.push(path.clone());
            }
            self.idx = list.iter().position(|p| *p == path).unwrap_or(0);
            self.files = list;
            self.plan(true);
        }
        self.title(ctx);
    }

    fn current(&self) -> Option<&PathBuf> {
        self.files.get(self.idx)
    }

    fn go(&mut self, ctx: &egui::Context, idx: usize) {
        if self.files.is_empty() {
            return;
        }
        self.idx = idx.min(self.files.len() - 1);
        self.raw_wanted = false;
        self.zoom = None;
        self.offset = Vec2::ZERO;
        self.rot = 0;
        self.timing = Timing { since: Some(Instant::now()), ..Default::default() };
        self.title(ctx);
    }

    fn step(&mut self, ctx: &egui::Context, d: isize) {
        if self.files.is_empty() {
            return;
        }
        let n = self.files.len() as isize;
        let i = (self.idx as isize + d).clamp(0, n - 1) as usize;
        if i != self.idx {
            self.go(ctx, i);
        }
    }

    fn title(&self, ctx: &egui::Context) {
        let t = match self.current() {
            Some(p) => format!("{}  ({}/{}) — fiv", p.file_name().unwrap_or_default().to_string_lossy(), self.idx + 1, self.files.len()),
            None => "fiv".into(),
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(t));
    }

    /// Queue work: current photo first, then the neighbours, then full size for zooming.
    fn plan(&mut self, force: bool) {
        let key = (self.idx, self.screen_px, self.files.len());
        if !force && self.planned == Some(key) {
            return;
        }
        self.planned = Some(key);
        let n = self.files.len();
        if n == 0 {
            return;
        }
        let mut jobs = vec![];
        let want = |jobs: &mut Vec<Job>, slots: &HashMap<PathBuf, Slot>, path: &PathBuf, level: Level, max: u32| {
            if !slots.get(path).is_some_and(|s| s.tried.contains(&level)) {
                jobs.push(Job { path: path.clone(), level, max });
            }
        };
        let cur = self.files[self.idx].clone();
        want(&mut jobs, &self.slots, &cur, Level::Quick, 0);
        // one read at a time on the current file: the small quick read first, then the big decode
        if !self.slots.get(&cur).is_some_and(|s| s.tried.contains(&Level::Quick)) {
            self.loader.set_queue(jobs);
            return;
        }
        want(&mut jobs, &self.slots, &cur, Level::Screen, self.screen_px);
        // the current photo gets the disk to itself until it is sharp (HDDs hate parallel reads);
        // receive() plans again as soon as it is
        let cur_sharp = self.slots.get(&cur).is_some_and(|s| s.tried.contains(&Level::Screen));
        if !cur_sharp {
            self.loader.set_queue(jobs);
            return;
        }
        let order: Vec<isize> = vec![1, -1, 2, 3, -2];
        for d in order {
            let i = self.idx as isize + d;
            if i >= 0 && (i as usize) < n {
                let p = self.files[i as usize].clone();
                want(&mut jobs, &self.slots, &p, Level::Screen, self.screen_px);
            }
        }
        // full size only when it is bigger than the window version
        let needs_full = self.slots.get(&cur).and_then(|s| s.dims).map_or(true, |(w, h)| w.max(h) > self.screen_px);
        if needs_full {
            want(&mut jobs, &self.slots, &cur, Level::Full, u32::MAX);
        }
        // the whole sensor, only when asked for with the "Full RAW" button
        if self.raw_wanted && crate::decode::needs_full_raw(&cur, self.slots.get(&cur).and_then(|s| s.preview_dims)) {
            want(&mut jobs, &self.slots, &cur, Level::Raw, u32::MAX);
        }
        self.loader.set_queue(jobs);
        // forget photos far away; keep full-size pixels only for the current one
        let keep: HashSet<&PathBuf> =
            self.files[self.idx.saturating_sub(BEHIND)..(self.idx + AHEAD + 1).min(n)].iter().collect();
        self.slots.retain(|p, _| keep.contains(p));
        for (p, s) in self.slots.iter_mut() {
            if *p != cur && s.full.take().is_some() {
                s.tried.remove(&Level::Full);
            }
            if *p != cur && s.raw.take().is_some() {
                s.tried.remove(&Level::Raw);
            }
        }
    }

    fn receive(&mut self) {
        let mut replan = false;
        while let Ok(d) = self.loader.rx.try_recv() {
            let is_cur = self.current() == Some(&d.path);
            let near = self.files.iter().skip(self.idx.saturating_sub(BEHIND)).take(BEHIND + AHEAD + 1).any(|p| *p == d.path);
            if !near {
                continue;
            }
            let slot = self.slots.entry(d.path.clone()).or_default();
            slot.tried.insert(d.level);
            replan |= is_cur && d.level == Level::Quick;
            if let Some(Decoded { img, full, kind }) = d.result {
                let img = Arc::new(img);
                match d.level {
                    Level::Quick => slot.quick = Some(img),
                    Level::Screen => {
                        slot.screen = Some(img);
                        if slot.raw.is_none() {
                            slot.dims = Some(full);
                        }
                        slot.preview_dims = Some(full);
                        slot.kind = kind;
                        slot.exif = d.exif;
                        replan |= is_cur;
                    }
                    Level::Full => {
                        slot.full = Some(img);
                        if slot.raw.is_none() {
                            slot.dims = Some(full);
                        }
                    }
                    Level::Raw => {
                        // keep the photo the same size on screen: zoom is relative to the pixels shown
                        if is_cur {
                            if let (Some(z), Some((ow, oh))) = (self.zoom, slot.dims) {
                                self.zoom = Some(z * ow.max(oh) as f32 / full.0.max(full.1) as f32);
                            }
                        }
                        slot.raw = Some(img);
                        slot.dims = Some(full);
                        slot.kind = kind;
                    }
                }
            }
            let _ = d.ms;
        }
        if replan {
            self.plan(true);
        }
    }

    fn texture(&mut self, ctx: &egui::Context) -> Option<(Level, TextureHandle)> {
        let path = self.current()?.clone();
        let (level, img) = {
            let slot = self.slots.get(&path)?;
            let (l, i) = slot.best()?;
            (l, i.clone())
        };
        let stale = self.shown.as_ref().map_or(true, |s| s.path != path || s.level != level);
        if stale {
            let opts = TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..TextureOptions::LINEAR };
            let tex = ctx.load_texture(path.to_string_lossy(), ImageData::Color(img), opts);
            self.shown = Some(Shown { path: path.clone(), level, tex });
            let since = self.timing.since.map(|t| t.elapsed());
            crate::trace(self.started, &format!("texture {level:?}"));
            if self.timing.first.is_none() {
                self.timing.first = since;
                if self.startup.is_none() {
                    self.startup = Some(self.started.elapsed());
                }
            }
            if level >= Level::Screen && self.timing.sharp.is_none() {
                self.timing.sharp = since;
            }
        }
        self.shown.as_ref().filter(|s| s.path == path).map(|s| (s.level, s.tex.clone()))
    }

    fn flash(&mut self, s: impl Into<String>) {
        self.message = Some((s.into(), Instant::now()));
    }

    /// Size of the photo as displayed (pixels of the best source, rotated by the view).
    fn display_dims(&self, tex: &TextureHandle) -> Vec2 {
        let (w, h) = self
            .current()
            .and_then(|p| self.slots.get(p))
            .and_then(|s| s.dims)
            .map(|(w, h)| (w as f32, h as f32))
            .unwrap_or((tex.size()[0] as f32, tex.size()[1] as f32));
        if self.rot % 2 == 1 { vec2(h, w) } else { vec2(w, h) }
    }

    fn fit_scale(&self, dims: Vec2, area: Rect, ppp: f32) -> f32 {
        ((area.width() * ppp) / dims.x).min((area.height() * ppp) / dims.y).min(1.0)
    }

    fn zoom_at(&mut self, new_scale: f32, old_scale: f32, at: Pos2, center: Pos2) {
        let new_scale = new_scale.clamp(0.02, 32.0);
        let k = new_scale / old_scale;
        let rel = at - center;
        self.offset = rel - (rel - self.offset) * k;
        self.zoom = Some(new_scale);
    }

    pub fn ui(&mut self, ctx: &egui::Context) {
        if self.startup.is_none() && self.timing.first.is_none() {
            crate::trace(self.started, "frame");
        }
        self.receive();
        let ppp = ctx.pixels_per_point();
        let screen = ctx.screen_rect();
        let px = round_up(screen.width().max(screen.height()) * ppp);
        if px != self.screen_px {
            self.screen_px = px;
        }
        self.plan(false);
        self.keys(ctx);
        self.toolbar(ctx);

        egui::CentralPanel::default().frame(egui::Frame::default().fill(BG)).show(ctx, |ui| {
            let area = ui.max_rect();
            let resp = ui.allocate_rect(area, Sense::click_and_drag());
            let center = area.center();
            let Some((level, tex)) = self.texture(ctx) else {
                let msg = match self.current() {
                    None => "Open a photo (Ctrl+O) or drop one here".to_string(),
                    Some(p) if self.slots.get(p).is_some_and(|s| s.failed()) => {
                        format!("Cannot open {}", p.file_name().unwrap_or_default().to_string_lossy())
                    }
                    Some(_) => String::new(),
                };
                ui.painter().text(center, Align2::CENTER_CENTER, msg, FontId::proportional(16.0), Color32::from_gray(150));
                return;
            };
            let dims = self.display_dims(&tex);
            let fit = self.fit_scale(dims, area, ppp);
            let scale = self.zoom.unwrap_or(fit);

            // mouse: wheel zooms around the pointer, drag pans, double-click toggles fit / 100%
            let (wheel, pinch, hover) = ctx.input(|i| (i.raw_scroll_delta.y, i.zoom_delta(), i.pointer.hover_pos()));
            let cropping = self.crop.is_some();
            if cropping {
                self.zoom = None;
                self.offset = Vec2::ZERO;
            }
            if let Some(at) = hover.filter(|p| area.contains(*p) && !cropping) {
                let mut f = pinch;
                if wheel != 0.0 {
                    f *= 1.0025f32.powf(wheel);
                }
                if (f - 1.0).abs() > 1e-4 {
                    self.zoom_at(scale * f, scale, at, center);
                }
            }
            if cropping {
                // the mouse belongs to the crop selection
            } else if resp.double_clicked() {
                if self.zoom.is_some() {
                    self.zoom = None;
                    self.offset = Vec2::ZERO;
                } else {
                    let at = resp.interact_pointer_pos().unwrap_or(center);
                    self.zoom_at(1.0, scale, at, center);
                }
            } else if resp.dragged() {
                if self.zoom.is_none() {
                    self.zoom = Some(scale);
                }
                self.offset += resp.drag_delta();
            }
            let scale = self.zoom.unwrap_or(fit);
            self.last_scale = scale;
            let size = dims * scale / ppp;
            // keep the photo on screen
            let max_off = ((size - area.size()) / 2.0).max(Vec2::ZERO);
            self.offset = self.offset.clamp(-max_off, max_off);
            let rect = Rect::from_center_size(center + self.offset, size);

            // draw, rotating the texture coordinates for the view rotation
            let uv = [pos2(0.0, 0.0), pos2(1.0, 0.0), pos2(1.0, 1.0), pos2(0.0, 1.0)];
            let corners = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()];
            let mut mesh = Mesh::with_texture(tex.id());
            for (k, c) in corners.iter().enumerate() {
                mesh.vertices.push(Vertex { pos: *c, uv: uv[(k + 4 - self.rot as usize) % 4], color: Color32::WHITE });
            }
            mesh.indices.extend([0, 1, 2, 0, 2, 3]);
            ui.painter().add(mesh);

            if self.crop.is_some() {
                self.crop_ui(ui, ctx, rect, &resp, dims);
            }

            if self.info {
                self.info_bar(ui, area, scale, level);
            }
            if let Some((m, t)) = &self.message {
                if t.elapsed() < Duration::from_millis(2500) {
                    let r = Rect::from_center_size(pos2(center.x, area.top() + 30.0), vec2(m.len() as f32 * 7.5 + 30.0, 30.0));
                    ui.painter().rect_filled(r, 6.0, Color32::from_black_alpha(190));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, m, FontId::proportional(13.0), Color32::WHITE);
                }
            }
        });

        // developer measurement: FIV_AUTOSTEP=N walks N photos forward, one every 600 ms once sharp
        if let Some(n) = std::env::var("FIV_AUTOSTEP").ok().and_then(|v| v.parse::<usize>().ok()) {
            if let (Some(sharp), Some(since)) = (self.timing.sharp, self.timing.since) {
                static STEPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                if STEPS.load(std::sync::atomic::Ordering::Relaxed) <= n && since.elapsed() > sharp + Duration::from_millis(600) {
                    STEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::trace(self.started, &format!("photo {} sharp after {} ms (shown after {} ms)", self.idx, sharp.as_millis(), self.timing.first.map_or(0, |d| d.as_millis())));
                    self.step(ctx, 1);
                }
            }
            ctx.request_repaint_after(Duration::from_millis(30));
        }

        // follow up while the sharper version is still on its way
        if self.current().and_then(|p| self.slots.get(p)).map_or(true, |s| s.screen.is_none() && !s.failed()) {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn info_bar(&self, ui: &egui::Ui, area: Rect, scale: f32, level: Level) {
        let Some(path) = self.current() else { return };
        let slot = self.slots.get(path);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let mut parts = vec![format!("{}/{}", self.idx + 1, self.files.len()), name.into_owned()];
        if let Some((w, h)) = slot.and_then(|s| s.dims) {
            let kind = slot.map(|s| s.kind).unwrap_or("");
            parts.push(if kind.is_empty() { format!("{w}×{h}") } else { format!("{w}×{h} {kind}") });
        }
        if let Ok(m) = std::fs::metadata(path) {
            parts.push(format!("{:.1} MB", m.len() as f64 / 1048576.0));
        }
        if let Some(e) = slot.and_then(|s| s.exif.as_deref()) {
            parts.push(e.to_string());
        }
        parts.push(format!("{:.0}%", scale * 100.0));
        if level == Level::Quick {
            parts.push("loading…".into());
        }
        if self.raw_wanted
            && slot.is_some_and(|s| !s.tried.contains(&Level::Raw))
            && crate::decode::needs_full_raw(path, slot.and_then(|s| s.preview_dims))
        {
            parts.push("developing full RAW…".into());
        }
        let ms = |d: Option<Duration>| d.map(|d| format!("{} ms", d.as_millis())).unwrap_or_else(|| "…".into());
        let mut t = format!("shown {} · sharp {}", ms(self.timing.first), ms(self.timing.sharp));
        if let Some(s) = self.startup {
            t += &format!(" · startup {} ms", s.as_millis());
        }
        parts.push(t);
        let text = parts.join("   ·   ");
        let r = Rect::from_min_max(pos2(area.left(), area.bottom() - 26.0), area.right_bottom());
        ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(150));
        ui.painter().text(pos2(r.left() + 10.0, r.center().y), Align2::LEFT_CENTER, text, FontId::proportional(12.5), Color32::from_gray(215));
    }

    /// Everything a button or a key can do.
    fn act(&mut self, ctx: &egui::Context, a: Action) {
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        match a {
            Action::Prev => self.step(ctx, -1),
            Action::Next => self.step(ctx, 1),
            Action::First => self.go(ctx, 0),
            Action::Last => self.go(ctx, usize::MAX),
            Action::Fit => {
                self.zoom = None;
                self.offset = Vec2::ZERO;
            }
            Action::Actual => {
                self.zoom = Some(1.0);
                self.offset = Vec2::ZERO;
            }
            Action::ZoomIn | Action::ZoomOut => {
                let c = ctx.screen_rect().center();
                let s = self.zoom.unwrap_or_else(|| self.last_fit(ctx));
                let f = if a == Action::ZoomOut { 1.0 / 1.25 } else { 1.25 };
                self.zoom_at(s * f, s, c, c);
            }
            Action::RotateLeft => self.rotate(false),
            Action::RotateRight => self.rotate(true),
            Action::Crop => {
                if self.crop.is_some() {
                    self.crop = None
                } else {
                    self.start_crop()
                }
            }
            Action::Info => self.info = !self.info,
            Action::Fullscreen => ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen)),
            Action::Reveal => {
                if let Some(p) = self.current() {
                    crate::reveal(p);
                }
            }
            Action::CopyPath => {
                if let Some(p) = self.current().cloned() {
                    ctx.copy_text(p.display().to_string());
                    self.flash("Path copied");
                }
            }
            Action::FullRaw => {
                if !self.raw_wanted {
                    self.raw_wanted = true;
                    self.plan(true);
                }
            }
            Action::Open => {
                let mut d = rfd::FileDialog::new().add_filter(
                    "Photos",
                    &["jpg", "jpeg", "jfif", "png", "webp", "bmp", "gif", "tif", "tiff", "heic", "heif", "avif", "arw", "raf", "dng", "nef", "cr2", "orf", "rw2"],
                );
                if let Some(dir) = self.current().and_then(|p| p.parent()) {
                    d = d.set_directory(dir);
                }
                if let Some(p) = d.pick_file() {
                    self.open(ctx, &p);
                }
            }
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let (pressed, mods, dropped, fullscreen) = ctx.input(|i| {
            let keys: Vec<Key> = [
                Key::ArrowLeft, Key::ArrowRight, Key::PageUp, Key::PageDown, Key::Space, Key::Backspace, Key::Home, Key::End,
                Key::Num0, Key::Num1, Key::Plus, Key::Equals, Key::Minus, Key::F11, Key::F, Key::Escape, Key::R, Key::I, Key::E,
                Key::O, Key::C, Key::Enter,
            ]
            .into_iter()
            .filter(|k| i.key_pressed(*k))
            .collect();
            (keys, i.modifiers, i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).next(), i.viewport().fullscreen.unwrap_or(false))
        });
        if let Some(p) = dropped {
            if p.is_file() {
                self.open(ctx, &p);
            }
        }
        if self.crop.is_some() {
            for k in pressed {
                match k {
                    Key::Enter => self.save_crop(),
                    Key::Escape | Key::C => self.crop = None,
                    _ => {}
                }
            }
            return;
        }
        for k in pressed {
            let a = match k {
                Key::C if mods.command && mods.shift => Action::CopyPath,
                Key::C if !mods.command => Action::Crop,
                Key::ArrowRight | Key::PageDown | Key::Space => Action::Next,
                Key::ArrowLeft | Key::PageUp | Key::Backspace => Action::Prev,
                Key::Home => Action::First,
                Key::End => Action::Last,
                Key::Num0 => Action::Fit,
                Key::Num1 => Action::Actual,
                Key::Plus | Key::Equals => Action::ZoomIn,
                Key::Minus => Action::ZoomOut,
                Key::F11 | Key::F | Key::Enter if !mods.command => Action::Fullscreen,
                Key::Escape => {
                    ctx.send_viewport_cmd(if fullscreen { egui::ViewportCommand::Fullscreen(false) } else { egui::ViewportCommand::Close });
                    continue;
                }
                Key::R if mods.shift => Action::RotateLeft,
                Key::R => Action::RotateRight,
                Key::I => Action::Info,
                Key::E => Action::Reveal,
                Key::O if mods.command => Action::Open,
                _ => continue,
            };
            self.act(ctx, a);
        }
    }

    /// The toolbar: every feature as a button, with its shortcut in the tooltip.
    /// Hidden in full screen until the pointer reaches the top edge.
    fn toolbar(&mut self, ctx: &egui::Context) {
        let (fullscreen, pointer) = ctx.input(|i| (i.viewport().fullscreen.unwrap_or(false), i.pointer.hover_pos()));
        if self.crop.is_some() {
            return; // crop mode has its own bar
        }
        if fullscreen && !pointer.is_some_and(|p| p.y < 48.0) {
            return;
        }
        let has = self.current().is_some();
        let n = self.files.len();
        let mut clicked = None;
        let frame = egui::Frame::default().fill(Color32::from_rgb(30, 30, 32)).inner_margin(egui::Margin::symmetric(8, 5));
        egui::TopBottomPanel::top("toolbar").frame(frame).show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let mut b = |ui: &mut egui::Ui, a: Action, label: &str, tip: &str, enabled: bool| {
                    let r = ui.add_enabled(enabled, egui::Button::new(egui::RichText::new(label).size(14.0)).min_size(vec2(30.0, 26.0)));
                    if r.on_hover_text(tip).clicked() {
                        clicked = Some(a);
                    }
                };
                b(ui, Action::Open, "📂 Open", "Open a photo (Ctrl+O)", true);
                b(ui, Action::Reveal, "🗁 Show in folder", "Show this file in Explorer (E)", has);
                ui.separator();
                b(ui, Action::Prev, "⏴", "Previous photo (← / PgUp)", has && self.idx > 0);
                ui.label(egui::RichText::new(if has { format!("{} / {}", self.idx + 1, n) } else { "–".into() }).monospace());
                b(ui, Action::Next, "⏵", "Next photo (→ / PgDn / Space)", has && self.idx + 1 < n);
                ui.separator();
                b(ui, Action::ZoomOut, "−", "Zoom out (−, or the mouse wheel)", has);
                ui.label(egui::RichText::new(format!("{:.0}%", self.last_scale * 100.0)).monospace())
                    .on_hover_text("Zoom level");
                b(ui, Action::ZoomIn, "+", "Zoom in (+, or the mouse wheel)", has);
                b(ui, Action::Fit, "Fit", "Fit to window (0, or double-click)", has);
                b(ui, Action::Actual, "100%", "Actual pixels (1, or double-click)", has);
                ui.separator();
                b(ui, Action::RotateLeft, "⟲", "Rotate left (Shift+R). JPEG: saved losslessly. RAW: view only", has);
                b(ui, Action::RotateRight, "⟳", "Rotate right (R). JPEG: saved losslessly. RAW: view only", has);
                b(ui, Action::Crop, "✂ Crop", "Crop and save a copy (C)", has);
                let raw_slot = self.current().and_then(|p| self.slots.get(p).map(|s| (p.clone(), s.preview_dims, s.raw.is_some(), s.tried.contains(&Level::Raw))));
                if let Some((p, preview, done, tried)) = raw_slot {
                    if crate::decode::needs_full_raw(&p, preview) {
                        ui.separator();
                        let (label, tip, on) = if done {
                            ("✔ Full RAW", "Showing the full sensor resolution", false)
                        } else if self.raw_wanted && !tried {
                            ("Developing RAW…", "Decoding the full sensor data (1-3 s)", false)
                        } else if tried {
                            ("Full RAW failed", "This RAW file could not be developed; the camera preview is shown", false)
                        } else {
                            ("Full RAW", "The camera only embedded a small preview. Decode the full sensor data to zoom in at full resolution (1-3 s)", true)
                        };
                        b(ui, Action::FullRaw, label, tip, on);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    b(ui, Action::Fullscreen, if fullscreen { "Exit full screen" } else { "⛶ Full screen" }, "Full screen (F / F11), Esc to leave", true);
                    let info = if self.info { "ℹ Info: on" } else { "ℹ Info: off" };
                    b(ui, Action::Info, info, "Show or hide the info bar (I)", true);
                    b(ui, Action::CopyPath, "Copy path", "Copy the file path (Ctrl+Shift+C)", has);
                });
            });
        });
        if let Some(a) = clicked {
            self.act(ctx, a);
        }
    }

    /// R / Shift+R: rotate 90 degrees. Saved into the file where that is lossless or safe
    /// (JPEG: EXIF tag only); RAW files are never touched, so for them it only turns the view.
    fn rotate(&mut self, clockwise: bool) {
        let Some(p) = self.current().cloned() else { return };
        if edit::can_save_rotation(&p) {
            match edit::rotate_file(&p, clockwise) {
                Ok(msg) => {
                    // reload the photo from the saved file
                    self.slots.remove(&p);
                    self.shown = None;
                    self.zoom = None;
                    self.offset = Vec2::ZERO;
                    self.timing = Timing { since: Some(Instant::now()), ..Default::default() };
                    self.plan(true);
                    self.flash(msg);
                }
                Err(e) => self.flash(format!("Not rotated: {e}")),
            }
        } else {
            self.rot = if clockwise { (self.rot + 1) % 4 } else { (self.rot + 3) % 4 };
            self.zoom = None;
            self.offset = Vec2::ZERO;
            self.flash(if edit::is_raw(&p) { "RAW file left untouched: rotated for viewing only" } else { "Rotated for viewing only (this file type is not changed)" });
        }
    }

    fn start_crop(&mut self) {
        if self.shown.is_none() {
            return;
        }
        self.crop = Some(Crop { r: [0.1, 0.1, 0.9, 0.9], aspect: None, drag: None });
        self.flash("Crop: drag to select, Enter saves a copy, Esc cancels");
    }

    /// Largest centred selection with the crop's aspect ratio (display pixels `dims`).
    fn fit_aspect(c: &mut Crop, dims: Vec2) {
        let Some(a) = c.aspect else { return };
        let (cx, cy) = ((c.r[0] + c.r[2]) / 2.0, (c.r[1] + c.r[3]) / 2.0);
        let mut w = c.r[2] - c.r[0];
        let mut h: f32;
        // in fractions, aspect a means w * dims.x = a * h * dims.y
        let want_h = w * dims.x / (a * dims.y);
        if want_h <= 1.0 {
            h = want_h;
        } else {
            h = 1.0;
            w = a * dims.y / dims.x;
        }
        if h > 1.0 || w > 1.0 {
            let k = 1.0 / h.max(w);
            w *= k;
            h *= k;
        }
        let l = (cx - w / 2.0).clamp(0.0, 1.0 - w);
        let t = (cy - h / 2.0).clamp(0.0, 1.0 - h);
        c.r = [l, t, l + w, t + h];
    }

    fn crop_ui(&mut self, ui: &egui::Ui, ctx: &egui::Context, rect: Rect, resp: &egui::Response, dims: Vec2) {
        let frac = |p: Pos2| ((p - rect.min) / rect.size()).clamp(Vec2::ZERO, Vec2::splat(1.0));
        let to_screen = |r: [f32; 4]| Rect::from_min_max(rect.min + vec2(r[0], r[1]) * rect.size(), rect.min + vec2(r[2], r[3]) * rect.size());
        let Some(c) = self.crop.as_mut() else { return };

        // mouse: drag a new box, move it, or pull its edges and corners
        let sel = to_screen(c.r);
        let edges_at = |p: Pos2| {
            let tol = 10.0;
            let inside_y = p.y > sel.top() - tol && p.y < sel.bottom() + tol;
            let inside_x = p.x > sel.left() - tol && p.x < sel.right() + tol;
            Drag::Edges {
                l: inside_y && (p.x - sel.left()).abs() < tol,
                r: inside_y && (p.x - sel.right()).abs() < tol,
                t: inside_x && (p.y - sel.top()).abs() < tol,
                b: inside_x && (p.y - sel.bottom()).abs() < tol,
            }
        };
        let hit = |p: Pos2| match edges_at(p) {
            Drag::Edges { l: false, r: false, t: false, b: false } => {
                if sel.contains(p) { Drag::Move } else { Drag::New(p) }
            }
            e => e,
        };
        if let Some(p) = resp.hover_pos() {
            ctx.set_cursor_icon(match hit(p) {
                Drag::Move => CursorIcon::Move,
                Drag::Edges { l, r, t, b } if (l && t) || (r && b) => CursorIcon::ResizeNwSe,
                Drag::Edges { l, r, t, b } if (r && t) || (l && b) => CursorIcon::ResizeNeSw,
                Drag::Edges { l, r, .. } if l || r => CursorIcon::ResizeHorizontal,
                Drag::Edges { .. } => CursorIcon::ResizeVertical,
                Drag::New(_) => CursorIcon::Crosshair,
            });
        }
        if resp.drag_started() {
            if let Some(p) = resp.interact_pointer_pos() {
                c.drag = Some((hit(p), c.r, p));
            }
        }
        if let (Some((kind, r0, p0)), Some(p)) = (c.drag, resp.interact_pointer_pos()) {
            if resp.dragged() {
                let f = frac(p);
                let min = 0.01;
                let mut r = r0;
                match kind {
                    Drag::New(start) => {
                        let s = frac(start);
                        let mut fy = f.y;
                        if let Some(a) = c.aspect {
                            let h = (f.x - s.x).abs() * dims.x / (a * dims.y);
                            fy = if f.y >= s.y { s.y + h } else { s.y - h };
                        }
                        r = [s.x.min(f.x), s.y.min(fy), s.x.max(f.x), s.y.max(fy)];
                    }
                    Drag::Move => {
                        let d = f - frac(p0);
                        let (w, h) = (r0[2] - r0[0], r0[3] - r0[1]);
                        let l = (r0[0] + d.x).clamp(0.0, 1.0 - w);
                        let t = (r0[1] + d.y).clamp(0.0, 1.0 - h);
                        r = [l, t, l + w, t + h];
                    }
                    Drag::Edges { l, t, r: rr, b } => {
                        if l {
                            r[0] = f.x.min(r[2] - min);
                        }
                        if rr {
                            r[2] = f.x.max(r[0] + min);
                        }
                        if t {
                            r[1] = f.y.min(r[3] - min);
                        }
                        if b {
                            r[3] = f.y.max(r[1] + min);
                        }
                        if let Some(a) = c.aspect {
                            if l || rr {
                                let h = (r[2] - r[0]) * dims.x / (a * dims.y);
                                if t { r[1] = r[3] - h } else { r[3] = r[1] + h }
                            } else {
                                let w = (r[3] - r[1]) * a * dims.y / dims.x;
                                r[2] = r[0] + w;
                            }
                        }
                    }
                }
                c.r = [r[0].clamp(0.0, 1.0), r[1].clamp(0.0, 1.0), r[2].clamp(0.0, 1.0), r[3].clamp(0.0, 1.0)];
            }
            if resp.drag_stopped() {
                c.drag = None;
            }
        }

        // overlay: dim outside, frame, rule-of-thirds, corner handles
        let sel = to_screen(c.r);
        let p = ui.painter();
        let dim = Color32::from_black_alpha(150);
        p.rect_filled(Rect::from_min_max(rect.min, pos2(rect.max.x, sel.min.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(rect.min.x, sel.max.y), rect.max), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(rect.min.x, sel.min.y), pos2(sel.min.x, sel.max.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(pos2(sel.max.x, sel.min.y), pos2(rect.max.x, sel.max.y)), 0.0, dim);
        let thin = Stroke::new(1.0_f32, Color32::from_white_alpha(70));
        for k in [1.0 / 3.0, 2.0 / 3.0] {
            let x = sel.left() + sel.width() * k;
            let y = sel.top() + sel.height() * k;
            p.line_segment([pos2(x, sel.top()), pos2(x, sel.bottom())], thin);
            p.line_segment([pos2(sel.left(), y), pos2(sel.right(), y)], thin);
        }
        p.rect_stroke(sel, 0.0, Stroke::new(1.5_f32, Color32::WHITE), egui::StrokeKind::Middle);
        for c in [sel.left_top(), sel.right_top(), sel.left_bottom(), sel.right_bottom()] {
            p.rect_filled(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.0, Color32::WHITE);
        }
        let px = |f: f32, d: f32| (f * d).round() as u32;
        let size_txt = format!("{} × {}", px(c.r[2] - c.r[0], dims.x), px(c.r[3] - c.r[1], dims.y));
        p.text(sel.center_bottom() + vec2(0.0, 8.0), Align2::CENTER_TOP, size_txt, FontId::proportional(13.0), Color32::WHITE);

        // toolbar: aspect presets, flip orientation, save, cancel
        let mut action = None;
        egui::Area::new(egui::Id::new("crop-bar")).anchor(Align2::CENTER_TOP, vec2(0.0, 12.0)).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (name, a) in ASPECTS {
                        let on = match (c.aspect, a) {
                            (None, None) => true,
                            (Some(x), Some(y)) => (x - y).abs() < 1e-3 || (x - 1.0 / y).abs() < 1e-3,
                            _ => false,
                        };
                        if ui.selectable_label(on, name).clicked() {
                            action = Some(("aspect", a));
                        }
                    }
                    if ui.button("⟲ portrait/landscape").clicked() {
                        action = Some(("flip", None));
                    }
                    ui.separator();
                    if ui.button("Save copy (Enter)").clicked() {
                        action = Some(("save", None));
                    }
                    if ui.button("Cancel (Esc)").clicked() {
                        action = Some(("cancel", None));
                    }
                });
            });
        });
        match action {
            Some(("aspect", a)) => {
                c.aspect = a;
                Self::fit_aspect(c, dims);
            }
            Some(("flip", _)) => {
                if let Some(a) = c.aspect {
                    c.aspect = Some(1.0 / a);
                    Self::fit_aspect(c, dims);
                }
            }
            Some(("save", _)) => self.save_crop(),
            Some(("cancel", _)) => self.crop = None,
            _ => {}
        }
    }

    fn save_crop(&mut self) {
        let (Some(c), Some(p)) = (self.crop.as_ref(), self.current().cloned()) else { return };
        match edit::crop_save(&p, self.rot, c.r) {
            Ok(out) => {
                self.crop = None;
                // show the new file in the folder list (right after the original)
                if let Some(dir) = p.parent() {
                    self.files = files::list_images(dir);
                    self.idx = self.files.iter().position(|x| *x == p).unwrap_or(0);
                    self.plan(true);
                }
                self.flash(format!("Saved {}", out.file_name().unwrap_or_default().to_string_lossy()));
            }
            Err(e) => self.flash(format!("Not saved: {e}")),
        }
    }

    fn last_fit(&self, ctx: &egui::Context) -> f32 {
        match &self.shown {
            Some(s) => self.fit_scale(self.display_dims(&s.tex), ctx.screen_rect(), ctx.pixels_per_point()),
            None => 1.0,
        }
    }
}
