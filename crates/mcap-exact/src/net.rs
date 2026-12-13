//! Small blocking HTTP helpers on top of `ureq`.

use anyhow::{Context, Result, bail};
use sha1::Digest;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

fn agent() -> &'static ureq::Agent {
    static A: OnceLock<ureq::Agent> = OnceLock::new();
    A.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .timeout_per_read(Some(Duration::from_secs(60)))
            .user_agent("MCAP-exact/0.1 (+https://github.com/mathiassol/MCAP)")
            .build()
            .into()
    })
}

pub fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T> {
    let mut last = None;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500 * attempt));
        }
        match agent().get(url).call() {
            Ok(mut r) => {
                return r
                    .body_mut()
                    .with_config()
                    .limit(64 << 20)
                    .read_json::<T>()
                    .with_context(|| format!("parse JSON from {url}"));
            }
            Err(e) => last = Some(e),
        }
    }
    Err(anyhow::anyhow!("GET {url}: {}", last.map(|e| e.to_string()).unwrap_or_default()))
}

#[derive(Clone, Copy)]
pub enum Hash<'a> {
    None,
    Sha1(&'a str),
    Sha256(&'a str),
}

/// Download `url` to `dest` atomically (via `dest.part`), verifying the hash if given.
/// `progress(done, total)` is called periodically.
pub fn download(url: &str, dest: &Path, hash: Hash, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()> {
    if let Some(p) = dest.parent() {
        std::fs::create_dir_all(p)?;
    }
    let mut last_err = None;
    for attempt in 0..3u64 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1000 * attempt));
        }
        match download_once(url, dest, hash, progress) {
            Ok(()) => return Ok(()),
            Err(e) => {
                log::warn!("download {url} failed (attempt {}): {e:#}", attempt + 1);
                last_err = Some(e)
            }
        }
    }
    Err(last_err.unwrap())
}

fn download_once(url: &str, dest: &Path, hash: Hash, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<()> {
    let mut resp = agent().get(url).call().with_context(|| format!("GET {url}"))?;
    let total = resp.body().content_length();
    let part = dest.with_extension(format!(
        "{}part",
        dest.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()
    ));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&part).with_context(|| format!("create {}", part.display()))?);
    let mut rd = resp.body_mut().as_reader();
    let mut buf = vec![0u8; 256 * 1024];
    let mut done = 0u64;
    let mut s1 = sha1::Sha1::new();
    let mut s256 = sha2::Sha256::new();
    let mut last = Instant::now();
    progress(0, total);
    loop {
        let n = rd.read(&mut buf)?;
        if n == 0 {
            break;
        }
        match hash {
            Hash::Sha1(_) => s1.update(&buf[..n]),
            Hash::Sha256(_) => sha2::Digest::update(&mut s256, &buf[..n]),
            Hash::None => {}
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if last.elapsed() > Duration::from_millis(200) {
            progress(done, total);
            last = Instant::now();
        }
    }
    out.flush()?;
    drop(out);
    if let Some(t) = total {
        if t != done {
            let _ = std::fs::remove_file(&part);
            bail!("short download of {url}: {done} of {t} bytes");
        }
    }
    let ok = match hash {
        Hash::None => true,
        Hash::Sha1(h) => hex(&s1.finalize()).eq_ignore_ascii_case(h),
        Hash::Sha256(h) => hex(&sha2::Digest::finalize(s256)).eq_ignore_ascii_case(h),
    };
    if !ok {
        let _ = std::fs::remove_file(&part);
        bail!("hash mismatch for {url}");
    }
    progress(done, Some(done));
    let _ = std::fs::remove_file(dest);
    std::fs::rename(&part, dest).with_context(|| format!("rename to {}", dest.display()))?;
    Ok(())
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
