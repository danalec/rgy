// SPDX-License-Identifier: AGPL-3.0-only

//! Retrieval extractor delegating adapter-claimed formats to the `rgx` registry

use rgx_core::{Ctx, Registry};
use rgy_core::traits::{
    ExtractedSpan, ExtractionStats, Extractor, MediaType, PathRef, SpanKind, TextSink,
};
use std::sync::OnceLock;

use crate::registry;

/// Extractor backed by the adapter registry; unclaimed files fall back to plain text.
pub struct FormatExtractor {
    registry: &'static Registry,
}

impl FormatExtractor {
    pub fn new() -> Self {
        Self {
            registry: shared_registry(),
        }
    }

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
        // Dispatch between adapter rendering and plain text happens per file path.
        !matches!(media, MediaType::Binary)
    }

    fn extract(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        self.extract_at(PathRef::new(&[]), input, sink)
    }

    fn extract_at(
        &self,
        path: PathRef<'_>,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, Self::Error> {
        self.extract_at_when(path, input, sink, crate::reader::adapters_disabled())
    }

    /// Offsets address rendered text, not raw file bytes.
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
            // Adapter emitted nothing (e.g. encrypted archive or image-only PDF); retry plain path.
            return self.plain(input, sink);
        }
        stats.bytes_in = input.len() as u64;
        Ok(stats)
    }

    fn plain(
        &self,
        input: &[u8],
        sink: &mut dyn TextSink,
    ) -> Result<ExtractionStats, std::io::Error> {
        let head = &input[..input.len().min(8192)];
        if head.contains(&0) {
            // NUL byte in head => binary; skip indexing raw bytes.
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

fn shared_registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(registry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_core::traits::SinkError;
    use std::cell::RefCell;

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
        // Empty path forces the plain path.
        let extractor = FormatExtractor::new();
        let mut sink = Collect::default();
        let stats = extractor.extract(b"alpha\x00beta", &mut sink).unwrap();
        assert_eq!(stats.spans, 0);
        assert!(sink.spans.borrow().is_empty());
    }

    #[test]
    fn the_offsets_are_not_in_the_file_when_a_reader_renders() {
        let extractor = FormatExtractor::new();
        assert!(!extractor.offsets_are_in_the_file());
    }

    #[test]
    fn a_pdf_is_rendered_rather_than_read_as_bytes() {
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
