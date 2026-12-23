//! Local web UI + JSON API (listens on 127.0.0.1 only).
//!
//! Read-only on disk, except "Move to _to_delete": approved REMOVE copies are
//! then moved (never deleted) to <drive>\_to_delete, keeping their folder
//! structure, and "Undo last move" moves them back.

use crate::db::{self, dirname, meta, query_json, Res};
use crate::{delete, junk, port, preview, reveal};
use rusqlite::types::Value as Sql;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const INDEX_HTML: &str = include_str!("../ui/index.html");
pub(crate) const STAGING_NAME: &str = "_to_delete";
pub(crate) static MOVE_LOCK: Mutex<()> = Mutex::new(());

/// State of a rescan started from the UI ("Refresh DB").
struct ScanState {
    running: bool,
    lines: Vec<String>,
    error: Option<String>,
    finished_at: i64,
}
static SCAN: Mutex<ScanState> = Mutex::new(ScanState { running: false, lines: Vec::new(), error: None, finished_at: 0 });

/// Scan `root` (or, when empty, the folder scanned last time) in the background.
/// No-op if a scan is already running.
fn start_rescan(home: PathBuf, root: String) -> Value {
    let root = if root.trim().is_empty() { db::open(&home).map(|c| meta(&c, "root")).unwrap_or_default() } else { root };
    if root.is_empty() {
        return json!({"started": false, "error": "choose a folder to scan first"});
    }
    if !std::path::Path::new(&root).is_dir() {
        return json!({"started": false, "error": format!("not a folder: {root}")});
    }
    {
        let mut st = SCAN.lock().unwrap();
        if st.running {
            return json!({"started": false, "running": true});
        }
        *st = ScanState { running: true, lines: vec![], error: None, finished_at: 0 };
    }
    std::thread::spawn(move || {
        // no moves or deletes while the database is being rebuilt
        let _g = MOVE_LOCK.lock().unwrap();
        let res = crate::scan::run_with(&home, &root, &|line| SCAN.lock().unwrap().lines.push(line));
        let mut st = SCAN.lock().unwrap();
        st.running = false;
        st.finished_at = db::now();
        st.error = res.err().map(|e| e.to_string());
    });
    json!({"started": true, "running": true})
}

fn rescan_status() -> Value {
    let st = SCAN.lock().unwrap();
    json!({"running": st.running, "lines": st.lines, "error": st.error, "finished_at": st.finished_at})
}

struct Ctx {
    home: PathBuf,
    thumbs: PathBuf,
}

type Query = HashMap<String, String>;

pub fn run(home: &Path, open_browser: bool) -> Res<()> {
    // creates an empty database on first start; the UI then asks which folder to scan
    db::migrate(&db::open(home)?)?;
    let ctx = Arc::new(Ctx { home: home.to_path_buf(), thumbs: home.join("thumbs") });
    std::fs::create_dir_all(&ctx.thumbs)?;
    let open = |url: &str| {
        if open_browser {
            let _ = std::process::Command::new("rundll32.exe").args(["url.dll,FileProtocolHandler", url]).spawn();
        }
    };
    // If the port is taken by another File Manager, just open that one.
    // If something else holds it, try the next ports.
    let mut bound = None;
    for p in port()..port() + 20 {
        match Server::http(("127.0.0.1", p)) {
            Ok(s) => {
                bound = Some((s, p));
                break;
            }
            Err(_) if is_file_manager(p) => {
                let url = format!("http://localhost:{p}");
                println!("File Manager is already running: {url}");
                open(&url);
                return Ok(());
            }
            Err(_) => continue,
        }
    }
    let Some((server, p)) = bound else {
        return Err(format!("ports {}-{} are all in use", port(), port() + 19).into());
    };
    let server = Arc::new(server);
    let url = format!("http://localhost:{p}");
    println!("File Manager is running: {url}\nKeep this window open while you use it. Close it (or press Ctrl+C) to stop.");
    open(&url);
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (server, ctx) = (server.clone(), ctx.clone());
            std::thread::spawn(move || {
                // WIC (thumbnail decoding) needs a COM apartment on every worker thread
                fiv_core::wic::init_com();
                for rq in server.incoming_requests() {
                    handle(&ctx, rq);
                }
            })
        })
        .collect();
    for w in workers {
        let _ = w.join();
    }
    Ok(())
}

/// Is a File Manager instance answering on this port?
fn is_file_manager(port: u16) -> bool {
    use std::io::Write;
    use std::net::TcpStream;
    use std::time::Duration;
    let Ok(mut s) = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    if s.write_all(b"GET /api/stats HTTP/1.0\r\nHost: localhost\r\n\r\n").is_err() {
        return false;
    }
    let mut buf = String::new();
    let _ = s.take(64 * 1024).read_to_string(&mut buf);
    buf.contains("\"dup_bytes\"")
}

// ------------------------------------------------------------------ http plumbing
fn header(k: &str, v: &str) -> Header {
    Header::from_bytes(k.as_bytes(), v.as_bytes()).unwrap()
}

fn send_json(rq: Request, v: &Value, code: u16) {
    let r = Response::from_string(v.to_string())
        .with_status_code(code)
        .with_header(header("Content-Type", "application/json; charset=utf-8"));
    let _ = rq.respond(r);
}

fn send_status(rq: Request, code: u16) {
    let _ = rq.respond(Response::empty(code));
}

fn handle(ctx: &Ctx, mut rq: Request) {
    let url = rq.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let qs: Query = form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    let path = path.to_string();
    if *rq.method() == Method::Get {
        if path == "/" || path == "/index.html" {
            let r = Response::from_string(INDEX_HTML)
                .with_header(header("Content-Type", "text/html; charset=utf-8"))
                .with_header(header("Cache-Control", "no-store"));
            let _ = rq.respond(r);
            return;
        }
        if let Some(id) = path.strip_prefix("/thumb/") {
            return serve_thumb(ctx, rq, id, &qs);
        }
        if let Some(id) = path.strip_prefix("/file/") {
            return serve_file(ctx, rq, id);
        }
        let res = db::open(&ctx.home).and_then(|con| -> Res<Option<Value>> {
            Ok(Some(match path.as_str() {
                "/api/stats" => q_stats(&con)?,
                "/api/rescan_status" => rescan_status(),
                "/api/junk" => junk::summary(&con)?,
                "/api/thumbcache" => crate::wincache::status()?,
                "/api/junk/files" => junk::files(&con, &q(&qs, "cat"), &q(&qs, "q"), num(&qs, "limit", 300), num(&qs, "offset", 0))?,
                "/api/tree" => q_tree(&con)?,
                "/api/dup_folders" => crate::folders::list(&con)?,
                "/api/dup_folder" => crate::folders::detail(&con, &q(&qs, "folder"))?,
                "/api/files" => q_files(&con, &qs)?,
                "/api/groups" => q_groups(&con, &qs)?,
                "/api/sections" => q_sections(&con, &qs)?,
                "/api/actions" => Value::from(query_json(&con, "SELECT * FROM actions ORDER BY id DESC LIMIT 500", &[])?),
                _ => return Ok(None),
            }))
        });
        return match res {
            Ok(Some(v)) => send_json(rq, &v, 200),
            Ok(None) => send_status(rq, 404),
            Err(e) => send_json(rq, &json!({"error": e.to_string()}), 500),
        };
    }
    if *rq.method() == Method::Post {
        let mut body = String::new();
        let _ = rq.as_reader().read_to_string(&mut body);
        let body: Value = serde_json::from_str(&body).unwrap_or(json!({}));
        if path == "/api/rescan" {
            let root = body["root"].as_str().unwrap_or("").to_string();
            return send_json(rq, &start_rescan(ctx.home.clone(), root), 200);
        }
        if path == "/api/pick_folder" {
            return send_json(rq, &json!({"path": crate::pick::folder()}), 200);
        }
        let res = db::open(&ctx.home).and_then(|con| post(&con, &path, &body));
        return match res {
            Ok((v, code)) => send_json(rq, &v, code),
            Err(e) => send_json(rq, &json!({"error": e.to_string()}), 500),
        };
    }
    send_status(rq, 405)
}

struct FileRow {
    path: String,
    ext: String,
    size: i64,
    mtime: i64,
    present: bool,
    moved_to: Option<String>,
}

fn file_row(con: &Connection, id: &str) -> Option<FileRow> {
    let id: i64 = id.parse().ok()?;
    con.query_row("SELECT path, ext, size, mtime, present, moved_to FROM files WHERE id=?", [id], |r| {
        Ok(FileRow {
            path: r.get(0)?,
            ext: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            size: r.get(2)?,
            mtime: r.get(3)?,
            present: r.get::<_, i64>(4)? == 1,
            moved_to: r.get(5)?,
        })
    })
    .optional()
    .ok()
    .flatten()
}

fn serve_thumb(ctx: &Ctx, rq: Request, id: &str, qs: &Query) {
    let s = qs.get("s").and_then(|s| s.parse::<u32>().ok()).unwrap_or(360).clamp(64, 2000);
    let row = db::open(&ctx.home).ok().and_then(|con| file_row(&con, id));
    let t = row.filter(|r| r.present).and_then(|r| preview::thumb(&ctx.thumbs, &r.path, &r.ext, r.mtime, r.size, s));
    match t.and_then(|t| std::fs::read(t).ok()) {
        Some(b) => {
            let r = Response::from_data(b)
                .with_header(header("Content-Type", "image/jpeg"))
                .with_header(header("Cache-Control", "max-age=86400"));
            let _ = rq.respond(r);
        }
        None => send_status(rq, 404),
    }
}

fn mime(ext: &str) -> &'static str {
    match ext {
        ".mp4" | ".m4v" => "video/mp4",
        ".mov" => "video/quicktime",
        ".webm" => "video/webm",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".png" => "image/png",
        ".gif" => "image/gif",
        ".webp" => "image/webp",
        ".mp3" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".m4a" => "audio/mp4",
        _ => "application/octet-stream",
    }
}

/// Stream a file, honouring HTTP Range so videos can seek.
fn serve_file(ctx: &Ctx, rq: Request, id: &str) {
    let Some(row) = db::open(&ctx.home).ok().and_then(|con| file_row(&con, id)).filter(|r| r.present) else {
        return send_status(rq, 404);
    };
    let Ok(mut f) = File::open(&row.path) else { return send_status(rq, 404) };
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let (mut start, mut end, mut code) = (0u64, size.saturating_sub(1), 200u16);
    if let Some(h) = rq.headers().iter().find(|h| h.field.equiv("Range")) {
        if let Some(spec) = h.value.as_str().strip_prefix("bytes=") {
            let (a, b) = spec.split(',').next().unwrap_or("").split_once('-').unwrap_or(("", ""));
            if !a.is_empty() {
                start = a.parse().unwrap_or(0);
                end = b.parse().unwrap_or(size.saturating_sub(1));
            } else if let Ok(n) = b.parse::<u64>() {
                start = size.saturating_sub(n);
            }
            end = end.min(size.saturating_sub(1));
            code = 206;
        }
    }
    if start > end || f.seek(SeekFrom::Start(start)).is_err() {
        return send_status(rq, 416);
    }
    let len = end - start + 1;
    let mut headers = vec![header("Content-Type", mime(&row.ext)), header("Accept-Ranges", "bytes")];
    if code == 206 {
        headers.push(header("Content-Range", &format!("bytes {start}-{end}/{size}")));
    }
    let r = Response::new(StatusCode(code), headers, f.take(len), Some(len as usize), None);
    let _ = rq.respond(r);
}

// ------------------------------------------------------------------ queries
fn pair(con: &Connection, sql: &str) -> Res<Value> {
    let (a, b): (i64, i64) = con.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(json!([a, b]))
}

fn q_stats(con: &Connection) -> Res<Value> {
    let (files, bytes): (i64, i64) =
        con.query_row("SELECT count(*), coalesce(sum(size),0) FROM files WHERE present=1", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    // live count of copies still on disk, so cleaning shows up before the next rescan
    let (groups, dup_bytes): (i64, i64) = con.query_row(
        "SELECT count(*), coalesce(sum(size*(n-1)),0) FROM (SELECT g.size, (SELECT count(*) FROM dup_members m
           JOIN files f ON f.id=m.file_id WHERE m.group_id=g.id AND f.present=1) n FROM dup_groups g) WHERE n>1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(json!({
        "root": meta(con, "root"),
        "scanned_at": meta(con, "scanned_at").parse::<i64>().unwrap_or(0),
        "files": files, "bytes": bytes,
        "kinds": query_json(con, "SELECT kind, count(*) n, sum(size) bytes FROM files WHERE present=1 GROUP BY kind ORDER BY bytes DESC", &[])?,
        "groups": groups, "dup_bytes": dup_bytes,
        "tiers": query_json(con, "SELECT tier, count(*) n, sum(size*(copies-1)) bytes, sum(approved) approved,
            sum(CASE WHEN approved=1 THEN size*(copies-1) ELSE 0 END) approved_bytes FROM dup_groups GROUP BY tier", &[])?,
        "pending_move": pair(con, "SELECT count(*), coalesce(sum(f.size),0) FROM dup_groups g JOIN dup_members m ON m.group_id=g.id
            JOIN files f ON f.id=m.file_id WHERE g.approved=1 AND f.id<>g.keep_file_id AND f.present=1")?,
        "moved": pair(con, "SELECT count(*), coalesce(sum(size),0) FROM files WHERE moved_to IS NOT NULL")?,
        "deleted": pair(con, "SELECT count(*), coalesce(sum(size),0) FROM files WHERE deleted_at IS NOT NULL")?,
    }))
}

/// Every folder under the root with its total size and the size of its REMOVE copies.
fn q_tree(con: &Connection) -> Res<Value> {
    let root = meta(con, "root");
    let dupset: HashSet<i64> = {
        let mut st = con.prepare("SELECT m.file_id FROM dup_members m JOIN dup_groups g ON g.id=m.group_id WHERE m.file_id<>g.keep_file_id")?;
        let r = st.query_map([], |r| r.get(0))?;
        r.collect::<Result<_, _>>()?
    };
    let mut agg: HashMap<String, [i64; 3]> = HashMap::new();
    let mut st = con.prepare("SELECT id, folder, size FROM files WHERE present=1")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (fid, folder, size): (i64, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let mut d = folder.as_str();
        loop {
            let a = agg.entry(d.to_string()).or_insert([0; 3]);
            a[0] += 1;
            a[1] += size;
            if dupset.contains(&fid) {
                a[2] += size;
            }
            let up = dirname(d);
            if d.len() <= root.len() || up == d || up.is_empty() {
                break;
            }
            d = up;
        }
    }
    Ok(Value::from(
        agg.into_iter()
            .map(|(k, v)| json!({"folder": k, "files": v[0], "bytes": v[1], "dup_bytes": v[2]}))
            .collect::<Vec<_>>(),
    ))
}

fn q(qs: &Query, k: &str) -> String {
    qs.get(k).cloned().unwrap_or_default()
}

fn num(qs: &Query, k: &str, default: i64) -> i64 {
    qs.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn q_files(con: &Connection, qs: &Query) -> Res<Value> {
    let (folder, kind, text, dup) = (q(qs, "folder"), q(qs, "kind"), q(qs, "q"), q(qs, "dup"));
    let sort = match q(qs, "sort").as_str() {
        "size" => "f.size DESC",
        "mtime" => "f.mtime DESC",
        _ => "f.name",
    };
    let (lim, off) = (num(qs, "limit", 200).min(1000), num(qs, "offset", 0));
    let mut w = vec!["f.present=1".to_string()];
    let mut a: Vec<Sql> = vec![];
    if !folder.is_empty() {
        if q(qs, "recursive") == "1" {
            w.push("(f.folder=? OR f.folder LIKE ?)".into());
            a.push(Sql::Text(folder.clone()));
            a.push(Sql::Text(format!("{}\\%", folder.trim_end_matches('\\'))));
        } else {
            w.push("f.folder=?".into());
            a.push(Sql::Text(folder));
        }
    }
    if !kind.is_empty() {
        w.push("f.kind=?".into());
        a.push(Sql::Text(kind));
    }
    if !text.is_empty() {
        w.push("f.path LIKE ?".into());
        a.push(Sql::Text(format!("%{text}%")));
    }
    if dup == "1" {
        w.push("m.group_id IS NOT NULL".into());
    }
    if dup == "remove" {
        w.push("m.group_id IS NOT NULL AND g.keep_file_id<>f.id".into());
    }
    let base = format!(
        "FROM files f LEFT JOIN dup_members m ON m.file_id=f.id LEFT JOIN dup_groups g ON g.id=m.group_id WHERE {}",
        w.join(" AND ")
    );
    let (total, tb): (i64, i64) =
        con.query_row(&format!("SELECT count(*), coalesce(sum(f.size),0) {base}"), params_from_iter(a.iter()), |r| Ok((r.get(0)?, r.get(1)?)))?;
    let mut a2 = a.clone();
    a2.push(Sql::Integer(lim));
    a2.push(Sql::Integer(off));
    let rows = query_json(
        con,
        &format!(
            "SELECT f.id, f.path, f.name, f.folder, f.ext, f.kind, f.size, f.mtime,
             g.id gid, g.copies, g.approved, (g.keep_file_id=f.id) is_keep {base} ORDER BY {sort} LIMIT ? OFFSET ?"
        ),
        &a2,
    )?;
    Ok(json!({"total": total, "bytes": tb, "rows": rows}))
}

fn group_where(qs: &Query) -> (String, Vec<Sql>) {
    let mut w: Vec<String> = vec![];
    let mut a: Vec<Sql> = vec![];
    for (k, col) in [("tier", "g.tier"), ("kind", "g.kind"), ("section", "g.section")] {
        let v = q(qs, k);
        if !v.is_empty() {
            w.push(format!("{col}=?"));
            a.push(Sql::Text(v));
        }
    }
    match q(qs, "status").as_str() {
        "pending" => w.push("g.approved=0".into()),
        "approved" => w.push("g.approved=1".into()),
        _ => {}
    }
    let text = q(qs, "q");
    if !text.is_empty() {
        w.push("g.id IN (SELECT m.group_id FROM dup_members m JOIN files f ON f.id=m.file_id WHERE f.path LIKE ?)".into());
        a.push(Sql::Text(format!("%{text}%")));
    }
    // only groups that still have at least 2 copies present (not yet resolved)
    w.push("(SELECT count(*) FROM dup_members m JOIN files f ON f.id=m.file_id WHERE m.group_id=g.id AND f.present=1)>1".into());
    (w.join(" AND "), a)
}

fn q_groups(con: &Connection, qs: &Query) -> Res<Value> {
    let (w, a) = group_where(qs);
    let (lim, off) = (num(qs, "limit", 60).min(500), num(qs, "offset", 0));
    let (total, tb): (i64, i64) = con.query_row(
        &format!("SELECT count(*), coalesce(sum(size*(copies-1)),0) FROM dup_groups g WHERE {w}"),
        params_from_iter(a.iter()),
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut a2 = a.clone();
    a2.push(Sql::Integer(lim));
    a2.push(Sql::Integer(off));
    let mut gs = query_json(con, &format!("SELECT * FROM dup_groups g WHERE {w} ORDER BY g.section, g.size DESC LIMIT ? OFFSET ?"), &a2)?;
    for g in gs.iter_mut() {
        let id = g["id"].as_i64().unwrap_or(0);
        g["members"] = Value::from(query_json(
            con,
            "SELECT f.id, f.path, f.name, f.folder, f.ext, f.kind, f.size, f.mtime, f.present, f.deleted_at FROM dup_members m
             JOIN files f ON f.id=m.file_id WHERE m.group_id=? ORDER BY f.path",
            &[Sql::Integer(id)],
        )?);
    }
    Ok(json!({"total": total, "bytes": tb, "rows": gs}))
}

fn q_sections(con: &Connection, qs: &Query) -> Res<Value> {
    let mut qs2 = qs.clone();
    qs2.remove("section");
    let (w, a) = group_where(&qs2);
    Ok(Value::from(query_json(
        con,
        &format!(
            "SELECT section, tier, count(*) n, sum(size*(copies-1)) bytes, sum(approved) approved
             FROM dup_groups g WHERE {w} GROUP BY section ORDER BY bytes DESC"
        ),
        &a,
    )?))
}

// ------------------------------------------------------------------ actions
pub(crate) fn staging_path(src: &str) -> String {
    // "G:\a\b.jpg" -> "G:\_to_delete\a\b.jpg"
    let (drive, rest) = if src.as_bytes().get(1) == Some(&b':') { src.split_at(2) } else { ("", src) };
    format!("{drive}\\{STAGING_NAME}\\{}", rest.trim_start_matches('\\'))
}

fn do_move(con: &Connection) -> Res<Value> {
    let _g = MOVE_LOCK.lock().unwrap();
    let rows: Vec<(i64, String, i64, String, String, i64, String)> = {
        let mut st = con.prepare(
            "SELECT f.id, f.path, f.size, f.hash, k.path, k.size, k.hash FROM dup_groups g
             JOIN dup_members m ON m.group_id=g.id JOIN files f ON f.id=m.file_id
             JOIN files k ON k.id=g.keep_file_id
             WHERE g.approved=1 AND f.id<>g.keep_file_id AND f.present=1",
        )?;
        let r = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?;
        r.collect::<Result<_, _>>()?
    };
    let batch = db::now_ms();
    let (mut ok, mut moved_b, mut skipped) = (0, 0i64, Vec::<(String, String)>::new());
    let fsize = |p: &str| std::fs::metadata(p).ok().filter(|m| m.is_file()).map(|m| m.len() as i64);
    for (id, src, size, hash, kpath, ksize, khash) in rows {
        // safety: the keep copy must still exist, with the same size and hash
        if khash != hash || fsize(&kpath) != Some(ksize) {
            skipped.push((src, "keep copy missing or changed".into()));
            continue;
        }
        if fsize(&src) != Some(size) {
            skipped.push((src, "file missing or changed".into()));
            continue;
        }
        if let Err(e) = stage(con, id, &src, size, &format!("duplicate of {kpath}"), batch)? {
            skipped.push((src, e));
            continue;
        }
        ok += 1;
        moved_b += size;
    }
    let n = skipped.len();
    skipped.truncate(50);
    Ok(json!({"moved": ok, "bytes": moved_b, "skipped": skipped, "skipped_count": n, "batch": batch}))
}

/// Move one file to <drive>\_to_delete (same drive: a rename, no data copied) and log it
/// under `batch`, so Undo last move can put it back. Inner Err: why the file was skipped.
pub(crate) fn stage(con: &Connection, id: i64, src: &str, size: i64, note: &str, batch: i64) -> Res<Result<(), String>> {
    let dst = staging_path(src);
    if Path::new(&dst).exists() {
        return Ok(Err("destination already exists".into()));
    }
    if let Err(e) = std::fs::create_dir_all(dirname(&dst)).and_then(|_| std::fs::rename(src, &dst)) {
        return Ok(Err(e.to_string()));
    }
    con.execute("UPDATE files SET present=0, moved_to=? WHERE id=?", params![dst, id])?;
    con.execute(
        "INSERT INTO actions(ts,action,src,dst,size,note,batch) VALUES(?,?,?,?,?,?,?)",
        params![db::now(), "move", src, dst, size, note, batch],
    )?;
    Ok(Ok(()))
}

fn do_undo(con: &Connection) -> Res<Value> {
    let _g = MOVE_LOCK.lock().unwrap();
    let b: Option<i64> = con.query_row("SELECT max(batch) FROM actions WHERE action='move'", [], |r| r.get(0))?;
    let Some(b) = b else { return Ok(json!({"restored": 0})) };
    let rows: Vec<(i64, String, String)> = {
        let mut st = con.prepare("SELECT id, src, dst FROM actions WHERE action='move' AND batch=?")?;
        let r = st.query_map([b], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        r.collect::<Result<_, _>>()?
    };
    let (mut n, mut fail) = (0, Vec::<(String, String)>::new());
    for (id, src, dst) in rows {
        if Path::new(&src).exists() {
            fail.push((dst, "original location is occupied".into()));
            continue;
        }
        if let Err(e) = std::fs::create_dir_all(dirname(&src)).and_then(|_| std::fs::rename(&dst, &src)) {
            fail.push((dst, e.to_string()));
            continue;
        }
        con.execute("UPDATE files SET present=1, moved_to=NULL WHERE path=?", [&src])?;
        con.execute("UPDATE actions SET action='move-undone' WHERE id=?", [id])?;
        n += 1;
    }
    fail.truncate(50);
    Ok(json!({"restored": n, "failed": fail}))
}

/// Apply an action to a set of selected files, per duplicate group.
///
/// remove: mark the selected copies as REMOVE (approve the group). If the KEEP copy
///         is selected, another unselected copy becomes KEEP. If every copy is
///         selected, the current KEEP copy stays so one copy always survives.
/// keep:   make the selected copy the KEEP copy of its group (not approved).
/// unapprove: clear approval of the groups the files belong to.
fn files_action(con: &Connection, ids: &[i64], action: &str) -> Res<Value> {
    let now = db::now();
    let sel: HashSet<i64> = ids.iter().copied().collect();
    let mut groups: Vec<(i64, Vec<i64>)> = vec![];
    for &fid in ids {
        let gid: Option<i64> = con.query_row("SELECT group_id FROM dup_members WHERE file_id=?", [fid], |r| r.get(0)).optional()?;
        if let Some(gid) = gid {
            match groups.iter_mut().find(|g| g.0 == gid) {
                Some(g) => g.1.push(fid),
                None => groups.push((gid, vec![fid])),
            }
        }
    }
    let in_groups: usize = groups.iter().map(|g| g.1.len()).sum();
    let mut all_selected = 0;
    for (gid, chosen) in &groups {
        let mut keep: i64 = con.query_row("SELECT keep_file_id FROM dup_groups WHERE id=?", [gid], |r| r.get(0))?;
        let present: Vec<i64> = {
            let mut st = con.prepare_cached(
                "SELECT f.id FROM dup_members m JOIN files f ON f.id=m.file_id WHERE m.group_id=? AND f.present=1 ORDER BY f.path",
            )?;
            let r = st.query_map([gid], |r| r.get(0))?;
            r.collect::<Result<_, _>>()?
        };
        match action {
            "remove" => {
                if sel.contains(&keep) {
                    match present.iter().find(|f| !sel.contains(f)) {
                        Some(&o) => keep = o,
                        None => all_selected += 1,
                    }
                }
                con.execute("UPDATE dup_groups SET keep_file_id=?, approved=1, updated_at=? WHERE id=?", params![keep, now, gid])?;
            }
            "keep" => {
                con.execute("UPDATE dup_groups SET keep_file_id=?, approved=0, updated_at=? WHERE id=?", params![chosen[0], now, gid])?;
            }
            "unapprove" => {
                con.execute("UPDATE dup_groups SET approved=0, updated_at=? WHERE id=?", params![now, gid])?;
            }
            _ => {}
        }
    }
    Ok(json!({"groups": groups.len(), "unique_skipped": ids.len() - in_groups, "all_selected": all_selected}))
}

fn ids_of(body: &Value) -> Vec<i64> {
    body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).collect())
        .unwrap_or_default()
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty() && s != "0",
        _ => false,
    }
}

fn existing_path(con: &Connection, id: i64) -> Option<String> {
    let r = file_row(con, &id.to_string())?;
    let p = if r.present { Some(r.path) } else { r.moved_to }?;
    Path::new(&p).exists().then_some(p)
}

fn post(con: &Connection, path: &str, body: &Value) -> Res<(Value, u16)> {
    let now = db::now();
    if let Some(gid) = path.strip_prefix("/api/group/") {
        let gid: i64 = gid.parse()?;
        if let Some(k) = body.get("keep_file_id") {
            let k = k.as_i64().unwrap_or(-1);
            let ok: Option<i64> =
                con.query_row("SELECT 1 FROM dup_members WHERE group_id=? AND file_id=?", [gid, k], |r| r.get(0)).optional()?;
            if ok.is_none() {
                return Ok((json!({"error": "file is not in this group"}), 400));
            }
            con.execute("UPDATE dup_groups SET keep_file_id=?, updated_at=? WHERE id=?", params![k, now, gid])?;
        }
        if let Some(a) = body.get("approved") {
            con.execute("UPDATE dup_groups SET approved=?, updated_at=? WHERE id=?", params![truthy(a) as i64, now, gid])?;
        }
        return Ok((json!({"ok": true}), 200));
    }
    match path {
        "/api/approve_bulk" => {
            let mut qs = Query::new();
            if let Some(f) = body["filter"].as_object() {
                for (k, v) in f {
                    let s = match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    if !s.is_empty() {
                        qs.insert(k.clone(), s);
                    }
                }
            }
            let (w, a) = group_where(&qs);
            let approved = body.get("approved").map_or(true, truthy) as i64;
            let mut args = vec![Sql::Integer(approved), Sql::Integer(now)];
            args.extend(a);
            let c = con.execute(
                &format!("UPDATE dup_groups SET approved=?, updated_at=? WHERE id IN (SELECT g.id FROM dup_groups g WHERE {w})"),
                params_from_iter(args.iter()),
            )?;
            Ok((json!({"updated": c}), 200))
        }
        "/api/groups_set" => {
            let ids = ids_of(body);
            let ap = truthy(&body["approved"]) as i64;
            for id in &ids {
                con.execute("UPDATE dup_groups SET approved=?, updated_at=? WHERE id=?", params![ap, now, id])?;
            }
            Ok((json!({"updated": ids.len()}), 200))
        }
        "/api/files_action" => Ok((files_action(con, &ids_of(body), body["action"].as_str().unwrap_or(""))?, 200)),
        "/api/reveal" => {
            let paths: Vec<String> = ids_of(body).into_iter().take(500).filter_map(|id| existing_path(con, id)).collect();
            if paths.is_empty() {
                return Ok((json!({"error": "file not found on disk"}), 404));
            }
            Ok((json!({"folders": reveal::reveal_many(&paths)}), 200))
        }
        "/api/open_folder" => {
            let p = body["path"].as_str().unwrap_or("");
            if reveal::open_folder(p) {
                Ok((json!({"ok": true}), 200))
            } else {
                Ok((json!({"error": "folder not found"}), 404))
            }
        }
        "/api/move_approved" => Ok((do_move(con)?, 200)),
        "/api/clean_folder" => {
            let _g = MOVE_LOCK.lock().unwrap();
            let folder = body["folder"].as_str().unwrap_or("");
            Ok((crate::folders::clean(con, folder, body["mode"].as_str().unwrap_or(""))?, 200))
        }
        "/api/thumbcache/clear" => Ok((crate::wincache::clear()?, 200)),
        "/api/undo_last" => Ok((do_undo(con)?, 200)),
        "/api/delete" => {
            let _g = MOVE_LOCK.lock().unwrap();
            let t = match body["what"].as_str().unwrap_or("") {
                "files" => delete::Target::Files(ids_of(body)),
                "groups" => delete::Target::Groups(ids_of(body)),
                "exact" => delete::Target::Exact(ids_of(body)),
                "junk" => {
                    let cats: Vec<String> =
                        body["cats"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                    delete::Target::Exact(junk::ids(con, &cats)?)
                }
                _ => return Ok((json!({"error": "unknown target"}), 400)),
            };
            // dry_run: report how many files (all copies) and bytes would go, touch nothing
            if truthy(&body["dry_run"]) {
                return Ok((delete::plan(con, &t)?, 200));
            }
            Ok((delete::delete(con, &t)?, 200))
        }
        "/api/empty_staging" => {
            let _g = MOVE_LOCK.lock().unwrap();
            Ok((delete::empty_staging(con, STAGING_NAME)?, 200))
        }
        _ => {
            if let Some(id) = path.strip_prefix("/api/reveal/") {
                return Ok(match id.parse().ok().and_then(|id| existing_path(con, id)) {
                    Some(p) => {
                        reveal::reveal_many(&[p]);
                        (json!({"ok": true}), 200)
                    }
                    None => (json!({"error": "file not found on disk"}), 404),
                });
            }
            Ok((json!({"error": "not found"}), 404))
        }
    }
}
