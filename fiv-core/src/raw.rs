//! JPEG previews embedded in RAW files.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

fn rd16(b: &[u8], le: bool) -> u32 {
    let a = [b[0], b[1]];
    (if le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }) as u32
}
fn rd32(b: &[u8], le: bool) -> u32 {
    let a = [b[0], b[1], b[2], b[3]];
    if le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
}

/// (offset, length) of JPEGs embedded in a TIFF-based RAW file (ARW, DNG, NEF...).
fn tiff_jpegs<R: Read + Seek>(f: &mut R, size: u64) -> Vec<(u64, u64)> {
    let mut hdr = [0u8; 8];
    if f.seek(SeekFrom::Start(0)).is_err() || f.read_exact(&mut hdr).is_err() {
        return vec![];
    }
    let le = match &hdr[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return vec![],
    };
    let mut out = vec![];
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![rd32(&hdr[4..8], le) as u64];
    while let Some(off) = todo.pop() {
        if seen.len() >= 32 || off == 0 || off >= size || !seen.insert(off) {
            continue;
        }
        let mut nb = [0u8; 2];
        if f.seek(SeekFrom::Start(off)).is_err() || f.read_exact(&mut nb).is_err() {
            continue;
        }
        let n = rd16(&nb, le) as usize;
        if n > 500 {
            continue;
        }
        let mut ent = vec![0u8; n * 12 + 4];
        if f.read_exact(&mut ent).is_err() {
            continue;
        }
        let (mut jo, mut jl, mut so, mut sl, mut comp) = (None, None, None, None, None);
        let mut subs: Vec<u64> = vec![];
        for i in 0..n {
            let e = &ent[i * 12..i * 12 + 12];
            let (tag, typ, cnt) = (rd16(&e[0..2], le), rd16(&e[2..4], le), rd32(&e[4..8], le));
            let single = match (typ, cnt) {
                (3, 1) => Some(rd16(&e[8..10], le) as u64),
                (4 | 13, 1) => Some(rd32(&e[8..12], le) as u64),
                _ => None,
            };
            match tag {
                0x201 => jo = single,
                0x202 => jl = single,
                0x111 => so = single,
                0x117 => sl = single,
                0x103 => comp = single,
                0x14A => {
                    if let Some(v) = single {
                        subs.push(v)
                    } else if matches!(typ, 4 | 13) && cnt > 1 && cnt < 64 {
                        let p = rd32(&e[8..12], le) as u64;
                        let mut buf = vec![0u8; cnt as usize * 4];
                        let cur = f.stream_position().unwrap_or(0);
                        if f.seek(SeekFrom::Start(p)).is_ok() && f.read_exact(&mut buf).is_ok() {
                            subs.extend(buf.chunks(4).map(|c| rd32(c, le) as u64));
                        }
                        let _ = f.seek(SeekFrom::Start(cur));
                    }
                }
                _ => {}
            }
        }
        if let (Some(o), Some(l)) = (jo, jl) {
            out.push((o, l));
        }
        if let (Some(o), Some(l), Some(6 | 7)) = (so, sl, comp) {
            out.push((o, l));
        }
        todo.extend(subs);
        todo.push(rd32(&ent[n * 12..n * 12 + 4], le) as u64);
    }
    out.into_iter().filter(|&(o, l)| o > 0 && o < size && l > 1000).collect()
}

/// The largest JPEG preview embedded in a RAW file.
pub fn raw_preview_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    preview(&mut f, size)
}

/// The largest JPEG preview embedded in RAW data (Fuji RAF, or TIFF-based: ARW, DNG, NEF, CR2...).
pub fn preview<R: Read + Seek>(f: &mut R, size: u64) -> Option<Vec<u8>> {
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut head = [0u8; 100];
    f.read_exact(&mut head).ok()?;
    if head.starts_with(b"FUJIFILMCCD-RAW") {
        let off = u32::from_be_bytes(head[84..88].try_into().ok()?) as u64;
        let len = u32::from_be_bytes(head[88..92].try_into().ok()?) as u64;
        // never trust the header: the preview must lie inside the file
        if len < 4 || off.checked_add(len)? > size {
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        f.seek(SeekFrom::Start(off)).ok()?;
        f.read_exact(&mut buf).ok()?;
        return Some(buf);
    }
    let (off, len) = *tiff_jpegs(f, size).iter().max_by_key(|x| x.1)?;
    let mut buf = vec![0u8; len.min(size - off) as usize];
    f.seek(SeekFrom::Start(off)).ok()?;
    f.read_exact(&mut buf).ok()?;
    buf.starts_with(&[0xFF, 0xD8]).then_some(buf)
}


/// Last resort for RAW layouts we do not parse: the largest complete JPEG found in
/// the first 8 MB of the file. Slower (reads up to 8 MB) - only use when `preview` fails.
pub fn scan_for_jpeg(path: &Path) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    File::open(path).ok()?.take(8 << 20).read_to_end(&mut buf).ok()?;
    let find = |hay: &[u8], pat: &[u8], from: usize| hay.get(from..)?.windows(pat.len()).position(|w| w == pat).map(|i| i + from);
    let (mut best, mut i) = (None::<(usize, usize)>, find(&buf, &[0xFF, 0xD8, 0xFF], 1));
    while let Some(s) = i {
        let Some(e) = find(&buf, &[0xFF, 0xD9], s) else { break };
        if best.map_or(true, |(a, b)| e + 2 - s > b - a) {
            best = Some((s, e + 2));
        }
        i = find(&buf, &[0xFF, 0xD8, 0xFF], e);
    }
    best.map(|(a, b)| buf[a..b].to_vec())
}

/// The largest secondary image of a JPEG's Multi-Picture Format block (APP2 "MPF"):
/// Sony cameras store a 1616 px preview there. Reads the first 256 KB plus the preview.
pub fn mpf_preview(path: &Path) -> Option<Vec<u8>> {
    let mut f = File::open(path).ok()?;
    let size = f.metadata().ok()?.len();
    let mut head = vec![0u8; 256 * 1024];
    let n = f.read(&mut head).ok()?;
    head.truncate(n);
    if !head.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    // walk the JPEG segments up to the image data, looking for APP2 "MPF\0"
    let mut i = 2;
    let tiff = loop {
        if i + 4 > head.len() || head[i] != 0xFF {
            return None;
        }
        let marker = head[i + 1];
        let len = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
        if marker == 0xE2 && head.get(i + 4..i + 8) == Some(b"MPF\0") {
            break i + 8;
        }
        if marker == 0xDA {
            return None;
        }
        i += 2 + len;
    };
    let t = head.get(tiff..)?;
    let le = match t.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |o: usize| t.get(o..o + 2).map(|b| rd16(b, le));
    let u32_at = |o: usize| t.get(o..o + 4).map(|b| rd32(b, le));
    let ifd = u32_at(4)? as usize;
    let count = u16_at(ifd)? as usize;
    let mut entries = None;
    for k in 0..count.min(64) {
        let e = ifd + 2 + k * 12;
        if u16_at(e)? == 0xB002 {
            entries = Some((u32_at(e + 4)? as usize, u32_at(e + 8)? as usize));
        }
    }
    let (bytes, off) = entries?;
    // 16-byte MP entries: attribute, size, offset (relative to the MPF header; 0 = main image)
    let (mut best_len, mut best_off) = (0u64, 0u64);
    for j in 0..(bytes / 16).min(16) {
        let e = off + j * 16;
        let (len, rel) = (u32_at(e + 4)? as u64, u32_at(e + 8)? as u64);
        if rel != 0 && len > best_len {
            (best_len, best_off) = (len, tiff as u64 + rel);
        }
    }
    if best_len < 1000 || best_off.checked_add(best_len)? > size {
        return None;
    }
    let mut buf = vec![0u8; best_len as usize];
    f.seek(SeekFrom::Start(best_off)).ok()?;
    f.read_exact(&mut buf).ok()?;
    buf.starts_with(&[0xFF, 0xD8]).then_some(buf)
}

/// True when the data starts like a RAW file we can read previews from.
pub fn is_supported_raw(head: &[u8]) -> bool {
    head.starts_with(b"FUJIFILMCCD-RAW") || head.starts_with(b"II*\0") || head.starts_with(b"MM\0*")
}
