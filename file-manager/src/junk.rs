//! Junk finder: files that are not photos/videos/audio themselves, grouped into
//! categories so each kind can be reviewed and deleted on its own.

use crate::db::{dirname, meta, Res};
use rusqlite::Connection;
use serde_json::{json, Value};

pub struct Cat {
    pub id: &'static str,
    pub title: &'static str,
    pub desc: &'static str,
    /// checked by default in the UI
    pub default_on: bool,
    /// "safe" (regenerated / useless) or "edits" (losing them loses editing work) or "review"
    pub risk: &'static str,
}

pub const CATS: &[Cat] = &[
    Cat { id: "c1cache", title: "Capture One cache", risk: "safe", default_on: true,
          desc: "Thumbnails and previews (.cot .cop .cof). Capture One rebuilds them when needed." },
    Cat { id: "c1orphan", title: "Capture One files outside a CaptureOne folder", risk: "safe", default_on: true,
          desc: "Loose .cos/.icm/.comask files next to the photos. Capture One only reads them inside a CaptureOne folder, so these are leftovers from copying." },
    Cat { id: "lrcache", title: "Lightroom previews", risk: "safe", default_on: true,
          desc: "Preview and helper caches of Lightroom catalogs (*.lrdata). Lightroom rebuilds them." },
    Cat { id: "macos", title: "macOS metadata", risk: "safe", default_on: true,
          desc: "'._' AppleDouble files, .DS_Store and __MACOSX folders created when a Mac touches the drive. Not real photos." },
    Cat { id: "windows", title: "Windows metadata", risk: "safe", default_on: true,
          desc: "Thumbs.db, desktop.ini and similar files Windows creates." },
    Cat { id: "temp", title: "Temporary and empty files", risk: "safe", default_on: true,
          desc: "Leftover .tmp/.part files and files of 0 bytes." },
    Cat { id: "camera", title: "Camera clip metadata", risk: "safe", default_on: true,
          desc: "Sony clip .XML files, .THM/.LRV/.SRT and AVCHD index files written next to videos. Not needed to play or edit the video." },
    Cat { id: "c1edits", title: "Capture One edits (in use)", risk: "edits", default_on: false,
          desc: "Adjustments (.cos, masks, profiles) inside CaptureOne folders. Deleting them loses your Capture One edits; the photos stay untouched." },
    Cat { id: "lrcat", title: "Lightroom catalogs", risk: "edits", default_on: false,
          desc: "Lightroom catalogs (.lrcat). They hold your Lightroom edits, ratings and keywords." },
    Cat { id: "sidecar", title: "Edit sidecars (.xmp and others)", risk: "edits", default_on: false,
          desc: "Edit settings written by Lightroom, darktable, RawTherapee, DxO and others next to the photos." },
    Cat { id: "other", title: "Other non-media files", risk: "review", default_on: false,
          desc: "Everything that is not a photo, video or audio file and not in another category. Review before deleting." },
];

const MEDIA: &[&str] = &["raw", "image", "video", "audio"];

/// Category of a file, or None when it is a photo/video/audio file to keep.
pub fn classify(path: &str, name: &str, ext: &str, size: i64, kind: &str) -> Option<&'static str> {
    let lp = path.to_lowercase();
    let ln = name.to_lowercase();
    if ln.starts_with("._") || ln == ".ds_store" || lp.contains(r"\__macosx\") || lp.contains(r"\.spotlight-v100\") || lp.contains(r"\.fseventsd\") {
        return Some("macos");
    }
    if matches!(ln.as_str(), "thumbs.db" | "ehthumbs.db" | "ehthumbs_vista.db" | "desktop.ini") {
        return Some("windows");
    }
    if matches!(ext, ".tmp" | ".temp" | ".part" | ".crdownload" | ".bak") || ln.starts_with("~$") {
        return Some("temp");
    }
    if lp.contains(r"\captureone\cache\") || matches!(ext, ".cot" | ".cop" | ".cof") {
        return Some("c1cache");
    }
    if matches!(ext, ".cos" | ".comask" | ".icm" | ".cosessiondb") || lp.contains(r"\captureone\") {
        return Some(if lp.contains(r"\captureone\") { "c1edits" } else { "c1orphan" });
    }
    if lp.contains(" previews.lrdata\\") || lp.contains(" helper.lrdata\\") || lp.contains(" smart previews.lrdata\\") {
        return Some("lrcache");
    }
    if ext == ".lrcat" || lp.contains(".lrcat-data\\") || ext == ".lrcat-wal" || ext == ".lrcat-shm" {
        return Some("lrcat");
    }
    // Sony clip metadata: C0001M01.XML next to C0001.MP4
    let sony_xml = ext == ".xml" && ln.len() == 12 && ln.starts_with('c') && ln.ends_with("m01.xml");
    if sony_xml || matches!(ext, ".thm" | ".lrv" | ".srt" | ".bim" | ".cpi" | ".bdm" | ".mpl") {
        return Some("camera");
    }
    if matches!(ext, ".xmp" | ".pp3" | ".dop" | ".on1" | ".arp") {
        return Some("sidecar");
    }
    if size == 0 {
        return Some("temp");
    }
    if MEDIA.contains(&kind) {
        return None;
    }
    Some("other")
}

struct Row {
    id: i64,
    path: String,
    name: String,
    folder: String,
    ext: String,
    size: i64,
}

fn rows(con: &Connection) -> Res<Vec<(Row, &'static str)>> {
    let mut st = con.prepare("SELECT id, path, name, folder, coalesce(ext,''), size, coalesce(kind,'') FROM files WHERE present=1")?;
    let mut out = vec![];
    let mut q = st.query([])?;
    while let Some(r) = q.next()? {
        let row = Row { id: r.get(0)?, path: r.get(1)?, name: r.get(2)?, folder: r.get(3)?, ext: r.get(4)?, size: r.get(5)? };
        let kind: String = r.get(6)?;
        if let Some(c) = classify(&row.path, &row.name, &row.ext, row.size, &kind) {
            out.push((row, c));
        }
    }
    Ok(out)
}

/// Per-category totals.
pub fn summary(con: &Connection) -> Res<Value> {
    let all = rows(con)?;
    let cats: Vec<Value> = CATS
        .iter()
        .map(|c| {
            let (n, b) = all.iter().filter(|(_, k)| *k == c.id).fold((0i64, 0i64), |a, (r, _)| (a.0 + 1, a.1 + r.size));
            json!({"id": c.id, "title": c.title, "desc": c.desc, "default_on": c.default_on, "risk": c.risk, "n": n, "bytes": b})
        })
        .collect();
    Ok(json!({"cats": cats}))
}

/// Files of one category (largest first), with an optional path filter.
pub fn files(con: &Connection, cat: &str, q: &str, limit: i64, offset: i64) -> Res<Value> {
    let q = q.to_lowercase();
    let mut sel: Vec<Row> =
        rows(con)?.into_iter().filter(|(r, k)| *k == cat && (q.is_empty() || r.path.to_lowercase().contains(&q))).map(|(r, _)| r).collect();
    sel.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let total = sel.len();
    let bytes: i64 = sel.iter().map(|r| r.size).sum();
    let root = meta(con, "root");
    let page: Vec<Value> = sel
        .into_iter()
        .skip(offset.max(0) as usize)
        .take(limit.clamp(1, 2000) as usize)
        .map(|r| {
            let rel = r.folder.strip_prefix(&root).unwrap_or(&r.folder).trim_start_matches('\\').to_string();
            json!({"id": r.id, "path": r.path, "name": r.name, "folder": rel, "ext": r.ext, "size": r.size})
        })
        .collect();
    Ok(json!({"total": total, "bytes": bytes, "rows": page}))
}

/// Ids of every file in the given categories.
pub fn ids(con: &Connection, cats: &[String]) -> Res<Vec<i64>> {
    Ok(rows(con)?.into_iter().filter(|(_, k)| cats.iter().any(|c| c == k)).map(|(r, _)| r.id).collect())
}

/// After deleting files, remove folders that became empty (never the scan root itself).
pub fn prune_empty_dirs(root: &str, deleted_paths: &[String]) {
    let root_l = root.trim_end_matches('\\').to_lowercase();
    let mut dirs: Vec<String> = deleted_paths.iter().map(|p| dirname(p).to_string()).collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.len()));
    dirs.dedup();
    for d in dirs {
        let mut cur = d.as_str();
        loop {
            let l = cur.to_lowercase();
            if !l.starts_with(&(root_l.clone() + "\\")) || std::fs::remove_dir(cur).is_err() {
                break; // outside the root, not empty, or already gone
            }
            cur = dirname(cur);
        }
    }
}
