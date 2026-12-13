//! Opt-out for automatic update checks.
//!
//! Disabled when either the environment variable `MCAP_NO_UPDATE_CHECK` is set to a
//! non-empty value other than `0`, or `%LOCALAPPDATA%\MCAP\update.json` contains
//! `{"check_for_updates": false}`. The app's settings UI should call
//! [`set_updates_enabled`]; [`crate::check_latest_in_background`] honours it.

use std::path::PathBuf;

use crate::error::{IoContext, Result};

fn settings_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(crate::APP_NAME).join("update.json"))
}

/// Whether automatic update checks are allowed (default: yes).
pub fn updates_enabled() -> bool {
    if std::env::var_os("MCAP_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty() && v != "0") {
        return false;
    }
    let Some(path) = settings_path() else { return true };
    let Ok(text) = std::fs::read_to_string(path) else { return true };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v.get("check_for_updates").and_then(|b| b.as_bool()))
        .unwrap_or(true)
}

/// Persists the user's choice. Other keys already in `update.json` are preserved.
pub fn set_updates_enabled(enabled: bool) -> Result<()> {
    let Some(path) = settings_path() else {
        return Err(crate::Error::Os("LOCALAPPDATA is not set".into()));
    };
    let mut doc = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| serde_json::json!({}));
    doc["check_for_updates"] = serde_json::Value::Bool(enabled);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ctx(|| format!("create {}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    std::fs::write(&path, text).ctx(|| format!("write {}", path.display()))
}
