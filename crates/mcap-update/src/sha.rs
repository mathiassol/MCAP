use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::error::{Error, IoContext, Result};

/// Parses the body of a `*.sha256` asset. The contract is "hex digest only", but the
/// common `sha256sum` form (`<hex>  <file>`) and a UTF-8 BOM / trailing newline are tolerated.
pub fn parse_sha256_file(body: &str) -> Result<String> {
    let token = body
        .trim_start_matches('\u{feff}')
        .split_whitespace()
        .next()
        .unwrap_or("");
    let token = token.strip_prefix('*').unwrap_or(token);
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(token.to_ascii_lowercase())
    } else {
        Err(Error::BadRelease(format!("{} is not a SHA-256 hex digest", crate::ASSET_SHA256)))
    }
}

/// Lower-case hex SHA-256 of a file.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).ctx(|| format!("open {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).ctx(|| format!("read {}", path.display()))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex(&h.finalize()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn parses_digest_variants() {
        assert_eq!(parse_sha256_file(ABC).unwrap(), ABC);
        assert_eq!(parse_sha256_file(&format!("{}\r\n", ABC.to_uppercase())).unwrap(), ABC);
        assert_eq!(parse_sha256_file(&format!("\u{feff}{ABC}  MCAP.exe\n")).unwrap(), ABC);
        assert_eq!(parse_sha256_file(&format!("{ABC} *MCAP.exe")).unwrap(), ABC);
    }

    #[test]
    fn rejects_bad_digests() {
        for bad in ["", "abc", &ABC[..63], &format!("{ABC}0"), &ABC.replace('a', "g"), "<html>Not Found</html>"] {
            assert!(parse_sha256_file(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hashes_files() {
        let dir = std::env::temp_dir().join(format!("mcap-sha-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("abc.bin");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(sha256_file(&p).unwrap(), ABC);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
