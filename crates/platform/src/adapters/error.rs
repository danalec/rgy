// SPDX-License-Identifier: AGPL-3.0-only

//! The one error the platform adapters report.
//!
//! The core's traits ask for an error that is `Display` and `'static`, and
//! nothing more: no `Box<dyn Error>`, no code the wire would have to carry.
//! One type here keeps the adapters' signature the same in every build —
//! with `std` and without it — so a caller does not have to know which one
//! it was compiled against.

use alloc::format;
use alloc::string::String;
use core::fmt;

use rgy_core::traits::SinkError;

/// What a platform call can fail with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformError {
    message: String,
}

impl PlatformError {
    /// An error with a message of its own.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The refusal of a call this build cannot make.
    ///
    /// The message says what was refused *and* that the refusal is the
    /// build's, not the platform's: a caller that sees this knows to ask
    /// for the feature rather than to retry.
    pub fn unsupported(what: &'static str) -> Self {
        Self::new(format!("{what} is not available in this build"))
    }

    /// The message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

#[cfg(feature = "std")]
impl std::error::Error for PlatformError {}

#[cfg(feature = "std")]
impl From<std::io::Error> for PlatformError {
    fn from(e: std::io::Error) -> Self {
        Self::new(e.to_string())
    }
}

impl From<SinkError> for PlatformError {
    fn from(e: SinkError) -> Self {
        Self::new(format!("the sink refused the chunk: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    #[test]
    fn an_error_says_what_went_wrong() {
        let e = PlatformError::new("the folder is not there");
        assert_eq!(e.to_string(), "the folder is not there");
        assert_eq!(e.message(), "the folder is not there");
    }

    #[test]
    fn a_refusal_names_the_build_and_not_the_platform() {
        let e = PlatformError::unsupported("the filesystem walk");
        assert!(e.to_string().contains("the filesystem walk"));
        assert!(e.to_string().contains("not available in this build"));
    }

    #[test]
    fn a_sink_refusal_becomes_an_error() {
        let e: PlatformError = SinkError::BufferFull.into();
        assert!(e.to_string().contains("buffer full"));
    }
}
