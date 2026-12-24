// SPDX-License-Identifier: AGPL-3.0-only

//! The downloader — and the only place in this repository that opens a
//! socket.
//!
//! The design's §14.1 says: "Any external call — model download, optional
//! multi-machine sync, agent integration — requires an interactive `rgy
//! --allow-network …` / config flag with a printed scope; deny-by-default,
//! never implied by a search query."
//!
//! So the downloader lives here, in the CLI, where the network policy
//! lives, and it is **behind a feature**: a build without it cannot make a
//! network call at all, and the absence is a compile error rather than a
//! promise.
//!
//! What the downloader does NOT do:
//!
//! * it does not decide whether a download may happen (the caller does,
//!   and the caller has the consent);
//! * it does not decide whether the bytes are the right bytes (the
//!   caller does, and the caller has the pinned digest).
//!
//! What it does is move bytes from a URL to a file, and say plainly when
//! it cannot.

use alloc::string::{String, ToString};
use alloc::vec;
use std::io::{Read, Write};
use std::path::Path;

/// Why a download did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// The request could not be made.
    Request(String),
    /// The server answered with a status that is not a success.
    Status(u16),
    /// The bytes could not be written.
    Write(String),
    /// The download was larger than the cap.
    TooLarge(u64),
}

impl core::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Request(why) => write!(f, "the request did not answer: {why}"),
            Self::Status(status) => write!(f, "the server answered with {status}"),
            Self::Write(why) => write!(f, "the bytes could not be written: {why}"),
            Self::TooLarge(cap) => write!(f, "the download is larger than {cap} bytes"),
        }
    }
}

/// The largest a download may be.
///
/// The cap is what stands between a server that answers with a lie and a
/// disk that fills up. The model is the biggest thing this product
/// downloads, and it is under a hundred megabytes.
pub const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

/// Fetch a URL into a file.
///
/// The bytes are written to a temporary name and renamed at the end, so a
/// download that fails half way leaves no file that looks finished.
pub fn fetch(url: &str, destination: &Path) -> Result<u64, DownloadError> {
    let mut response = ureq::get(url)
        .call()
        .map_err(|e| DownloadError::Request(e.to_string()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(DownloadError::Status(status));
    }
    let claimed = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if let Some(len) = claimed
        && len > MAX_DOWNLOAD
    {
        return Err(DownloadError::TooLarge(MAX_DOWNLOAD));
    }
    let temporary = destination.with_extension("part");
    if let Some(parent) = temporary.parent() {
        std::fs::create_dir_all(parent).map_err(|e| DownloadError::Write(e.to_string()))?;
    }
    let mut file =
        std::fs::File::create(&temporary).map_err(|e| DownloadError::Write(e.to_string()))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    let mut reader = response.body_mut().as_reader();
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|e| DownloadError::Request(e.to_string()))?;
        if read == 0 {
            break;
        }
        written += read as u64;
        if written > MAX_DOWNLOAD {
            let _ = std::fs::remove_file(&temporary);
            return Err(DownloadError::TooLarge(MAX_DOWNLOAD));
        }
        file.write_all(&buffer[..read])
            .map_err(|e| DownloadError::Write(e.to_string()))?;
    }
    file.flush()
        .map_err(|e| DownloadError::Write(e.to_string()))?;
    drop(file);
    std::fs::rename(&temporary, destination).map_err(|e| DownloadError::Write(e.to_string()))?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_is_a_cap() {
        // The cap is a number, and the number is one the model fits
        // under: a model is under a hundred megabytes and the cap is
        // half a gigabyte.
        assert_eq!(MAX_DOWNLOAD, 512 * 1024 * 1024);
    }

    #[test]
    fn the_error_says_what_went_wrong() {
        let text = DownloadError::Status(404).to_string();
        assert!(text.contains("404"), "got {text}");
        let text = DownloadError::TooLarge(10).to_string();
        assert!(text.contains("10"), "got {text}");
    }
}
