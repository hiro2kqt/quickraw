//! Scan a folder into SQLite: file inventory, content hashes, duplicate groups.
//!
//! Safe to re-run: hashes are reused for unchanged files (same size + mtime),
//! and keep/remove choices and approvals are preserved. Read-only on disk.

use crate::db::{self, basename, dirname, Res};
use blake2::digest::{Update, VariableOutput};
use blake2::Blake2bVar;
use rusqlite::params;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Instant, UNIX_EPOCH};

/// Ignore files smaller than this when looking for duplicates.
const MIN_DUP_SIZE: i64 = 100 * 1024;
const SAMPLE: u64 = 256 * 1024;

/// Rules for picking the default KEEP copy: lower score = preferred
/// (lowercase path substring, score added). Generic on purpose: caches, card dumps
/// and "copy" names lose; on a tie the shorter path wins.
const KEEP_RULES: &[(&str, i64)] = &[
    (r"\captureone\cache\", 40), // cache, regenerated automatically
    (r"\dcim\", 20),              // straight off a memory card
    (" - copy", 20),
    (" (1).", 15),
    (r"\copy", 10),
    (r"\backup", 10),
];

/// Folders holding editing work (Capture One sessions, Lightroom/darktable/RawTherapee/DxO
/// sidecars). A group whose REMOVE copy sits in such a folder is tier B (review first),
/// because removing it could orphan those edits; everything else is tier A.
fn edited_folders(con: &rusqlite::Connection) -> Res<std::collections::HashSet<String>> {
    let mut out = std::collections::HashSet::new();
    let mut st = con.prepare(
        "SELECT path, folder FROM files WHERE present=1 AND (lower(path) LIKE '%\\captureone\\%'
         OR ext IN ('.xmp', '.cos', '.pp3', '.dop', '.on1'))",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for r in rows {
        let (path, folder) = r?;
        let lp = path.to_lowercase();
        match lp.find(r"\captureone\") {
            // the photos live in the folder that holds the CaptureOne directory
            Some(i) => out.insert(path[..i].to_lowercase()),
            None => out.insert(folder.to_lowercase()),
        };
    }
    Ok(out)
}

const KINDS: &[(&str, &[&str])] = &[
    ("raw", &[".arw", ".raf", ".dng", ".cr2", ".cr3", ".nef", ".orf", ".rw2"]),
    ("image", &[".jpg", ".jpeg", ".png", ".heic", ".heif", ".tif", ".tiff", ".webp", ".bmp", ".gif"]),
    ("video", &[".mp4", ".mov", ".mts", ".m2ts", ".avi", ".mkv", ".wmv", ".m4v", ".webm", ".3gp"]),
    ("audio", &[".mp3", ".wav", ".m4a", ".aac", ".flac"]),
];

/// Lowercase extension with the dot, like Python's os.path.splitext.
pub fn ext_of(name: &str) -> String {
    let stem_start = name.len() - name.trim_start_matches('.').len();
    match name[stem_start..].rfind('.') {
        Some(i) => name[stem_start + i..].to_lowercase(),
        None => String::new(),
    }
}

pub fn kind_of(path: &str, ext: &str) -> &'static str {
    if path.to_lowercase().contains(r"\captureone\cache\") {
        return "c1cache";
    }
    if matches!(ext, ".cos" | ".cof" | ".cot" | ".cop" | ".comask") {
        return "c1";
    }
    for (k, exts) in KINDS {
        if exts.contains(&ext) {
            return k;
        }
    }
    "other"
}

fn keep_score(path: &str) -> (i64, usize, String) {
    let lp = path.to_lowercase();
    let s = KEEP_RULES.iter().filter(|(k, _)| lp.contains(k)).map(|(_, v)| v).sum();
    (s, path.chars().count(), lp)
}

fn hex_of(h: Blake2bVar, n: usize) -> String {
    let mut out = vec![0u8; n];
    h.finalize_variable(&mut out).expect("digest size");
    hex::encode(out)
}

fn read_up_to(f: &mut File, n: u64, buf: &mut Vec<u8>) -> std::io::Result<()> {
    buf.clear();
    f.by_ref().take(n).read_to_end(buf)?;
    Ok(())
}

/// Hash of the first, middle and last 256 KB (blake2b-128). Same as the Python version.
pub fn partial_hash(p: &str, size: u64) -> std::io::Result<String> {
    let mut h = Blake2bVar::new(16).unwrap();
    let mut f = File::open(p)?;
    let mut buf = Vec::with_capacity(SAMPLE as usize);
    read_up_to(&mut f, SAMPLE, &mut buf)?;
    h.update(&buf);
    if size > 3 * SAMPLE {
        f.seek(SeekFrom::Start(size / 2))?;
        read_up_to(&mut f, SAMPLE, &mut buf)?;
        h.update(&buf);
        f.seek(SeekFrom::Start(size - SAMPLE))?;
        read_up_to(&mut f, SAMPLE, &mut buf)?;
        h.update(&buf);
    } else {
        buf.clear();
        f.read_to_end(&mut buf)?;
        h.update(&buf);
    }
    Ok(hex_of(h, 16))
}

/// Hash of the whole file (blake2b-160). Same as the Python version.
pub fn full_hash(p: &str) -> std::io::Result<String> {
    let mut h = Blake2bVar::new(20).unwrap();
    let mut f = File::open(p)?;
    let mut buf = vec![0u8; 8 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex_of(h, 20))
}

/// Walk `root` (skipping the folders in `skip`), returning (path, size, mtime) for every regular file.
fn walk(root: &str, skip: &[String]) -> Vec<(String, i64, i64)> {
    let skip: Vec<String> = skip.iter().map(|s| s.trim_end_matches('\\').to_lowercase()).collect();
    let mut out = Vec::new();
    let mut stack = vec![root.to_string()];
    while let Some(d) = stack.pop() {
        if skip.contains(&d.to_lowercase()) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path().to_string_lossy().into_owned();
            if ft.is_symlink() {
                continue;
            } else if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let Ok(md) = e.metadata() else { continue };
                let mtime = md.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                out.push((path, md.len() as i64, mtime));
            }
        }
    }
    out
}

/// Scan from the command line, printing progress.
pub fn run(home: &Path, root: &str) -> Res<()> {
    run_with(home, root, &|s| println!("{s}"))
}

/// Scan, reporting each progress line to `log` (used by the UI's Refresh DB button).
pub fn run_with(home: &Path, root: &str, log: &dyn Fn(String)) -> Res<()> {
    if !Path::new(root).is_dir() {
        return Err(format!("not a folder: {root}").into());
    }
    let root = root.trim_end_matches('\\').to_string();
    // "G:" alone means the current directory of drive G; the drive root is "G:\"
    let walk_root = if root.ends_with(':') { format!("{root}\\") } else { root.clone() };
    let like = format!("{}\\%", root);
    let mut con = db::open(home)?;
    db::migrate(&con)?;
    let now = db::now();
    let t0 = Instant::now();

    // 1) Inventory
    let mut old: HashMap<String, (i64, i64, Option<String>, Option<String>)> = HashMap::new();
    {
        let mut st = con.prepare("SELECT path,size,mtime,phash,hash FROM files WHERE path LIKE ?")?;
        let rows = st.query_map([&like], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))))?;
        for r in rows {
            let (p, v) = r?;
            old.insert(p, v);
        }
    }
    // never index the tool's own folder (database, thumbnail cache, the exe itself)
    let mut skip = vec![home.to_string_lossy().into_owned()];
    if let Some(d) = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_string_lossy().into_owned())) {
        skip.push(d);
    }
    let files = walk(&walk_root, &skip);
    let gone;
    {
        let tx = con.transaction()?;
        {
            let mut up = tx.prepare(
                "INSERT INTO files(path,folder,name,ext,kind,size,mtime,phash,hash,present,seen_at)
                 VALUES(?,?,?,?,?,?,?,?,?,1,?)
                 ON CONFLICT(path) DO UPDATE SET size=excluded.size, mtime=excluded.mtime,
                   kind=excluded.kind, phash=excluded.phash, hash=excluded.hash, present=1, seen_at=excluded.seen_at",
            )?;
            for (p, size, mtime) in &files {
                let name = basename(p);
                let ext = ext_of(name);
                let o = old.get(p);
                let same = o.map_or(false, |o| o.0 == *size && o.1 == *mtime);
                let (ph, h) = if same { (o.unwrap().2.clone(), o.unwrap().3.clone()) } else { (None, None) };
                up.execute(params![p, dirname(p), name, ext, kind_of(p, &ext), size, mtime, ph, h, now])?;
            }
        }
        // only files that were present last time and are gone now
        gone = tx.execute("UPDATE files SET present=0 WHERE path LIKE ? AND seen_at<>? AND present=1", params![like, now])?;
        // the database describes one folder at a time: files of a previously scanned folder
        // drop out of every view (their hashes stay cached in case that folder is scanned again)
        tx.execute("UPDATE files SET present=0 WHERE path NOT LIKE ? AND present=1", params![like])?;
        tx.commit()?;
    }
    log(format!("[1/3] Inventory: {} files ({gone} gone since last scan) - {:.0}s", files.len(), t0.elapsed().as_secs_f64()));

    // 2) Hashing: only files that share their size with another file
    let rows: Vec<(i64, String, i64, Option<String>, Option<String>)> = {
        let mut st = con.prepare(
            "SELECT id,path,size,phash,hash FROM files WHERE present=1 AND size>=?1
             AND size IN (SELECT size FROM files WHERE present=1 AND size>=?1 GROUP BY size HAVING count(*)>1)",
        )?;
        let r = st.query_map([MIN_DUP_SIZE], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        r.collect::<Result<_, _>>()?
    };
    log(format!("[2/3] {} files share a size, computing sampled hashes...", rows.len()));
    let mut by: HashMap<(i64, String), Vec<(i64, String, i64, Option<String>)>> = HashMap::new();
    {
        let tx = con.transaction()?;
        for (fid, p, size, ph, h) in rows {
            let ph = match ph {
                Some(x) => x,
                None => match partial_hash(&p, size as u64) {
                    Ok(x) => {
                        tx.execute("UPDATE files SET phash=? WHERE id=?", params![x, fid])?;
                        x
                    }
                    Err(_) => continue,
                },
            };
            by.entry((size, ph)).or_default().push((fid, p, size, h));
        }
        tx.commit()?;
    }
    let todo: Vec<(i64, String, i64)> =
        by.values().filter(|v| v.len() > 1).flatten().filter(|x| x.3.is_none()).map(|x| (x.0, x.1.clone(), x.2)).collect();
    let tb: i64 = todo.iter().map(|x| x.2).sum();
    log(format!("      full-content hashing {} files ({:.1} GB)...", todo.len(), tb as f64 / 1073741824.0));
    let t1 = Instant::now();
    let mut done_b = 0i64;
    let mut last_log = Instant::now();
    for (fid, p, size) in &todo {
        let Ok(h) = full_hash(p) else { continue };
        con.execute("UPDATE files SET hash=? WHERE id=?", params![h, fid])?;
        done_b += size;
        if last_log.elapsed().as_secs() >= 10 {
            last_log = Instant::now();
            log(format!("      {:.1}/{:.1} GB  ({:.0}s)", done_b as f64 / 1073741824.0, tb as f64 / 1073741824.0, t1.elapsed().as_secs_f64()));
        }
    }

    // 3) Duplicate groups (previous choices are kept when still valid)
    let prev: HashMap<String, (Option<String>, i64)> = {
        let mut st = con.prepare("SELECT g.hash, f.path, g.approved FROM dup_groups g LEFT JOIN files f ON f.id=g.keep_file_id")?;
        let r = st.query_map([], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get::<_, Option<i64>>(2)?.unwrap_or(0)))))?;
        r.collect::<Result<_, _>>()?
    };
    let tx = con.transaction()?;
    tx.execute("DELETE FROM dup_members", [])?;
    tx.execute("DELETE FROM dup_groups", [])?;
    let groups: Vec<(String, i64)> = {
        let mut st = tx.prepare("SELECT hash, size FROM files WHERE present=1 AND hash IS NOT NULL GROUP BY hash HAVING count(*)>1")?;
        let r = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        r.collect::<Result<_, _>>()?
    };
    let root_chars = root.chars().count() + 1;
    let edited = edited_folders(&tx)?;
    for (h, size) in &groups {
        let mut mem: Vec<(i64, String, String)> = {
            let mut st = tx.prepare_cached("SELECT id,path,kind FROM files WHERE present=1 AND hash=?")?;
            let r = st.query_map([h], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            r.collect::<Result<_, _>>()?
        };
        mem.sort_by_key(|m| keep_score(&m.1));
        let default = mem[0].clone();
        let mut keep = default.0;
        let mut approved = 0;
        if let Some((pk, ap)) = prev.get(h) {
            if let Some(m) = mem.iter().find(|m| Some(&m.1) == pk.as_ref()) {
                keep = m.0;
                approved = *ap;
            }
        }
        let rm: Vec<&(i64, String, String)> = mem.iter().filter(|m| m.0 != default.0).collect();
        let tier = if rm.iter().any(|m| edited.contains(&dirname(&m.1).to_lowercase())) { "B" } else { "A" };
        let rel = |p: &str| -> String { dirname(p).chars().skip(root_chars).collect() };
        let keep_rel = rel(&default.1);
        let section = format!("{}  →  {}", rel(&rm[0].1), if keep_rel.is_empty() { ".".into() } else { keep_rel });
        tx.execute(
            "INSERT INTO dup_groups(hash,size,kind,copies,tier,section,keep_file_id,approved,updated_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![h, size, default.2, mem.len() as i64, tier, section, keep, approved, now],
        )?;
        let gid = tx.last_insert_rowid();
        for m in &mem {
            tx.execute("INSERT INTO dup_members VALUES(?,?)", params![gid, m.0])?;
        }
    }
    tx.execute("INSERT OR REPLACE INTO meta VALUES('root',?)", [&root])?;
    tx.execute("INSERT OR REPLACE INTO meta VALUES('scanned_at',?)", [now.to_string()])?;
    tx.commit()?;
    let red: i64 = con.query_row("SELECT coalesce(sum(size*(copies-1)),0) FROM dup_groups", [], |r| r.get(0))?;
    log(format!(
        "[3/3] {} duplicate groups, {:.2} GB redundant. Done in {:.0}s",
        groups.len(),
        red as f64 / 1073741824.0,
        t0.elapsed().as_secs_f64()
    ));
    log(format!("DB: {}", home.join("files.db").display()));
    Ok(())
}
