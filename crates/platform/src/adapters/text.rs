// SPDX-License-Identifier: AGPL-3.0-only

//! The text extractor: the plain-text reader.
//!
//! The format adapters read the structured formats — a PDF's text layer, a
//! docx's paragraphs, a zip's members — and they do it in the **content**
//! path, which is `rgx-core`'s. This extractor is the retrieval platform's
//! own reader, and it answers the simplest question there is: is this file
//! text?
//!
//! The test is a NUL byte in the head. A file with a NUL in its first
//! eight kilobytes is binary, and indexing its bytes as text would put
//! fragments of a binary into the lexical index — where they would answer
//! queries nobody asked.
//!
//! The structured formats are **not** handled here: they are handled by the
//! adapters, which already exist, and a file they claim comes through them
//! rather than through this reader.

use rgy_core::traits::{ExtractedSpan, ExtractionStats, Extractor, MediaType, SpanKind, TextSink};

use crate::adapters::error::PlatformError;

/// How much of a file's head decides whether it is text.
pub const HEAD_BYTES: usize = 8 * 1024;

/// An extractor that reads a file as text, when it is text.
#[derive(Debug, Clone, Copy, Default)]
pub struct TextExtractor;

impl TextExtractor {
    /// Whether a file's bytes look like text.
    ///
    /// A NUL byte in the head means binary. A file with no NUL but with a
    /// high proportion of control bytes is also binary, and the check is
    /// cheap enough to run on every file.
    pub fn looks_like_text(bytes: &[u8]) -> bool {
        let head = &bytes[..bytes.len().min(HEAD_BYTES)];
        if head.contains(&0) {
            return false;
        }
        let control = head
            .iter()
            .filter(|b| **b < 0x09 || (**b > 0x0d && **b < 0x20))
            .count();
        // More than a tenth control bytes is not prose.
        head.is_empty() || control * 10 <= head.len()
    }
}

impl Extractor for TextExtractor {
    type Error = PlatformError;

    fn supports(&self, _media: MediaType, head: &[u8]) -> bool {
        Self::looks_like_text(head)
    }

    fn extract(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        if !Self::looks_like_text(input) {
            // A binary file yields no text, and says so: the caller counts it
            // as unextracted rather than as empty.
            return Ok(ExtractionStats::default());
        }
        if input.is_empty() {
            return Ok(ExtractionStats::default());
        }
        sink.on_span(ExtractedSpan {
            text: input,
            start_byte: 0,
            end_byte: input.len() as u64,
            page: 0,
            sheet: 0,
            attachment_id: 0,
            section_id: 0,
            language: 0,
            kind: SpanKind::Body,
            confidence: 100,
        })
        .map_err(|_| PlatformError::new("the sink refused the text"))?;
        Ok(ExtractionStats {
            spans: 1,
            bytes_in: input.len() as u64,
            bytes_out: input.len() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_text() {
        assert!(TextExtractor::looks_like_text(b"alpha beta gamma"));
        assert!(TextExtractor::looks_like_text(b""));
    }

    #[test]
    fn a_nul_means_binary() {
        assert!(!TextExtractor::looks_like_text(b"alpha\x00beta"));
    }

    #[test]
    fn many_control_bytes_mean_binary() {
        let bytes = vec![0x01u8; 100];
        assert!(!TextExtractor::looks_like_text(&bytes));
    }

    #[test]
    fn a_newline_is_not_a_control_byte() {
        assert!(TextExtractor::looks_like_text(b"one\ntwo\r\nthree"));
    }
}
