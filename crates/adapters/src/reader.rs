// SPDX-License-Identifier: AGPL-3.0-only

//! Format adapter reader for the `no_std` content path.

use rgx_core::{Ctx, Registry};
use rgy_name_core::content::{self, AdapterOutcome, AdapterReader, OpenError, Rendered};
use std::sync::OnceLock;

use crate::registry;

/// The environment switch that turns every in-process parser off.
pub const ADAPTERS_ENV: &str = "RGY_ADAPTERS";

/// Pure parser for `RGY_ADAPTERS` (`off`, `0`, `false`, `no`, `disabled`, `none`).
pub fn adapters_disabled_from(value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    let value = value.trim();
    ["off", "0", "false", "no", "disabled", "none"]
        .iter()
        .any(|off| value.eq_ignore_ascii_case(off))
}

/// The switch, read once for the life of the process.
pub fn adapters_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| adapters_disabled_from(std::env::var(ADAPTERS_ENV).ok().as_deref()))
}

/// [`AdapterReader`] backed by the shared `rgx_core` registry.
pub struct Adapters;

impl Adapters {
    /// Like `rendered`, taking `disabled` explicitly so tests avoid env mutation.
    fn rendered_when(&self, path: &[u8], disabled: bool) -> Vec<Rendered> {
        if disabled {
            return Vec::new();
        }
        let reg = shared_registry();
        let as_text = String::from_utf8_lossy(path);
        if !reg.may_claim_for_path(&as_text) {
            return Vec::new();
        }
        let Some(data) = read_for_adapter(path) else {
            // Unreadable file: return empty so the plain path reports it (incl. cloud placeholders).
            return Vec::new();
        };
        let mut found = Vec::new();
        rgx_core::process(reg, &as_text, &data, 0, &Ctx::default(), &mut found);
        // Archives yield one `Found` per member (e.g. `bundle.zip!inner/record.txt`).
        found
            .into_iter()
            .map(|f| Rendered {
                path: f.path.into_bytes(),
                bytes: f.bytes,
            })
            .collect()
    }
}

impl AdapterReader for Adapters {
    /// Returns empty when unclaimed or when `RGY_ADAPTERS=off` (plain path reads raw bytes).
    fn rendered(&self, path: &[u8]) -> Vec<Rendered> {
        self.rendered_when(path, adapters_disabled())
    }

    fn for_each_rendered(&self, path: &[u8], on_unit: &mut dyn FnMut(Rendered) -> bool) -> bool {
        self.for_each_rendered_with_limit(path, content::MAX_FILE * 4, on_unit)
            == AdapterOutcome::Handled
    }

    fn for_each_rendered_with_limit(
        &self,
        path: &[u8],
        max_bytes: u64,
        on_unit: &mut dyn FnMut(Rendered) -> bool,
    ) -> AdapterOutcome {
        if adapters_disabled() {
            return AdapterOutcome::Unclaimed;
        }
        let reg = shared_registry();
        let as_text = String::from_utf8_lossy(path);
        if !reg.may_claim_for_path(&as_text) {
            return AdapterOutcome::Unclaimed;
        }
        let data = match read_for_adapter_with_limit(path, max_bytes) {
            Ok(d) => d,
            Err(OpenError::TooLarge) => return AdapterOutcome::TooLarge,
            Err(OpenError::Unopenable) => return AdapterOutcome::Unclaimed,
        };
        let mut emitted = false;
        let mut cb = |f: rgx_core::Found| -> bool {
            emitted = true;
            on_unit(Rendered {
                path: f.path.into_bytes(),
                bytes: f.bytes,
            })
        };
        rgx_core::process_each(reg, &as_text, &data, 0, &Ctx::default(), &mut cb);
        if emitted {
            AdapterOutcome::Handled
        } else {
            AdapterOutcome::Unclaimed
        }
    }

    fn facts(&self, path: &[u8]) -> Vec<(String, String)> {
        let as_text = String::from_utf8_lossy(path);
        crate::inspect::file_and_adapter_facts(std::path::Path::new(as_text.as_ref()))
    }
}

/// Process-wide adapter registry (built once; avoids reconstructing ten families per file).
pub(crate) fn shared_registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(registry)
}

/// Read up to `max_bytes` (`0` = unlimited) via the plain path's regular-file
/// policy, refusing oversized documents/archives rather than truncating them.
fn read_for_adapter_with_limit(path: &[u8], max_bytes: u64) -> Result<Vec<u8>, OpenError> {
    use std::io::Read;
    let (file, hint) = content::open_regular_with_limit(path, max_bytes)?;
    let mut buf = Vec::with_capacity(hint);
    let read_res = if max_bytes == 0 {
        let mut f = file;
        f.read_to_end(&mut buf)
    } else {
        file.take(max_bytes.saturating_add(1)).read_to_end(&mut buf)
    };
    if read_res.is_err() {
        return Err(OpenError::Unopenable);
    }
    if max_bytes > 0 && buf.len() as u64 > max_bytes {
        return Err(OpenError::TooLarge);
    }
    Ok(buf)
}

/// Read up to `4 * content::MAX_FILE` bytes via the plain path's regular-file policy.
fn read_for_adapter(path: &[u8]) -> Option<Vec<u8>> {
    read_for_adapter_with_limit(path, content::MAX_FILE * 4).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rgy_name_core::content::Grep;
    use rgy_name_core::name_query::GrepMode;

    /// The marker the PDFs' text layers hold and their bytes do not.
    const MARKER: &str = "upstream mother of all libs";

    struct TempFile {
        path: std::path::PathBuf,
    }

    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> TempFile {
            let mut path = std::env::temp_dir();
            path.push(format!("rgy-adapters-{}-{name}", std::process::id()));
            std::fs::write(&path, bytes).expect("the temp file is written");
            TempFile { path }
        }

        fn bytes(&self) -> Vec<u8> {
            self.path.to_string_lossy().into_owned().into_bytes()
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Self-contained PDF with `marker` hidden inside an `/ASCIIHexDecode` stream.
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

    fn grep(pattern: &str) -> Grep {
        Grep::new(pattern, GrepMode::Literal).expect("the pattern compiles")
    }

    fn bytes_of(path: &std::path::Path) -> Vec<u8> {
        path.to_string_lossy().into_owned().into_bytes()
    }

    #[test]
    fn the_adapter_path_reads_a_pdf_text_layer() {
        let bytes = pdf_with(MARKER);
        assert!(
            !bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()),
            "the marker is not in the raw bytes"
        );
        let file = TempFile::new("adapter.pdf", &bytes);
        let path = file.bytes();

        let res = content::verify_paths_with(
            &grep(MARKER),
            std::slice::from_ref(&path),
            10,
            Some(&Adapters),
        );

        assert_eq!(res.files.len(), 1, "the PDF matched");
        assert_eq!(
            res.files[0].path, path,
            "the answer names the file that was read"
        );
        assert!(
            res.files[0]
                .lines
                .iter()
                .any(|(_, line)| line.contains(MARKER)),
            "the line carries the marker: {:?}",
            res.files[0].lines
        );
        assert_eq!(res.candidates, 1, "the PDF was the candidate");
        assert!(res.complete, "the search covered the candidate");
    }

    #[test]
    fn the_real_pdf_reads_through_the_same_path() {
        // Read at runtime rather than `include_bytes!` so packaging doesn't break cross-crate paths.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("rgx-adapters-pdf")
            .join("fixtures")
            .join("reportlab.pdf");
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        assert!(
            !bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()),
            "the marker is not in the raw bytes"
        );
        let file = TempFile::new("reportlab.pdf", &bytes);
        let path = file.bytes();

        let res = content::verify_paths_with(
            &grep(MARKER),
            std::slice::from_ref(&path),
            10,
            Some(&Adapters),
        );

        assert_eq!(res.files.len(), 1, "the PDF matched");
        assert!(
            res.files[0]
                .lines
                .iter()
                .any(|(_, line)| line.contains(MARKER)),
            "the line carries the marker: {:?}",
            res.files[0].lines
        );
    }

    #[test]
    fn a_file_no_adapter_claims_renders_to_nothing() {
        let file = TempFile::new("unclaimed.txt", b"a line\nthe marker is here\n");

        let rendered = Adapters.rendered(&file.bytes());

        assert!(
            rendered.is_empty(),
            "a plain text file is not rendered: {}",
            rendered.len()
        );
    }

    #[test]
    fn the_plain_path_reads_the_bytes() {
        let file = TempFile::new("plain.txt", b"a line\nthe marker is here\n");
        let path = file.bytes();

        let res = content::verify_paths_with(
            &grep("the marker"),
            std::slice::from_ref(&path),
            10,
            Some(&Adapters),
        );

        assert_eq!(res.files.len(), 1, "the text file matched");
        assert_eq!(res.files[0].path, path, "the answer names the file");
        assert!(
            res.files[0]
                .lines
                .iter()
                .any(|(_, line)| line.contains("the marker")),
            "the line carries the marker: {:?}",
            res.files[0].lines
        );
        assert_eq!(res.candidates, 1, "the text file was the candidate");
        assert!(res.complete, "the search covered the candidate");
    }

    #[test]
    fn the_limit_caps_the_answer() {
        let one = TempFile::new("limit-a.txt", b"the marker is here\n");
        let two = TempFile::new("limit-b.txt", b"the marker is here too\n");
        let paths = vec![one.bytes(), two.bytes()];

        let res = content::verify_paths_with(&grep("the marker"), &paths, 1, Some(&Adapters));

        assert_eq!(res.files.len(), 1, "the limit held");
        assert_eq!(res.candidates, 2, "both files were candidates");
    }

    #[test]
    fn the_rendering_carries_the_path_of_the_document() {
        let file = TempFile::new("rendered.pdf", &pdf_with(MARKER));

        let rendered = Adapters.rendered(&file.bytes());

        assert!(!rendered.is_empty(), "the PDF rendered");
        assert!(
            rendered
                .iter()
                .any(|d| d.path == file.bytes()
                    && String::from_utf8_lossy(&d.bytes).contains(MARKER)),
            "the rendering carries the path and the words"
        );
    }

    #[test]
    fn a_missing_file_renders_to_nothing() {
        let path = bytes_of(std::path::Path::new(
            &std::env::temp_dir().join("rgy-adapters-not-there.pdf"),
        ));

        assert!(Adapters.rendered(&path).is_empty());
    }

    // --- the untrusted-tree switch -----------------------------------------

    #[test]
    fn an_unset_switch_keeps_the_adapters_on() {
        assert!(!adapters_disabled_from(None), "unset means on");
        assert!(!adapters_disabled_from(Some("")), "empty means on");
        assert!(!adapters_disabled_from(Some("  \t ")), "blank means on");
    }

    #[test]
    fn the_switch_knows_its_off_words() {
        for value in ["off", "0", "false", "no", "disabled", "none"] {
            assert!(
                adapters_disabled_from(Some(value)),
                "{value} asks for the parsers to be off"
            );
            assert!(
                adapters_disabled_from(Some(&format!("  {}  ", value.to_uppercase()))),
                "{value} is case-insensitive and trimmed"
            );
        }
    }

    #[test]
    fn an_unknown_value_keeps_the_adapters_on() {
        for value in ["on", "1", "true", "render", "nonsense"] {
            assert!(
                !adapters_disabled_from(Some(value)),
                "{value} is not an off word: failing safe means staying on"
            );
        }
    }

    #[test]
    fn a_disabled_reader_does_not_parse_a_pdf() {
        let file = TempFile::new("switch-off.pdf", &pdf_with(MARKER));

        assert!(
            !Adapters.rendered_when(&file.bytes(), false).is_empty(),
            "on: the PDF is rendered"
        );
        assert!(
            Adapters.rendered_when(&file.bytes(), true).is_empty(),
            "off: the PDF is not parsed at all"
        );
    }

    struct PlainOnly;

    impl AdapterReader for PlainOnly {
        fn rendered(&self, _path: &[u8]) -> Vec<Rendered> {
            Vec::new()
        }
    }

    #[test]
    fn a_disabled_search_reads_only_the_files_own_bytes() {
        let file = TempFile::new("switch-search.pdf", &pdf_with(MARKER));
        let path = file.bytes();
        let paths = std::slice::from_ref(&path);
        let needle = grep(MARKER);

        let with_parsers = content::verify_paths_with(&needle, paths, 10, Some(&Adapters));
        assert_eq!(with_parsers.files.len(), 1, "the adapter found the words");

        let without_parsers = content::verify_paths_with(&needle, paths, 10, Some(&PlainOnly));
        assert_eq!(
            without_parsers.files.len(),
            0,
            "the raw bytes do not hold the marker, and no parser ran"
        );
        assert_eq!(
            without_parsers.candidates, 1,
            "the file was still considered, not skipped"
        );
    }

    #[test]
    fn oversized_pdf_is_reported_as_too_large_and_read_when_cap_raised() {
        let mut bytes = pdf_with(MARKER);
        // Pad past 1 MiB with PDF comment lines after %%EOF so xref offsets stay valid.
        bytes.push(b'\n');
        while bytes.len() <= content::MAX_FILE as usize + 4096 {
            bytes.extend_from_slice(b"% padding comment line for oversized pdf test\n");
        }
        let file = TempFile::new("oversized.pdf", &bytes);
        let path = file.bytes();

        let mut g = grep(MARKER);
        g.budget = None;
        let r_default =
            content::verify_paths_with(&g, std::slice::from_ref(&path), 10, Some(&Adapters));
        assert!(r_default.files.is_empty());
        assert_eq!(
            r_default.oversized, 1,
            "PDF over 1 MiB must be reported as oversized"
        );

        g.max_file_size = 2 << 20;
        let r_raised =
            content::verify_paths_with(&g, std::slice::from_ref(&path), 10, Some(&Adapters));
        assert_eq!(
            r_raised.files.len(),
            1,
            "raised cap must read the >1 MiB PDF"
        );
        assert_eq!(r_raised.oversized, 0);
        assert!(
            r_raised.files[0]
                .lines
                .iter()
                .any(|(_, line)| line.contains(MARKER))
        );
    }
}
