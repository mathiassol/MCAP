//! Thin ureq wrapper: agents with short timeouts, friendly error mapping, streaming download.

use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use sha2::{Digest, Sha256};
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

use crate::error::{Error, IoContext, Result};

/// Upper bound for any single download (the app binary is tens of MB at most).
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;

pub(crate) fn user_agent() -> String {
    format!("MCAP-updater/{} (+https://github.com/{})", env!("CARGO_PKG_VERSION"), crate::REPO)
}

fn base() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    Agent::config_builder()
        .user_agent(user_agent())
        .http_status_as_error(false)
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
}

/// Metadata requests: fail fast so a startup check never hangs.
pub(crate) fn api_agent() -> Agent {
    base()
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .new_agent()
}

/// Same timeouts as [`api_agent`] but never follows redirects (to read `Location`).
pub(crate) fn no_redirect_agent() -> Agent {
    base()
        .timeout_connect(Some(Duration::from_secs(6)))
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .new_agent()
}

/// Large downloads: no global cap, but a stalled read fails after 30 s.
pub(crate) fn download_agent() -> Agent {
    base()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .new_agent()
}

pub(crate) fn map_err(e: ureq::Error) -> Error {
    match e {
        ureq::Error::HostNotFound => Error::Offline("host not found".into()),
        ureq::Error::ConnectionFailed => Error::Offline("connection failed".into()),
        ureq::Error::Timeout(t) => Error::Offline(format!("timed out ({t})")),
        ureq::Error::Io(io) => Error::Offline(io.to_string()),
        other => Error::Http(other.to_string()),
    }
}

/// GET a small text body (≤ 1 MiB) and return `(status, body)`.
pub(crate) fn get_text(agent: &Agent, url: &str, accept: &str) -> Result<(u16, String)> {
    let mut resp = agent.get(url).header("Accept", accept).call().map_err(map_err)?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .map_err(map_err)?;
    Ok((status, body))
}

/// Streams `url` into `dest` (created/truncated), reporting `(downloaded, total)` to
/// `progress`, and returns the lower-case hex SHA-256 of the bytes written.
pub fn download_to_file(url: &str, dest: &Path, progress: &mut dyn FnMut(u64, Option<u64>)) -> Result<String> {
    log::info!("download {url} -> {}", dest.display());
    let mut resp = download_agent().get(url).call().map_err(map_err)?;
    let status = resp.status().as_u16();
    if status == 404 {
        return Err(Error::Http(format!("{url} was not found (404)")));
    }
    if status != 200 {
        return Err(Error::Http(format!("HTTP {status} for {url}")));
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let mut reader = resp.body_mut().with_config().limit(MAX_DOWNLOAD).reader();
    let mut file = std::fs::File::create(dest).ctx(|| format!("create {}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 128 * 1024];
    let mut done = 0u64;
    progress(0, total);
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Offline(format!("download interrupted: {e}"))),
        };
        file.write_all(&buf[..n]).ctx(|| format!("write {}", dest.display()))?;
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done, total);
    }
    file.sync_all().ctx(|| format!("flush {}", dest.display()))?;
    if let Some(t) = total
        && t != done
    {
        return Err(Error::Http(format!("download truncated ({done} of {t} bytes)")));
    }
    Ok(crate::sha::hex(&hasher.finalize()))
}
