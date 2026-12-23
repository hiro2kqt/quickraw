//! Permanent deletion. Cannot be undone.
//!
//! "Delete everywhere": deleting a file also deletes every identical copy of it
//! (all members of its duplicate group), in every folder.
//!
//! Safety rule, checked for every file right before deleting it: the file must
//! still be exactly as scanned (same size and modification time, and the same
//! head/middle/tail content sample when one was recorded), so nothing that
//! changed since the scan is ever deleted.

use crate::db::{self, dirname, Res};
use crate::scan::partial_hash;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

pub enum Target {
    /// Selected files, plus every identical copy of each of them.
    Files(Vec<i64>),
    /// Exactly these files, without their copies (used for junk files).
    Exact(Vec<i64>),
    /// Every copy of these duplicate groups.
    Groups(Vec<i64>),
}

struct F {
    id: i64,
    path: String,
    size: i64,
    mtime: i64,
    phash: Option<String>,
}

fn file(con: &Connection, id: i64) -> Res<Option<F>> {
    Ok(con
        .query_row("SELECT id, path, size, mtime, phash FROM files WHERE id=? AND present=1", [id], |r| {
            Ok(F { id: r.get(0)?, path: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, phash: r.get(4)? })
        })
        .optional()?)
}

fn present_members(con: &Connection, gid: i64) -> Res<Vec<i64>> {
    let mut st = con.prepare_cached(
        "SELECT f.id FROM dup_members m JOIN files f ON f.id=m.file_id WHERE m.group_id=? AND f.present=1 ORDER BY f.path",
    )?;
    let r = st.query_map([gid], |r| r.get(0))?;
    Ok(r.collect::<Result<_, _>>()?)
}

/// Expand the target into the full list of file ids to delete (all copies), in a stable order.
fn resolve(con: &Connection, t: &Target) -> Res<Vec<i64>> {
    let mut out: Vec<i64> = vec![];
    let mut seen = HashSet::new();
    let mut push = |id: i64, out: &mut Vec<i64>| {
        if seen.insert(id) {
            out.push(id)
        }
    };
    match t {
        Target::Exact(ids) => {
            for &id in ids {
                if file(con, id)?.is_some() {
                    push(id, &mut out);
                }
            }
        }
        Target::Groups(gs) => {
            for &g in gs {
                for f in present_members(con, g)? {
                    push(f, &mut out);
                }
            }
        }
        Target::Files(ids) => {
            for &fid in ids {
                let gid: Option<i64> =
                    con.query_row("SELECT group_id FROM dup_members WHERE file_id=?", [fid], |r| r.get(0)).optional()?;
                match gid {
                    Some(g) => {
                        for f in present_members(con, g)? {
                            push(f, &mut out);
                        }
                    }
                    None => {
                        if file(con, fid)?.is_some() {
                            push(fid, &mut out);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn mtime_of(md: &std::fs::Metadata) -> i64 {
    md.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(-1)
}

/// The file must be on disk exactly as it was scanned.
fn check(f: &F) -> Result<(), String> {
    let md = std::fs::metadata(&f.path).map_err(|_| "missing on disk".to_string())?;
    if !md.is_file() || md.len() as i64 != f.size {
        return Err("size changed since scan".into());
    }
    if mtime_of(&md) != f.mtime {
        return Err("modified since scan".into());
    }
    if let Some(p) = &f.phash {
        let h = partial_hash(&f.path, f.size as u64).map_err(|e| format!("cannot read: {e}"))?;
        if &h != p {
            return Err("content changed since scan".into());
        }
    }
    Ok(())
}

/// Is the file still on disk exactly as scanned? Inner Err: what changed.
pub fn unchanged(con: &Connection, id: i64) -> Res<Result<(), String>> {
    Ok(match file(con, id)? {
        Some(f) => check(&f),
        None => Err("not in the scan any more".into()),
    })
}

/// Preview what a delete would remove: number of files and bytes (nothing is touched).
pub fn plan(con: &Connection, t: &Target) -> Res<Value> {
    let ids = resolve(con, t)?;
    let mut bytes = 0i64;
    for &id in &ids {
        if let Some(f) = file(con, id)? {
            bytes += f.size;
        }
    }
    Ok(json!({"files": ids.len(), "bytes": bytes}))
}

/// Permanently delete the target and all its copies. Returns a summary for the UI.
pub fn delete(con: &Connection, t: &Target) -> Res<Value> {
    let ids = resolve(con, t)?;
    let now = db::now();
    let batch = db::now_ms();
    let (mut n, mut bytes, mut deleted_ids, mut deleted_paths) = (0i64, 0i64, vec![], vec![]);
    // one transaction: deleting thousands of small files must not wait on a disk sync each
    let tx = con.unchecked_transaction()?;
    let mut skipped = Vec::<(String, String)>::new();
    for id in ids {
        let Some(f) = file(con, id)? else { continue };
        if let Err(e) = check(&f) {
            skipped.push((f.path, e));
            continue;
        }
        if let Err(e) = std::fs::remove_file(&f.path) {
            skipped.push((f.path, e.to_string()));
            continue;
        }
        con.execute("UPDATE files SET present=0, moved_to=NULL, deleted_at=? WHERE id=?", params![now, f.id])?;
        con.execute(
            "INSERT INTO actions(ts,action,src,dst,size,note,batch) VALUES(?,?,?,?,?,?,?)",
            params![now, "delete", f.path, "", f.size, "deleted permanently", batch],
        )?;
        deleted_ids.push(f.id);
        deleted_paths.push(f.path);
        n += 1;
        bytes += f.size;
    }
    tx.commit()?;
    crate::junk::prune_empty_dirs(&db::meta(con, "root"), &deleted_paths);
    let sc = skipped.len();
    skipped.truncate(50);
    Ok(json!({"deleted": n, "bytes": bytes, "deleted_ids": deleted_ids, "skipped": skipped, "skipped_count": sc}))
}

/// Permanently delete everything previously moved to <drive>\_to_delete by this tool.
pub fn empty_staging(con: &Connection, staging_name: &str) -> Res<Value> {
    let rows: Vec<(i64, String, i64)> = {
        let mut st = con.prepare("SELECT id, moved_to, size FROM files WHERE moved_to IS NOT NULL")?;
        let r = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        r.collect::<Result<_, _>>()?
    };
    let now = db::now();
    let batch = db::now_ms();
    let (mut n, mut bytes, mut failed, mut dirs) = (0i64, 0i64, Vec::<(String, String)>::new(), HashSet::new());
    let marker = format!("\\{staging_name}\\").to_lowercase();
    for (id, path, size) in rows {
        // only ever touch files inside the staging folder
        if !path.to_lowercase().contains(&marker) {
            failed.push((path, "not inside the staging folder".into()));
            continue;
        }
        if Path::new(&path).exists() {
            if let Err(e) = std::fs::remove_file(&path) {
                failed.push((path, e.to_string()));
                continue;
            }
            n += 1;
            bytes += size;
        }
        dirs.insert(dirname(&path).to_string());
        con.execute("UPDATE files SET moved_to=NULL, deleted_at=? WHERE id=?", params![now, id])?;
        con.execute(
            "INSERT INTO actions(ts,action,src,dst,size,note,batch) VALUES(?,?,?,?,?,?,?)",
            params![now, "delete", path, "", size, "emptied from staging", batch],
        )?;
    }
    // moves that were emptied can no longer be undone
    con.execute("UPDATE actions SET action='move-deleted' WHERE action='move'", [])?;
    // remove the now-empty folders, deepest first, up to and including the staging root
    let root_suffix = &marker[..marker.len() - 1];
    let mut dirs: Vec<String> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.len()));
    for d in dirs {
        let mut cur = d.as_str();
        while cur.to_lowercase().contains(&marker) || cur.to_lowercase().ends_with(root_suffix) {
            if std::fs::remove_dir(cur).is_err() {
                break; // not empty (or already gone): leave it
            }
            cur = dirname(cur);
        }
    }
    failed.truncate(50);
    Ok(json!({"deleted": n, "bytes": bytes, "failed": failed}))
}
