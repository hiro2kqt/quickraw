//! Background image loading for the viewer. The viewer hands over an ordered
//! list of jobs (current photo first, then neighbours); workers always take the
//! front, so moving on drops work that is no longer needed.

use crate::decode::{self, Decoded};
use eframe::egui::Context;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// a thumbnail that already exists somewhere (instant, blurry)
    Quick = 1,
    /// sharp at window size
    Screen = 2,
    /// everything the file has, for zooming in
    Full = 3,
    /// full RAW development when the camera's preview is small (Sony ARW)
    Raw = 4,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub path: PathBuf,
    pub level: Level,
    pub max: u32,
}

pub struct Done {
    pub path: PathBuf,
    pub level: Level,
    pub result: Option<Decoded>,
    pub exif: Option<String>,
    pub ms: f32,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    running: HashSet<(PathBuf, Level)>,
}

type Shared = Arc<(Mutex<State>, Condvar)>;

pub struct Loader {
    shared: Shared,
    pub rx: Receiver<Done>,
}

impl Loader {
    pub fn new(workers: usize, ctx: Context) -> Self {
        let shared: Shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let (tx, rx) = channel();
        for _ in 0..workers {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                crate::thumbs::com_init();
                loop {
                    let job = {
                        let (m, cv) = &*shared;
                        let mut st = m.lock().unwrap();
                        loop {
                            match st.queue.pop_front() {
                                Some(j) if st.running.insert((j.path.clone(), j.level)) => break j,
                                Some(_) => continue,
                                None => st = cv.wait(st).unwrap(),
                            }
                        }
                    };
                    let t = Instant::now();
                    let result = match job.level {
                        Level::Quick => decode::quick(&job.path).map(|img| Decoded { img, full: (0, 0), kind: "thumbnail" }),
                        Level::Raw => decode::decode_raw_full(&job.path),
                        _ => decode::decode(&job.path, job.max),
                    };
                    let ms = t.elapsed().as_secs_f32() * 1000.0;
                    // camera settings for the info bar, read once per photo
                    let exif = if job.level == Level::Screen { decode::exif_summary(&job.path) } else { None };
                    shared.0.lock().unwrap().running.remove(&(job.path.clone(), job.level));
                    if tx.send(Done { path: job.path, level: job.level, result, exif, ms }).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Loader { shared, rx }
    }

    /// Replace the queue (most important first). Jobs already running continue.
    pub fn set_queue(&self, jobs: Vec<Job>) {
        let (m, cv) = &*self.shared;
        let mut st = m.lock().unwrap();
        let running = st.running.clone();
        st.queue = jobs.into_iter().filter(|j| !running.contains(&(j.path.clone(), j.level))).collect();
        if !st.queue.is_empty() {
            cv.notify_all();
        }
    }
}
