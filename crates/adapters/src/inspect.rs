// SPDX-License-Identifier: AGPL-3.0-only

//! High-level `rgx` inspection, outline, semantic chunking, archive browsing,
//! and metadata-fact helpers built directly on the vendored in-process registry.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use rgx_core::{Ctx, FactsSink, Field, Found, filter, semantic};

use crate::reader::{adapters_disabled, shared_registry};

/// Maximum file size read into memory for inspection, outline, chunking, or archive browsing.
pub const MAX_INSPECT_BYTES: usize = 16 * 1024 * 1024;
/// Maximum file size read for lightweight per-file adapter fact extraction.
const MAX_FACTS_BYTES: usize = 4 * 1024 * 1024;
/// Maximum chunk size returned by [`chunk_around`].
const MAX_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum line span returned for a semantic section chunk.
const MAX_CHUNK_LINES: usize = 200;
/// Maximum number of archive members returned by [`list_archive_members`].
const MAX_ARCHIVE_MEMBERS: usize = 2_000;

/// Extensions treated as browsable containers/archives in the launcher.
pub const ARCHIVE_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "tar", "tgz", "gz", "bz2", "xz", "zst", "lz4", "iso", "cpio", "deb", "apk",
    "jar", "whl",
];

/// Returns `true` when `path` carries a known browsable archive extension.
pub fn is_archive_path(path: &str) -> bool {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let Some(ext) = filter::ext_of(trimmed) else {
        return false;
    };
    ARCHIVE_EXTENSIONS
        .iter()
        .any(|known| ext.eq_ignore_ascii_case(known))
}

/// Summary metadata snapshot produced by [`inspect_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileInspect {
    /// Distinct adapter names that processed the file (empty for plain text/unclaimed).
    pub adapters: Vec<&'static str>,
    /// File size in bytes (bounded by [`MAX_INSPECT_BYTES`]).
    pub size: usize,
    /// Number of extracted text/member units returned by `rgx_core::process`.
    pub unit_count: usize,
    /// Deduplicated `(name, value)` facts from the file and adapters.
    pub facts: Vec<(String, String)>,
}

struct FactsCollector(Mutex<Vec<Field>>);

impl FactsSink for FactsCollector {
    fn record(&self, _path: &str, facts: Vec<Field>) {
        if let Ok(mut guard) = self.0.lock() {
            guard.extend(facts);
        }
    }
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("not a regular file".to_string());
    }
    let cap = (meta.len() as usize).min(limit);
    let mut buf = Vec::with_capacity(cap);
    file.take(limit as u64)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

type Extracted = (Vec<u8>, Vec<Found>, Vec<Field>);

fn extract_with_facts(path: &Path) -> Result<Extracted, String> {
    let data = read_bounded(path, MAX_INSPECT_BYTES)?;
    let path_str = path.to_string_lossy();
    let collector = Arc::new(FactsCollector(Mutex::new(Vec::new())));
    let mut units = Vec::new();
    if !adapters_disabled() {
        let reg = shared_registry();
        let ctx = Ctx {
            facts_sink: Some(collector.clone()),
            ..Ctx::default()
        };
        rgx_core::process(reg, &path_str, &data, 0, &ctx, &mut units);
    }
    let mut facts = collector.0.lock().map(|g| g.clone()).unwrap_or_default();
    if facts.is_empty() {
        let fmt = filter::ext_of(&path_str).unwrap_or("unknown");
        facts = filter::file_facts(&path_str, fmt);
    }
    Ok((data, units, facts))
}

/// Inspect a file with the in-process `rgx` registry and return its metadata facts.
pub fn inspect_file(path: &Path) -> Result<FileInspect, String> {
    let (data, units, raw_facts) = extract_with_facts(path)?;
    let mut adapters = Vec::new();
    for unit in &units {
        if !unit.via.is_empty() && !adapters.contains(&unit.via) {
            adapters.push(unit.via);
        }
    }
    let mut seen = BTreeSet::new();
    let mut facts = Vec::with_capacity(raw_facts.len());
    for f in raw_facts {
        let key = (f.name, f.value);
        if seen.insert(key.clone()) {
            facts.push(key);
        }
    }
    Ok(FileInspect {
        adapters,
        size: data.len(),
        unit_count: units.len(),
        facts,
    })
}

/// Render a structural outline (`rgx --outline`) as plain text lines.
pub fn outline_lines(path: &Path) -> Result<Vec<String>, String> {
    let (data, units, facts) = extract_with_facts(path)?;
    let path_str = path.to_string_lossy();
    let outline = semantic::build_outline(&path_str, data.len(), &units, &facts);
    Ok(outline.render_text().lines().map(String::from).collect())
}

/// Extract a semantic chunk (or bounded line window) around 1-based `line`.
///
/// Returns `(start_line, end_line, text)`.
pub fn chunk_around(path: &Path, line: u32) -> Result<(u32, u32, String), String> {
    let (data, units, _facts) = extract_with_facts(path)?;
    let (via, text) = if !units.is_empty() {
        let via = units[0].via;
        let mut combined = String::new();
        for (idx, unit) in units.iter().enumerate() {
            if idx > 0 && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&String::from_utf8_lossy(&unit.bytes));
            if combined.len() >= MAX_CHUNK_BYTES * 4 {
                break;
            }
        }
        (via, combined)
    } else {
        ("text", String::from_utf8_lossy(&data).into_owned())
    };
    Ok(chunk_text_around(via, &text, line))
}

/// Pure helper: extract a semantic section or bounded ±20-line window from UTF-8 text.
pub fn chunk_text_around(via: &str, text: &str, line: u32) -> (u32, u32, String) {
    let target_line = line.max(1) as usize;
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return (1, 1, String::new());
    }
    let clamped_line = target_line.min(lines.len());
    let mut target_offset = 0usize;
    for (i, seg) in text.split_inclusive('\n').enumerate() {
        if i + 1 >= clamped_line {
            break;
        }
        target_offset += seg.len();
    }
    let sections = semantic::find_sections(via, text.as_bytes());
    if let Some(section) = semantic::section_for_offset(&sections, target_offset) {
        let start = section.start.min(text.len());
        let end = section.end.min(text.len());
        if start < end {
            let slice = &text[start..end];
            let sec_lines = slice.lines().count().max(1);
            if slice.len() <= MAX_CHUNK_BYTES && sec_lines <= MAX_CHUNK_LINES {
                let start_line = section.line.max(1) as u32;
                let end_line = start_line.saturating_add(sec_lines.saturating_sub(1) as u32);
                return (start_line, end_line, slice.trim_end().to_string());
            }
        }
    }
    let start_idx = clamped_line.saturating_sub(21);
    let end_idx = (clamped_line + 19).min(lines.len().saturating_sub(1));
    let mut body = String::new();
    let mut actual_end = start_idx + 1;
    for (offset, seg) in lines[start_idx..=end_idx].iter().enumerate() {
        if offset > 0 {
            if body.len() + 1 + seg.len() > MAX_CHUNK_BYTES {
                break;
            }
            body.push('\n');
        } else if seg.len() > MAX_CHUNK_BYTES {
            let mut cut = MAX_CHUNK_BYTES;
            while !seg.is_char_boundary(cut) {
                cut -= 1;
            }
            body.push_str(&seg[..cut]);
            actual_end = start_idx + 1;
            break;
        }
        body.push_str(seg);
        actual_end = start_idx + offset + 1;
    }
    ((start_idx + 1) as u32, actual_end as u32, body)
}

fn strip_archive_prefix(full: &str, archive_path: &str) -> String {
    if let Some(rest) = full.strip_prefix(archive_path) {
        if let Some(member) = rest.strip_prefix("::") {
            return member.to_string();
        }
        if let Some(member) = rest.strip_prefix("!/") {
            return member.to_string();
        }
        if let Some(member) = rest.strip_prefix('!') {
            return member.trim_start_matches('/').to_string();
        }
    }
    if let Some((_, member)) = full.rsplit_once("::") {
        return member.to_string();
    }
    if let Some((_, member)) = full.rsplit_once("!/") {
        return member.to_string();
    }
    if let Some((_, member)) = full.rsplit_once('!') {
        return member.trim_start_matches('/').to_string();
    }
    full.to_string()
}

/// List archive members in memory (`(member_name, extracted_size_bytes)`), capped at 2,000 entries.
pub fn list_archive_members(path: &Path) -> Result<Vec<(String, usize)>, String> {
    if adapters_disabled() {
        return Err("adapters are disabled (RGY_ADAPTERS=off)".to_string());
    }
    let data = read_bounded(path, MAX_INSPECT_BYTES)?;
    let path_str = path.to_string_lossy();
    let reg = shared_registry();
    let mut members = Vec::new();
    let mut cb = |unit: Found| -> bool {
        let name = strip_archive_prefix(&unit.path, &path_str);
        members.push((name, unit.bytes.len()));
        members.len() < MAX_ARCHIVE_MEMBERS
    };
    rgx_core::process_each(reg, &path_str, &data, 0, &Ctx::default(), &mut cb);
    Ok(members)
}

/// Read one archive member's bytes in memory, truncated to `max_bytes`.
pub fn read_archive_member(path: &Path, member: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    if adapters_disabled() {
        return Err("adapters are disabled (RGY_ADAPTERS=off)".to_string());
    }
    let data = read_bounded(path, MAX_INSPECT_BYTES)?;
    let path_str = path.to_string_lossy();
    let reg = shared_registry();
    let want = member.trim_start_matches('/');
    let mut found = None;
    let mut cb = |unit: Found| -> bool {
        let name = strip_archive_prefix(&unit.path, &path_str);
        if name == want || name.trim_start_matches('/') == want {
            let mut bytes = unit.bytes;
            bytes.truncate(max_bytes);
            found = Some(bytes);
            return false;
        }
        true
    };
    rgx_core::process_each(reg, &path_str, &data, 0, &Ctx::default(), &mut cb);
    found.ok_or_else(|| format!("member not found in archive: {member}"))
}

/// Lightweight per-file facts extractor for `fact:` content filtering.
pub fn file_and_adapter_facts(path: &Path) -> Vec<(String, String)> {
    let path_str = path.to_string_lossy();
    let fmt = filter::ext_of(&path_str).unwrap_or("unknown");
    let mut facts = filter::file_facts(&path_str, fmt);
    if !adapters_disabled() {
        let reg = shared_registry();
        if reg.may_claim_for_path(&path_str)
            && let Ok(data) = read_bounded(path, MAX_FACTS_BYTES)
            && let Some(adapter) = reg.candidates_for_path_bytes(&path_str, &data).next()
        {
            facts.extend(adapter.facts(&data, &path_str));
        }
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(facts.len());
    for f in facts {
        let pair = (f.name, f.value);
        if seen.insert(pair.clone()) {
            out.push(pair);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "rgy_inspect_{}_{}_{}",
                name,
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32(data);
            let name_b = name.as_bytes();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // store
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_b);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // ver made
            central.extend_from_slice(&20u16.to_le_bytes()); // ver needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&0u16.to_le_bytes()); // store
            central.extend_from_slice(&0u16.to_le_bytes()); // time
            central.extend_from_slice(&0u16.to_le_bytes()); // date
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra
            central.extend_from_slice(&0u16.to_le_bytes()); // comment
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // int attr
            central.extend_from_slice(&0u32.to_le_bytes()); // ext attr
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_b);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn inspect_outline_chunk_and_facts_work_on_text_and_json() {
        let dir = TempDir::new("basic");
        let md = dir.0.join("notes.md");
        std::fs::write(&md, "# Intro\nhello world\n# Details\nline A\nline B\n").unwrap();

        let info = inspect_file(&md).expect("inspect md");
        assert!(info.size > 0);
        assert!(info.facts.iter().any(|(k, v)| k == "ext" && v == "md"));

        let outline = outline_lines(&md).expect("outline md");
        assert!(!outline.is_empty());

        let (start, end, body) = chunk_around(&md, 4).expect("chunk md");
        assert!(start <= 4 && end >= 4, "{start}-{end}");
        assert!(body.contains("line A"), "{body}");

        let json = dir.0.join("cfg.json");
        std::fs::write(&json, r#"{"name":"rgy","version":1}"#).unwrap();
        let j_outline = outline_lines(&json).expect("outline json");
        assert!(!j_outline.is_empty());

        let facts = file_and_adapter_facts(&json);
        assert!(facts.iter().any(|(k, v)| k == "ext" && v == "json"));
    }

    #[test]
    fn archive_helpers_list_and_read_zip_members_in_memory() {
        assert!(is_archive_path("/tmp/bundle.zip"));
        assert!(is_archive_path("C:\\a\\archive.7Z"));
        assert!(!is_archive_path("notes.txt"));

        let dir = TempDir::new("zip");
        let zip_path = dir.0.join("sample.zip");
        let bytes = build_stored_zip(&[("docs/readme.txt", b"inside zip hello")]);
        std::fs::write(&zip_path, bytes).unwrap();

        let members = list_archive_members(&zip_path).expect("list zip");
        assert_eq!(members.len(), 1, "{members:?}");
        assert!(members[0].0.ends_with("readme.txt"), "{members:?}");

        let body = read_archive_member(&zip_path, &members[0].0, 1024).expect("read member");
        assert_eq!(body, b"inside zip hello");
    }
}
