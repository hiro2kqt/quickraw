//! Which files fiv shows and in what order.

use crate::thumbs::{ext_of, is_media, IMG_EXT, RAW_EXT};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Natural order: "DSC2" before "DSC10", case-insensitive.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek(), b.peek()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut s = String::new();
                    while let Some(c) = it.peek().filter(|c| c.is_ascii_digit()) {
                        s.push(*c);
                        it.next();
                    }
                    s
                };
                let (na, nb) = (take(&mut a), take(&mut b));
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let o = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb)).then_with(|| na.len().cmp(&nb.len()));
                if o != Ordering::Equal {
                    return o;
                }
            }
            (Some(x), Some(y)) => {
                let o = x.to_lowercase().cmp(y.to_lowercase());
                if o != Ordering::Equal {
                    return o;
                }
                a.next();
                b.next();
            }
        }
    }
}

pub fn is_viewable(path: &Path) -> bool {
    let e = ext_of(path);
    let name = path.file_name().map(|n| n.to_string_lossy().starts_with("._")).unwrap_or(false);
    !name && (RAW_EXT.contains(&e.as_str()) || IMG_EXT.contains(&e.as_str()))
}

fn list(dir: &Path, keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false)).map(|e| e.path()).filter(|p| keep(p)).collect())
        .unwrap_or_default();
    v.sort_by(|a, b| natural_cmp(&a.file_name().unwrap_or_default().to_string_lossy(), &b.file_name().unwrap_or_default().to_string_lossy()));
    v
}

/// Photos fiv can show in this folder, in natural name order (RAW and JPG listed separately).
pub fn list_images(dir: &Path) -> Vec<PathBuf> {
    list(dir, is_viewable)
}

/// Every photo or video in the folder (used by the benchmark commands).
pub fn list_media(dir: &Path) -> Vec<PathBuf> {
    list(dir, |p| !p.file_name().map(|n| n.to_string_lossy().starts_with("._")).unwrap_or(false) && is_media(&ext_of(p)))
}
