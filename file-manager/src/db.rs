//! SQLite schema and small helpers shared by the scanner and the server.

use rusqlite::types::ValueRef;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value};
use std::path::Path;
use std::time::Duration;

pub type Res<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS files(
  id INTEGER PRIMARY KEY,
  path TEXT UNIQUE NOT NULL,
  folder TEXT NOT NULL,
  name TEXT NOT NULL,
  ext TEXT,
  kind TEXT,
  size INTEGER,
  mtime INTEGER,
  phash TEXT,           -- sampled hash (head/middle/tail)
  hash TEXT,            -- full-content hash (blake2b-160)
  present INTEGER DEFAULT 1,
  seen_at INTEGER
);
CREATE INDEX IF NOT EXISTS ix_files_folder ON files(folder);
CREATE INDEX IF NOT EXISTS ix_files_hash ON files(hash);
CREATE INDEX IF NOT EXISTS ix_files_size ON files(size);
CREATE TABLE IF NOT EXISTS dup_groups(
  id INTEGER PRIMARY KEY,
  hash TEXT UNIQUE NOT NULL,
  size INTEGER,
  kind TEXT,
  copies INTEGER,
  tier TEXT,            -- A: safe to remove, B: needs review
  section TEXT,         -- "remove folder -> keep folder" (default choice)
  keep_file_id INTEGER, -- the copy to keep (can be changed in the UI)
  approved INTEGER DEFAULT 0,
  updated_at INTEGER
);
CREATE TABLE IF NOT EXISTS dup_members(
  group_id INTEGER, file_id INTEGER,
  PRIMARY KEY(group_id, file_id)
);
CREATE TABLE IF NOT EXISTS actions(
  id INTEGER PRIMARY KEY, ts INTEGER, action TEXT, src TEXT, dst TEXT, size INTEGER, note TEXT
);
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT);
"#;

pub fn open(home: &Path) -> Res<Connection> {
    let con = Connection::open(home.join("files.db"))?;
    con.busy_timeout(Duration::from_secs(30))?;
    Ok(con)
}

/// Create tables and add columns that later versions introduced.
pub fn migrate(con: &Connection) -> Res<()> {
    con.execute_batch(SCHEMA)?;
    let has = |table: &str, col: &str| -> Res<bool> {
        let mut st = con.prepare(&format!("PRAGMA table_info({table})"))?;
        let names: Vec<String> = st.query_map([], |r| r.get::<_, String>(1))?.collect::<Result<_, _>>()?;
        Ok(names.iter().any(|n| n == col))
    };
    if !has("files", "moved_to")? {
        con.execute("ALTER TABLE files ADD COLUMN moved_to TEXT", [])?;
    }
    if !has("files", "deleted_at")? {
        con.execute("ALTER TABLE files ADD COLUMN deleted_at INTEGER", [])?;
    }
    if !has("actions", "batch")? {
        con.execute("ALTER TABLE actions ADD COLUMN batch INTEGER", [])?;
    }
    Ok(())
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn meta(con: &Connection, key: &str) -> String {
    con.query_row("SELECT value FROM meta WHERE key=?", [key], |r| r.get::<_, String>(0)).unwrap_or_default()
}

/// Convert one result row into a JSON object keyed by column name.
pub fn row_json(row: &Row) -> rusqlite::Result<Value> {
    let st = row.as_ref();
    let mut m = Map::new();
    for i in 0..st.column_count() {
        let v = match row.get_ref(i)? {
            ValueRef::Null => Value::Null,
            ValueRef::Integer(n) => Value::from(n),
            ValueRef::Real(f) => Value::from(f),
            ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(_) => Value::Null,
        };
        m.insert(st.column_name(i)?.to_string(), v);
    }
    Ok(Value::Object(m))
}

/// Run a query and return every row as a JSON object.
pub fn query_json(con: &Connection, sql: &str, params: &[rusqlite::types::Value]) -> Res<Vec<Value>> {
    let mut st = con.prepare(sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(params.iter()), row_json)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Windows-style dirname: "G:\a\b.txt" -> "G:\a", "G:\a" -> "G:\".
pub fn dirname(p: &str) -> &str {
    match p.rfind('\\') {
        Some(i) if i <= 2 && p.as_bytes().get(1) == Some(&b':') => &p[..=i],
        Some(i) => &p[..i],
        None => "",
    }
}

pub fn basename(p: &str) -> &str {
    p.rsplit('\\').next().unwrap_or(p)
}
