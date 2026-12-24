// SPDX-License-Identifier: AGPL-3.0-only

//! Offline cached currency exchange rate loader for CAS (`currencies.json`).
//!
//! Zero network I/O on the launcher thread: drop a JSON cache file updated by your
//! own server or cron script into:
//! - Override: `RGY_CURRENCIES_FILE`
//! - Windows: `%APPDATA%\rgy\currencies.json`
//! - Unix (Linux, macOS, FreeBSD, Haiku/Renku): `$XDG_CONFIG_HOME/rgy/currencies.json`
//!   or `~/.config/rgy/currencies.json`
//!
//! Expected JSON format:
//! ```json
//! { "base": "USD", "updated_unix": 1730000000, "rates": { "BRL": 5.80, "EUR": 0.92 } }
//! ```

use std::path::PathBuf;

use rgy_launcher::cas_extras::CurrencyTable;

/// Maximum cache file size accepted (256 KiB).
const MAX_RATES_BYTES: usize = 256 * 1024;
/// Default freshness TTL in seconds (24 hours), overrideable via `RGY_CURRENCIES_TTL_SECS`.
const DEFAULT_TTL_SECS: u64 = 24 * 60 * 60;

/// Location of the offline `currencies.json` cache file, if a config root exists.
pub fn currencies_path() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("RGY_CURRENCIES_FILE")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return Some(PathBuf::from(appdata).join("rgy").join("currencies.json"));
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("rgy").join("currencies.json"));
    }
    std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .ok()
        .map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("rgy")
                .join("currencies.json")
        })
}

/// Load offline cached currency rates if the file exists and parses cleanly.
/// Returns `(table, is_stale)` — stale rates still convert cleanly offline so users
/// never lose conversions when disconnected.
pub fn load_cached() -> Option<(CurrencyTable, bool)> {
    let path = currencies_path()?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() as usize > MAX_RATES_BYTES {
        return None;
    }
    let raw = std::fs::read_to_string(&path).ok()?;
    let table = CurrencyTable::parse_json(&raw)?;
    let ttl = std::env::var("RGY_CURRENCIES_TTL_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_TTL_SECS);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let is_stale = table.updated_unix > 0 && now.saturating_sub(table.updated_unix) > ttl;
    Some((table, is_stale))
}
