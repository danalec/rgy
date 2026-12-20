// SPDX-License-Identifier: Apache-2.0

//! The retrieval platform's extractor: the formats the adapters claim.
//!
//! The content path and the retrieval path want the same thing from a
//! document — its TEXT — and the content path already has it: the
//! registry renders a PDF's text layer, an archive's member and an office
//! document's paragraphs into bytes. This module is that rendering behind
//! the retrieval platform's own seam, so the chunker and the index see the
//! words inside a PDF and not only the words inside a text file.
//!
//! **The provenance is the honest part.** A rendered document's bytes are
//! not the file's bytes: a word in a PDF's text layer sits at no offset in
//! the PDF. So the spans this extractor produces carry a range in the
//! RENDERED text, and it says so through
//! [`rgy_core::traits::Extractor::offsets_are_in_the_file`], and the chunk
//! carries the answer. `rgy open` then opens the file at its start rather
//! than at a place the word is not.
//!
//! **The bytes are read once.** The file's own bytes are given to the
//! extractor, and the adapters are handed THOSE bytes, so the file is not
//! read a second time by the parser.

use rgx_core::{Ctx, Registry};
use rgy_core::traits::{
    ExtractedSpan, ExtractionStats, Extractor, MediaType, PathRef, SpanKind, TextSink,
};
use std::sync::OnceLock;

use crate::registry;

/// The extractor that reads the formats the adapters claim.
///
/// A file no adapter claims is read as plain text, by the reader below.
/// That is the same rule the content path uses: an empty rendering means
/// "no adapter claims this file", and the plain path reads the file's own
/// bytes then.
pub struct FormatExtractor {
    registry: &'static Registry,
}

impl FormatExtractor {
    /// The extractor, with the shared registry.
    pub fn new() -> Self {
        Self {
            registry: shared_registry(),
        }
    }

    /// The extractor with a registry of its own, for a test.
    pub fn with_registry(registry: &'static Registry) -> Self {
        Self { registry }
    }
}

impl Default for FormatExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl Extractor for FormatExtractor {
    type Error = std::io::Error;

    fn supports(&self, media: MediaType, _head: &[u8]) -> bool {
        // Every media type is supported: the ones the adapters claim are
        // rendered, and the ones they do not are read as text. The question
        // "which is which" is asked per FILE, by its path.
        !matches!(media, MediaType::Binary)
    }

    fn extract(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        // Without a path there is no way to know what the file is, so the
        // bytes are read as text.
        self.extract_at(PathRef::new(&[]), input, sink)
    }

    /// Extract with the path, so the adapters can say what the file is.
    fn extract_at(
        &self,
        path: PathRef<'_>,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        self.extract_at_when(path, input, sink, crate::reader::adapters_disabled())
    }

    /// The byte ranges are in the RENDERED text, not in the file.
    fn offsets_are_in_the_file(&self) -> bool {
        false
    }
}

impl FormatExtractor {
    /// Extract with an explicit `disabled` override (for unit tests without mutating env).
    fn extract_at_when(
        &self,
        path: PathRef<'_>,
        input: &[u8],
        sink: &mut dyn TextSink,
        disabled: bool,
    ) -> Result<ExtractionStats, std::io::Error> {
        if disabled {
            return self.plain(input, sink);
        }
        let as_text = String::from_utf8_lossy(path.as_bytes());
        if !self.registry.may_claim_for_path(&as_text) {
            return self.plain(input, sink);
        }
        let mut stats = ExtractionStats::default();
        let mut any_emitted = false;
        let mut sink_err: Option<std::io::Error> = None;
        let mut cb = |document: rgx_core::Found| -> bool {
            if document.via == "raw"
                && document.bytes[..document.bytes.len().min(8192)].contains(&0)
            {
                return true;
            }
            any_emitted = true;
            if document.bytes.is_empty() {
                return true;
            }
            let len = document.bytes.len() as u64;
            match sink.on_span(ExtractedSpan {
                text: &document.bytes,
                // The range is in the RENDERED text, and the extractor
                // says so through `offsets_are_in_the_file`.
                start_byte: 0,
                end_byte: len,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                section_id: 0,
                language: 0,
                kind: SpanKind::Body,
                confidence: 100,
            }) {
                Ok(()) => {
                    stats.spans += 1;
                    stats.bytes_out += len;
                    true
                }
                Err(_) => {
                    sink_err = Some(std::io::Error::other("the sink refused the text"));
                    false
                }
            }
        };
        rgx_core::process_each(self.registry, &as_text, input, 0, &Ctx::default(), &mut cb);
        if let Some(err) = sink_err {
            return Err(err);
        }
        if !any_emitted {
            // The adapter claimed the file and rendered nothing: a
            // password-protected archive, a PDF with no text layer. The
            // plain path reads the bytes then, and a binary file's bytes
            // are not text, so nothing is indexed.
            return self.plain(input, sink);
        }
        stats.bytes_in = input.len() as u64;
        Ok(stats)
    }

    /// The plain path: the bytes as text, when they are text.
    fn plain(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, std::io::Error> {
        let head = &input[..input.len().min(8192)];
        if head.contains(&0) {
            // A NUL in the head means binary, and indexing a binary
            // file's bytes as text would put fragments of it into the
            // lexical index, where they would answer queries nobody asked.
            return Ok(ExtractionStats {
                bytes_in: input.len() as u64,
                ..Default::default()
            });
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
        .map_err(|_| std::io::Error::other("the sink refused the text"))?;
        Ok(ExtractionStats {
            spans: 1,
            bytes_in: input.len() as u64,
            bytes_out: input.len() as u64,
        })
    }
}

/// The registry, built once.
///
/// The registry is ten families of adapters, and building it again for
/// every file would cost more than the search it serves.
fn shared_registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_core::traits::SinkError;
    use std::cell::RefCell;

    /// A sink that keeps what it was given.
    #[derive(Default)]
    struct Collect {
        spans: RefCell<Vec<(Vec<u8>, u64, u64)>>,
    }

    impl TextSink for Collect {
        fn on_span(&mut self, span: ExtractedSpan<'_>) -> Result<(), SinkError> {
            self.spans
                .borrow_mut()
                .push((span.text.to_vec(), span.start_byte, span.end_byte));
            Ok(())
        }
    }

    #[test]
    fn a_plain_file_is_read_as_text() {
        let extractor = FormatExtractor::new();
        let mut sink = Collect::default();
        let stats = extractor
            .extract_at(
                PathRef::new(b"/tmp/notes.txt"),
                b"the idmap config\n",
                &mut sink,
            )
            .unwrap();
        assert_eq!(stats.spans, 1);
        let spans = sink.spans.borrow();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].0, b"the idmap config\n");
        assert_eq!(spans[0].1, 0);
        assert_eq!(spans[0].2, 17);
    }

    #[test]
    fn the_plain_path_refuses_binary_bytes() {
        // The plain path is the one that reads a file's own bytes, and a
        // NUL in the head means binary. Indexing a binary file's bytes as
        // text would put fragments of it into the lexical index, where they
        // would answer queries nobody asked.
        //
        // The path here is empty on purpose: without a name there is
        // nothing for a format reader to claim, so this IS the plain path.
        let extractor = FormatExtractor::new();
        let mut sink = Collect::default();
        let stats = extractor.extract(b"alpha\x00beta", &mut sink).unwrap();
        assert_eq!(stats.spans, 0);
        assert!(sink.spans.borrow().is_empty());
    }

    #[test]
    fn the_offsets_are_not_in_the_file_when_a_reader_renders() {
        // A reader that renders a document says so, so the chunk carries
        // the answer and `rgy open` does not open a PDF at the offset of a
        // word in its text layer.
        let extractor = FormatExtractor::new();
        assert!(!extractor.offsets_are_in_the_file());
    }

    #[test]
    fn a_pdf_is_rendered_rather_than_read_as_bytes() {
        // The PDF is built here rather than read from a fixture tree, so
        // the test carries its own premise: the marker is NOT in the raw
        // bytes, so a match can only come from the adapter.
        let marker = "the marker words";
        let bytes = pdf_with(marker);
        assert!(
            !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "the marker is not in the raw bytes"
        );

        let extractor = FormatExtractor::new();
        let mut sink = Collect::default();
        extractor
            .extract_at(PathRef::new(b"/tmp/a.pdf"), &bytes, &mut sink)
            .unwrap();
        let spans = sink.spans.borrow();
        assert!(!spans.is_empty(), "the PDF rendered nothing");
        assert!(
            spans
                .iter()
                .any(|s| String::from_utf8_lossy(&s.0).contains(marker)),
            "the rendering carries the words: {spans:?}"
        );
    }

    #[test]
    fn disabled_extractor_falls_through_to_plain_text_without_running_adapters() {
        let marker = "neverrenderedwhenoff";
        let bytes = pdf_with(marker);
        let extractor = FormatExtractor::new();
        let mut sink = Collect::default();
        extractor
            .extract_at_when(PathRef::new(b"/tmp/a.pdf"), &bytes, &mut sink, true)
            .unwrap();
        let spans = sink.spans.borrow();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].0, bytes);
        assert!(!String::from_utf8_lossy(&spans[0].0).contains(marker));
    }

    /// A PDF whose text layer holds `marker` and whose bytes do not.
    fn pdf_with(marker: &str) -> Vec<u8> {
        let content =
            format!("BT /F1 12 Tf 14.4 TL ET\nBT 1 0 0 1 100 750 Tm ({marker}) Tj T* ET\n");
        let mut hex = String::with_capacity(content.len() * 2 + 1);
        for b in content.bytes() {
            hex.push_str(&format!("{b:02X}"));
        }
        hex.push('>');

        let mut out: Vec<u8> = Vec::new();
        let mut offsets: Vec<usize> = Vec::new();
        let object = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
            offsets.push(out.len());
            out.extend_from_slice(body);
        };

        out.extend_from_slice(b"%PDF-1.4\n");
        object(
            &mut out,
            &mut offsets,
            b"1 0 obj\n<< /F1 2 0 R >>\nendobj\n",
        );
        object(
            &mut out,
            &mut offsets,
            b"2 0 obj\n<< /BaseFont /Helvetica /Encoding /WinAnsiEncoding /Name /F1 /Subtype /Type1 /Type /Font >>\nendobj\n",
        );
        object(
            &mut out,
            &mut offsets,
            b"3 0 obj\n<< /Contents 4 0 R /MediaBox [ 0 0 595 842 ] /Parent 5 0 R /Resources << /Font 1 0 R >> /Type /Page >>\nendobj\n",
        );
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "4 0 obj\n<< /Filter /ASCIIHexDecode /Length {} >>\nstream\n",
                hex.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(hex.as_bytes());
        out.extend_from_slice(b"\nendstream\nendobj\n");
        object(
            &mut out,
            &mut offsets,
            b"5 0 obj\n<< /Count 1 /Kids [ 3 0 R ] /Type /Pages >>\nendobj\n",
        );
        object(
            &mut out,
            &mut offsets,
            b"6 0 obj\n<< /Pages 5 0 R /Type /Catalog >>\nendobj\n",
        );

        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 6 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                offsets.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}
