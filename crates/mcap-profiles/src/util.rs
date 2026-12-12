//! Small helpers shared by the launcher readers.

use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

pub fn appdata() -> Option<PathBuf> {
    env_dir("APPDATA")
}
pub fn local_appdata() -> Option<PathBuf> {
    env_dir("LOCALAPPDATA")
}
pub fn home() -> Option<PathBuf> {
    env_dir("USERPROFILE").or_else(|| env_dir("HOME"))
}

/// Case-insensitive, separator-normalized path key for deduplication.
pub fn norm_path(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase()
}

pub fn read_json(path: &Path) -> Option<Value> {
    let b = std::fs::read(path).ok()?;
    parse_json_lenient(&b)
}

/// Parse JSON, tolerating a UTF-8 BOM, `//` and `/* */` comments, trailing commas and raw
/// control characters inside strings (all seen in the wild in mod metadata/configs).
pub fn parse_json_lenient(b: &[u8]) -> Option<Value> {
    let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(b);
    if let Ok(v) = serde_json::from_slice(b) {
        return Some(v);
    }
    let s = String::from_utf8_lossy(b);
    serde_json::from_str(&clean_json(&s)).ok()
}

fn clean_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut in_str = false;
    while i < c.len() {
        let ch = c[i];
        if in_str {
            match ch {
                '\\' => {
                    out.push(ch);
                    if i + 1 < c.len() {
                        out.push(c[i + 1]);
                    }
                    i += 2;
                    continue;
                }
                '"' => in_str = false,
                '\n' => {
                    out.push_str("\\n");
                    i += 1;
                    continue;
                }
                '\r' => {
                    i += 1;
                    continue;
                }
                '\t' => {
                    out.push_str("\\t");
                    i += 1;
                    continue;
                }
                _ => {}
            }
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' {
            in_str = true;
        } else if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        } else if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        } else if ch == ',' {
            // Drop trailing commas.
            let mut j = i + 1;
            while j < c.len() && c[j].is_whitespace() {
                j += 1;
            }
            if j < c.len() && (c[j] == '}' || c[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

/// `key=value` lines (MultiMC/Prism `instance.cfg`); section headers are ignored.
pub fn parse_ini(text: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            m.insert(k.trim().to_string(), unquote(v.trim()).to_string());
        }
    }
    m
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

/// Parse an ISO-8601 / RFC-3339 timestamp to Unix milliseconds.
/// Accepts `YYYY-MM-DD[THH:MM[:SS[.fff…]]][Z|±HH:MM|±HHMM]`; no offset means UTC.
pub fn parse_iso8601_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse().ok() };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (mut h, mut mi, mut sec, mut ms) = (0, 0, 0, 0i64);
    let mut rest = &s[10..];
    if let Some(r) = rest.strip_prefix(['T', 't', ' ']) {
        let rb = r.as_bytes();
        if rb.len() >= 5 && rb[2] == b':' {
            h = r[0..2].parse().ok()?;
            mi = r[3..5].parse().ok()?;
            rest = &r[5..];
            if rest.starts_with(':') && rest.len() >= 3 {
                sec = rest[1..3].parse().ok()?;
                rest = &rest[3..];
                if let Some(fr) = rest.strip_prefix(['.', ',']) {
                    let digits: String = fr.chars().take_while(|c| c.is_ascii_digit()).collect();
                    let mut f = digits.clone();
                    f.truncate(3);
                    while f.len() < 3 {
                        f.push('0');
                    }
                    ms = f.parse().unwrap_or(0);
                    rest = &fr[digits.len()..];
                }
            }
        } else {
            return None;
        }
    }
    let mut off_min = 0i64;
    let rest = rest.trim();
    if !rest.is_empty() && rest != "Z" && rest != "z" {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let digits: String = rest[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() < 2 {
            return None;
        }
        let oh: i64 = digits[0..2].parse().ok()?;
        let om: i64 = digits.get(2..4).and_then(|x| x.parse().ok()).unwrap_or(0);
        off_min = sign * (oh * 60 + om);
    }
    let days = days_from_civil(y, mo, d);
    Some(((days * 86400 + h * 3600 + mi * 60 + sec) - off_min * 60) * 1000 + ms)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Normalize a timestamp that may be in seconds or milliseconds to milliseconds.
pub fn to_ms(v: i64) -> Option<i64> {
    if v <= 0 {
        None
    } else if v < 100_000_000_000 {
        Some(v * 1000)
    } else {
        Some(v)
    }
}

/// A JSON value that is a timestamp: number (s or ms) or ISO string.
pub fn json_time_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => to_ms(n.as_i64().or_else(|| n.as_f64().map(|f| f as i64))?),
        Value::String(s) => parse_iso8601_ms(s).or_else(|| s.parse::<i64>().ok().and_then(to_ms)),
        _ => None,
    }
}

pub fn mtime_ms(p: &Path) -> Option<i64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(m.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// Datapacks inside a folder: sub-folders containing `data/` or `pack.mcmeta`, and `.zip`/`.jar` files.
pub fn list_packs(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            if p.is_dir() {
                p.join("data").is_dir() || p.join("pack.mcmeta").is_file()
            } else {
                let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                e == "zip" || e == "jar"
            }
        })
        .collect();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

/// Turn a NeoForge version (e.g. "21.1.268", "20.4.80-beta", "26.3.1.5") into the MC version.
pub fn mc_from_neoforge(v: &str) -> Option<String> {
    let mut it = v.split(['.', '-']);
    let major: u32 = it.next()?.parse().ok()?;
    let minor: u32 = it.next()?.parse().ok()?;
    if major >= 25 {
        // Year-based versioning (26.x): NeoForge mirrors the game version.
        let patch = it.next().and_then(|p| p.parse::<u32>().ok());
        return Some(match patch {
            Some(p) if p > 0 && v.split('.').count() > 3 => format!("{major}.{minor}.{p}"),
            _ => format!("{major}.{minor}"),
        });
    }
    Some(if minor == 0 { format!("1.{major}") } else { format!("1.{major}.{minor}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn iso() {
        assert_eq!(parse_iso8601_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_ms("2024-01-01T00:00:00.500Z"), Some(1704067200500));
        assert_eq!(parse_iso8601_ms("2024-01-01T01:00:00+01:00"), Some(1704067200000));
        assert_eq!(parse_iso8601_ms("2024-01-01"), Some(1704067200000));
        assert_eq!(parse_iso8601_ms("garbage"), None);
    }
    #[test]
    fn lenient() {
        let v = parse_json_lenient(b"{ // c\n \"a\": \"x\ny\", /* b */ \"b\": [1,2,],}").unwrap();
        assert_eq!(v["a"], "x\ny");
        assert_eq!(v["b"][1], 2);
    }
    #[test]
    fn neo() {
        assert_eq!(mc_from_neoforge("21.1.268").as_deref(), Some("1.21.1"));
        assert_eq!(mc_from_neoforge("21.0.10-beta").as_deref(), Some("1.21"));
        assert_eq!(mc_from_neoforge("20.4.80").as_deref(), Some("1.20.4"));
    }
    #[test]
    fn ini() {
        let m = parse_ini("[General]\nname=My Pack\niconKey=\"flame\"\n");
        assert_eq!(m["name"], "My Pack");
        assert_eq!(m["iconKey"], "flame");
    }
}
