//! File helpers.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Extract a zip archive into `dest` (rejecting path traversal).
pub fn unzip(zip_path: &Path, dest: &Path) -> Result<()> {
    let f = std::fs::File::open(zip_path).with_context(|| format!("open {}", zip_path.display()))?;
    let mut z = zip::ZipArchive::new(f)?;
    for i in 0..z.len() {
        let mut e = z.by_index(i)?;
        let Some(rel) = e.enclosed_name() else { continue };
        let out = dest.join(rel);
        if e.is_dir() {
            std::fs::create_dir_all(&out)?;
        } else {
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            let mut w = std::fs::File::create(&out)?;
            std::io::copy(&mut e, &mut w)?;
        }
    }
    Ok(())
}

fn same_file_meta(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

/// Copy a file unless an identical-looking copy (size + mtime) already exists. Preserves mtime.
pub fn sync_file(src: &Path, dst: &Path) -> Result<bool> {
    let sm = std::fs::metadata(src)?;
    if let Ok(dm) = std::fs::metadata(dst) {
        if same_file_meta(&sm, &dm) {
            return Ok(false);
        }
    }
    if let Some(p) = dst.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::copy(src, dst).with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
    if let Ok(m) = sm.modified() {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(dst) {
            let _ = f.set_modified(m);
        }
    }
    Ok(true)
}

/// Recursively copy `src` into `dst` (only files that changed). Returns files copied.
pub fn sync_dir(src: &Path, dst: &Path) -> Result<usize> {
    let mut n = 0;
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let e = e?;
        let t = e.file_type()?;
        let to = dst.join(e.file_name());
        if t.is_dir() {
            n += sync_dir(&e.path(), &to)?;
        } else if t.is_file() {
            if sync_file(&e.path(), &to)? {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// FNV-1a 64-bit.
pub fn fnv64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// `group:artifact:version[:classifier][@ext]` -> relative maven path.
pub fn maven_path(coord: &str) -> Option<PathBuf> {
    let (coord, ext) = match coord.split_once('@') {
        Some((c, e)) => (c, e),
        None => (coord, "jar"),
    };
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let (g, a, v) = (parts[0], parts[1], parts[2]);
    let file = match parts.get(3) {
        Some(c) => format!("{a}-{v}-{c}.{ext}"),
        None => format!("{a}-{v}.{ext}"),
    };
    let mut p = PathBuf::new();
    for s in g.split('.') {
        p.push(s);
    }
    p.push(a);
    p.push(v);
    p.push(file);
    Some(p)
}

/// Path as a forward-slash string (safe inside Java @argfiles and properties).
pub fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}
