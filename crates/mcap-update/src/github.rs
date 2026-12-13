//! "Which release is latest?" via the GitHub REST API, with a redirect-based fallback
//! that keeps working when the unauthenticated API rate limit (60 req/h/IP) is exhausted.

use serde::Deserialize;

use crate::error::{Error, Result};
use crate::http;
use crate::version::Version;
use crate::{ASSET_EXE, ASSET_SETUP, ASSET_SHA256, REPO};

/// Where the release metadata came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseSource {
    /// `api.github.com/.../releases/latest` (has asset sizes).
    Api,
    /// The `releases/latest/download/MCAP.exe` redirect (API unavailable / rate limited).
    Redirect,
}

/// A published release that satisfies the asset contract.
#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    /// Direct download URL of `MCAP.exe`.
    pub exe_url: String,
    /// Direct download URL of `MCAP.exe.sha256`.
    pub sha256_url: String,
    /// Direct download URL of `MCAP-Setup.exe`, if listed.
    pub setup_url: Option<String>,
    /// Size of `MCAP.exe` in bytes when known (API only).
    pub exe_size: Option<u64>,
    /// Human-facing release page.
    pub html_url: String,
    pub source: ReleaseSource,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn api_url() -> String {
    // Test hook: point the lookup at a local mock (e.g. `http://127.0.0.1:8765/latest.json`).
    std::env::var("MCAP_RELEASE_API")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("https://api.github.com/repos/{REPO}/releases/latest"))
}

/// Selects the contract assets out of a GitHub "release" JSON document.
pub(crate) fn parse_release_json(json: &str) -> Result<Release> {
    let r: ApiRelease = serde_json::from_str(json).map_err(|e| Error::BadRelease(e.to_string()))?;
    if r.draft {
        return Err(Error::NoRelease);
    }
    let version = Version::parse(&r.tag_name)
        .ok_or_else(|| Error::BadRelease(format!("tag {:?} is not a semver version", r.tag_name)))?;
    let find = |name: &str| r.assets.iter().find(|a| a.name.eq_ignore_ascii_case(name));
    let exe = find(ASSET_EXE).ok_or(Error::MissingAsset(ASSET_EXE))?;
    let sha = find(ASSET_SHA256).ok_or(Error::MissingAsset(ASSET_SHA256))?;
    Ok(Release {
        tag: r.tag_name.clone(),
        version,
        exe_url: exe.browser_download_url.clone(),
        sha256_url: sha.browser_download_url.clone(),
        setup_url: find(ASSET_SETUP).map(|a| a.browser_download_url.clone()),
        exe_size: (exe.size > 0).then_some(exe.size),
        html_url: if r.html_url.is_empty() {
            format!("https://github.com/{REPO}/releases/tag/{}", r.tag_name)
        } else {
            r.html_url
        },
        source: ReleaseSource::Api,
    })
}

/// Extracts the tag from a `.../releases/download/<tag>/<asset>` redirect target.
pub(crate) fn tag_from_download_location(location: &str) -> Option<&str> {
    let rest = location.split("/releases/download/").nth(1)?;
    let (tag, asset) = rest.split_once('/')?;
    (!tag.is_empty() && asset.eq_ignore_ascii_case(ASSET_EXE)).then_some(tag)
}

fn release_from_tag(tag: &str) -> Result<Release> {
    let version = Version::parse(tag).ok_or_else(|| Error::BadRelease(format!("tag {tag:?} is not semver")))?;
    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    Ok(Release {
        tag: tag.to_owned(),
        version,
        exe_url: format!("{base}/{ASSET_EXE}"),
        sha256_url: format!("{base}/{ASSET_SHA256}"),
        setup_url: Some(format!("{base}/{ASSET_SETUP}")),
        exe_size: None,
        html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
        source: ReleaseSource::Redirect,
    })
}

fn latest_via_redirect() -> Result<Release> {
    let url = format!("https://github.com/{REPO}/releases/latest/download/{ASSET_EXE}");
    let resp = http::no_redirect_agent().get(&url).call().map_err(http::map_err)?;
    let status = resp.status().as_u16();
    match status {
        301 | 302 | 303 | 307 | 308 => {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| Error::Http("redirect without Location".into()))?;
            log::info!("latest redirect -> {loc}");
            let tag = tag_from_download_location(loc)
                .ok_or_else(|| Error::BadRelease(format!("unexpected redirect target {loc}")))?;
            release_from_tag(tag)
        }
        404 => Err(Error::NoRelease),
        s => Err(Error::Http(format!("HTTP {s} from {url}"))),
    }
}

/// Looks up the latest published release.
///
/// Tries the REST API first; on rate limiting, server errors or unparsable data it falls back
/// to resolving the `releases/latest/download/MCAP.exe` redirect. Errors are user-presentable.
pub fn latest_release() -> Result<Release> {
    let url = api_url();
    let overridden = std::env::var_os("MCAP_RELEASE_API").is_some();
    let api = http::get_text(&http::api_agent(), &url, "application/vnd.github+json");
    let api_err = match api {
        Ok((200, body)) => match parse_release_json(&body) {
            Ok(r) => {
                log::info!("latest release {} via API ({})", r.tag, url);
                return Ok(r);
            }
            Err(e @ Error::MissingAsset(_)) => return Err(e),
            Err(e) => e,
        },
        Ok((404, _)) => Error::NoRelease,
        Ok((s @ (403 | 429), body)) => {
            log::warn!("GitHub API rate limited / forbidden ({s}): {}", body.chars().take(200).collect::<String>());
            Error::Http(format!("GitHub API returned {s} (rate limited)"))
        }
        Ok((s, _)) => Error::Http(format!("GitHub API returned HTTP {s}")),
        // No point hammering a second host when the network is down.
        Err(e @ Error::Offline(_)) => return Err(e),
        Err(e) => e,
    };
    if overridden {
        return Err(api_err);
    }
    log::warn!("API lookup failed ({api_err}); trying redirect fallback");
    match latest_via_redirect() {
        Ok(r) => Ok(r),
        // Prefer the more specific API diagnosis when both agree there is nothing.
        Err(Error::NoRelease) => Err(Error::NoRelease),
        Err(e) => {
            log::warn!("redirect fallback failed: {e}");
            Err(if matches!(api_err, Error::NoRelease) { e } else { api_err })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r#"{
        "tag_name": "v0.3.1", "html_url": "https://github.com/mathiassol/MCAP/releases/tag/v0.3.1",
        "draft": false, "prerelease": false,
        "assets": [
          {"name": "install.ps1", "browser_download_url": "https://x/install.ps1", "size": 900},
          {"name": "MCAP.exe.sha256", "browser_download_url": "https://x/MCAP.exe.sha256", "size": 64},
          {"name": "MCAP-Setup.exe", "browser_download_url": "https://x/MCAP-Setup.exe", "size": 2000000},
          {"name": "mcap.exe", "browser_download_url": "https://x/MCAP.exe", "size": 12345678}
        ]}"#;

    #[test]
    fn selects_contract_assets() {
        let r = parse_release_json(JSON).unwrap();
        assert_eq!(r.tag, "v0.3.1");
        assert_eq!(r.version, Version::new(0, 3, 1));
        assert_eq!(r.exe_url, "https://x/MCAP.exe");
        assert_eq!(r.sha256_url, "https://x/MCAP.exe.sha256");
        assert_eq!(r.setup_url.as_deref(), Some("https://x/MCAP-Setup.exe"));
        assert_eq!(r.exe_size, Some(12345678));
        assert_eq!(r.source, ReleaseSource::Api);
    }

    #[test]
    fn missing_assets_and_bad_tags() {
        let no_sha = JSON.replace("MCAP.exe.sha256", "other.txt");
        assert!(matches!(parse_release_json(&no_sha), Err(Error::MissingAsset(ASSET_SHA256))));
        let no_exe = JSON.replace("\"mcap.exe\"", "\"MCAP.zip\"");
        assert!(matches!(parse_release_json(&no_exe), Err(Error::MissingAsset(ASSET_EXE))));
        let bad_tag = JSON.replace("v0.3.1\", \"html_url", "nightly\", \"html_url");
        assert!(matches!(parse_release_json(&bad_tag), Err(Error::BadRelease(_))));
        let draft = JSON.replace("\"draft\": false", "\"draft\": true");
        assert!(matches!(parse_release_json(&draft), Err(Error::NoRelease)));
        assert!(matches!(parse_release_json("{\"message\":\"Not Found\"}"), Err(Error::BadRelease(_))));
    }

    #[test]
    fn redirect_location_parsing() {
        let loc = "https://github.com/mathiassol/MCAP/releases/download/v1.2.0/MCAP.exe";
        assert_eq!(tag_from_download_location(loc), Some("v1.2.0"));
        assert_eq!(tag_from_download_location("/mathiassol/MCAP/releases/download/v2.0.0-rc.1/MCAP.exe"), Some("v2.0.0-rc.1"));
        assert_eq!(tag_from_download_location("https://github.com/mathiassol/MCAP/releases"), None);
        assert_eq!(tag_from_download_location("https://github.com/x/releases/download/v1.0.0/other.exe"), None);
        let r = release_from_tag("v1.2.0").unwrap();
        assert_eq!(r.sha256_url, "https://github.com/mathiassol/MCAP/releases/download/v1.2.0/MCAP.exe.sha256");
        assert_eq!(r.source, ReleaseSource::Redirect);
    }
}
