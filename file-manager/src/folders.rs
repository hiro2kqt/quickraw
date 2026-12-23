//! Duplicate folders: which folders hold files that also exist somewhere else, and
//! cleaning one folder in a single step.
//!
//! Cleaning folder F removes every file inside F (subfolders included) that has an
//! identical copy outside F; the copy outside is kept. When all copies of a file are
//! inside F, one of them stays (the group's KEEP copy when it is one of them).
//! Nothing outside F is ever touched.

use crate::db::{self, meta, Res};
use crate::server::{stage, STAGING_NAME};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

/// A present member of a duplicate group.
#[derive(Clone)]
struct M {
    id: i64,
    path: String,
    size: i64,
}

/// Every duplicate group that still has 2+ copies on disk: (keep_file_id, members sorted by path).
fn groups(con: &Connection) -> Res<Vec<(i64, Vec<M>)>> {
    let mut st = con.prepare(
        "SELECT g.id, g.keep_file_id, f.id, f.path, f.size FROM dup_groups g JOIN dup_members m ON m.group_id=g.id
         JOIN files f ON f.id=m.file_id WHERE f.present=1 ORDER BY g.id, f.path",
    )?;
    let mut out: Vec<(i64, i64, Vec<M>)> = vec![];
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (gid, keep): (i64, i64) = (r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0));
        let m = M { id: r.get(2)?, path: r.get(3)?, size: r.get(4)? };
        match out.last_mut() {
            Some(g) if g.0 == gid => g.2.push(m),
            _ => out.push((gid, keep, vec![m])),
        }
    }
    Ok(out.into_iter().filter(|g| g.2.len() > 1).map(|g| (g.1, g.2)).collect())
}

fn norm(folder: &str) -> String {
    folder.trim_end_matches('\\').to_lowercase()
}

fn inside(path_lc: &str, folder_lc: &str) -> bool {
    path_lc.len() > folder_lc.len() + 1 && path_lc.starts_with(folder_lc) && path_lc.as_bytes()[folder_lc.len()] == b'\\'
}

/// The folders between a file and the scanned root (root excluded), innermost first.
fn ancestors<'a>(path: &'a str, root_lc: &str) -> Vec<&'a str> {
    let mut out = vec![];
    let mut d = &path[..path.rfind('\\').unwrap_or(0)];
    while d.len() > root_lc.len() && d.to_lowercase().starts_with(root_lc) {
        out.push(d);
        d = &d[..d.rfind('\\').unwrap_or(0)];
    }
    out
}

/// For one group and folder: which members to remove and which copy stays.
fn split<'a>(keep: i64, ms: &'a [M], folder_lc: &str) -> (Vec<&'a M>, Option<&'a M>) {
    let (inn, out): (Vec<&M>, Vec<&M>) = ms.iter().partition(|m| inside(&m.path.to_lowercase(), folder_lc));
    if inn.is_empty() {
        return (vec![], None);
    }
    if !out.is_empty() {
        let kept = out.iter().find(|m| m.id == keep).or(out.first()).copied();
        return (inn, kept);
    }
    let kept = inn.iter().find(|m| m.id == keep).or(inn.first()).copied().unwrap();
    (inn.into_iter().filter(|m| m.id != kept.id).collect(), Some(kept))
}

/// Every folder under the root that holds duplicates, with how much a clean would free.
pub fn list(con: &Connection) -> Res<Value> {
    let root = meta(con, "root");
    let root_lc = norm(&root);
    // display name and totals of every folder subtree
    let mut total: HashMap<String, (String, i64, i64)> = HashMap::new();
    {
        let mut st = con.prepare("SELECT path, size FROM files WHERE present=1")?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (p, size): (String, i64) = (r.get(0)?, r.get(1)?);
            for d in ancestors(&p, &root_lc) {
                let e = total.entry(d.to_lowercase()).or_insert_with(|| (d.to_string(), 0, 0));
                e.1 += 1;
                e.2 += size;
            }
        }
    }
    // removable files and bytes per folder subtree
    let mut rm: HashMap<String, (i64, i64)> = HashMap::new();
    for (_, ms) in groups(con)? {
        let n = ms.len() as i64;
        let mut cnt: HashMap<String, i64> = HashMap::new();
        for m in &ms {
            for d in ancestors(&m.path, &root_lc) {
                *cnt.entry(d.to_lowercase()).or_default() += 1;
            }
        }
        let size = ms[0].size;
        for (d, c) in cnt {
            let r = if c < n { c } else { c - 1 };
            if r > 0 {
                let e = rm.entry(d).or_default();
                e.0 += r;
                e.1 += r * size;
            }
        }
    }
    let mut out: Vec<Value> = rm
        .into_iter()
        .filter_map(|(d, (rf, rb))| {
            let (name, files, bytes) = total.get(&d)?.clone();
            Some(json!({"folder": name, "files": files, "bytes": bytes, "rm_files": rf, "rm_bytes": rb, "full": rf == files}))
        })
        .collect();
    out.sort_by(|a, b| b["rm_bytes"].as_i64().cmp(&a["rm_bytes"].as_i64()).then(a["folder"].as_str().cmp(&b["folder"].as_str())));
    out.truncate(3000);
    Ok(Value::from(out))
}

/// What cleaning `folder` would do: (file to remove, the identical copy that stays).
fn plan(con: &Connection, folder: &str) -> Res<Vec<(M, M)>> {
    let f = norm(folder);
    let mut out = vec![];
    for (keep, ms) in groups(con)? {
        let (rm, kept) = split(keep, &ms, &f);
        if let Some(k) = kept {
            out.extend(rm.into_iter().map(|m| (m.clone(), k.clone())));
        }
    }
    out.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    Ok(out)
}

/// Where the kept copies live, per folder, for the files a clean would remove.
fn kept_in(items: &[(M, M)]) -> Vec<Value> {
    let mut by: HashMap<String, (i64, i64)> = HashMap::new();
    for (m, k) in items {
        let e = by.entry(db::dirname(&k.path).to_string()).or_default();
        e.0 += 1;
        e.1 += m.size;
    }
    let mut v: Vec<_> = by.into_iter().collect();
    v.sort_by(|a, b| b.1 .1.cmp(&a.1 .1));
    v.into_iter().take(30).map(|(d, (n, b))| json!({"folder": d, "files": n, "bytes": b})).collect()
}

/// The files a clean of `folder` would remove (first 1000) and where their copies stay.
pub fn detail(con: &Connection, folder: &str) -> Res<Value> {
    let items = plan(con, folder)?;
    let bytes: i64 = items.iter().map(|(m, _)| m.size).sum();
    let rows: Vec<Value> = items
        .iter()
        .take(1000)
        .map(|(m, k)| json!({"id": m.id, "path": m.path, "size": m.size, "kept": k.path, "kept_id": k.id}))
        .collect();
    Ok(json!({"folder": folder, "files": items.len(), "bytes": bytes, "kept_in": kept_in(&items), "rows": rows}))
}

/// Clean `folder`: mode "move" (to <drive>\_to_delete, undoable) or "delete" (permanent).
/// Each file is skipped unless it is unchanged since the scan and its kept copy is still there.
pub fn clean(con: &Connection, folder: &str, mode: &str) -> Res<Value> {
    if folder.is_empty() || !Path::new(folder).is_dir() {
        return Ok(json!({"error": format!("not a folder: {folder}")}));
    }
    let items = plan(con, folder)?;
    let mut skipped = Vec::<(String, String)>::new();
    let mut ok_items = vec![];
    for (m, k) in items {
        if std::fs::metadata(&k.path).map(|md| md.len() as i64) .ok() != Some(k.size) {
            skipped.push((m.path, format!("kept copy missing or changed: {}", k.path)));
            continue;
        }
        if let Err(e) = crate::delete::unchanged(con, m.id)? {
            skipped.push((m.path, e));
            continue;
        }
        ok_items.push((m, k));
    }
    let res = match mode {
        "delete" => {
            let ids = ok_items.iter().map(|(m, _)| m.id).collect();
            let mut r = crate::delete::delete(con, &crate::delete::Target::Exact(ids))?;
            if let Some(s) = r["skipped"].as_array() {
                skipped.extend(s.iter().filter_map(|v| Some((v[0].as_str()?.to_string(), v[1].as_str()?.to_string()))));
            }
            r["skipped"] = json!([]);
            json!({"deleted": r["deleted"], "bytes": r["bytes"]})
        }
        "move" => {
            let batch = db::now_ms();
            let tx = con.unchecked_transaction()?;
            let (mut n, mut bytes) = (0i64, 0i64);
            for (m, k) in &ok_items {
                match stage(con, m.id, &m.path, m.size, &format!("duplicate of {}", k.path), batch)? {
                    Ok(()) => {
                        n += 1;
                        bytes += m.size;
                    }
                    Err(e) => skipped.push((m.path.clone(), e)),
                }
            }
            tx.commit()?;
            json!({"moved": n, "bytes": bytes, "staging": STAGING_NAME})
        }
        _ => return Ok(json!({"error": "mode must be move or delete"})),
    };
    let mut res = res;
    res["skipped_count"] = json!(skipped.len());
    skipped.truncate(50);
    res["skipped"] = json!(skipped);
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: i64, p: &str) -> M {
        M { id, path: p.into(), size: 10 }
    }

    #[test]
    fn split_keeps_a_copy_outside() {
        let ms = [m(1, r"D:\a\x.jpg"), m(2, r"D:\b\x.jpg"), m(3, r"D:\b\sub\x.jpg")];
        let (rm, k) = split(1, &ms, r"d:\b");
        assert_eq!(rm.iter().map(|m| m.id).collect::<Vec<_>>(), [2, 3]);
        assert_eq!(k.unwrap().id, 1);
        // a folder whose name only starts the same is not inside
        let other = [m(1, r"D:\b2\x.jpg"), m(2, r"D:\a\x.jpg")];
        let (rm, _) = split(1, &other, r"d:\b");
        assert!(rm.is_empty());
    }

    #[test]
    fn split_all_inside_keeps_one() {
        let ms = [m(1, r"D:\b\1\x.jpg"), m(2, r"D:\b\2\x.jpg"), m(3, r"D:\b\3\x.jpg")];
        let (rm, k) = split(2, &ms, r"d:\b");
        assert_eq!(k.unwrap().id, 2);
        assert_eq!(rm.iter().map(|m| m.id).collect::<Vec<_>>(), [1, 3]);
    }

    #[test]
    fn ancestors_stop_at_root() {
        assert_eq!(ancestors(r"G:\Root\a\b\x.jpg", r"g:\root"), [r"G:\Root\a\b", r"G:\Root\a"]);
        assert!(ancestors(r"G:\Root\x.jpg", r"g:\root").is_empty());
    }
}
