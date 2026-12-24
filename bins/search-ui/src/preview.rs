// SPDX-License-Identifier: AGPL-3.0-only

//! The preview: what is inside the file, in a terminal.
//!
//! The preview is the answer to "is this the one?", and it is answered by
//! reading the beginning of the file — a screenful of it, not the whole
//! thing. A launcher that read a four-gigabyte video to show a preview
//! would be a launcher nobody could use.
//!
//! The window builds its own preview in `bins/rgxy/src/gui.rs`; this is
//! the terminal's, and it answers the same question with the same shape:
//! the name of the file and the lines that are in it.
//!
//! A file that is not text says so instead of showing noise: the bytes are
//! read, and a byte that is not text is what makes a file binary.

use std::io::{BufRead, BufReader, Read};

use rgy_launcher::Preview;
use rgy_launcher::text::{Lang, Text};

/// How many bytes of the file the preview reads when opening from the top.
const MAX_BYTES: u64 = 64 * 1024;

/// Maximum bytes scanned when seeking to a content match line (`line > 0`).
const MAX_SEEK_BYTES: u64 = 8 * 1024 * 1024;

/// How many lines the preview keeps in its scrollable buffer.
const MAX_LINES: usize = 200;

/// How many lines of the file before the match the panel shows, so that a
/// person reads the match in its own paragraph and not alone.
const CONTEXT: usize = 3;

/// The beginning of a file, or the window around `line`.
///
/// A file that cannot be read has a preview that says so: an empty panel
/// would look like a bug, and a sentence does not.
///
/// `line` is the line a content search matched, and `0` is a row that has
/// none — the name layer. A row with a line opens the panel **at** it,
/// with [`CONTEXT`] lines above: a person who asked for content wants to
/// be taken to the match, and a panel that starts at the top of the file
/// makes them look for it a second time, in the very window that was
/// supposed to save them the first search.
///
/// The window is taken only when the head that was read actually reaches
/// the line: the head is bounded ([`MAX_LINES`] and the read cap), and a
/// match past its end falls back to the top of the file rather than
/// inventing a window in text nobody read.
///
/// The sentences are the vocabulary's, in the language the launcher read
/// once at start-up: the preview is part of a notice, and a notice is a
/// word of the product like the panel's title.
pub fn of(path: &str, lang: Lang, line: u32) -> Preview {
    of_with(path, lang, line, |p| {
        rgy_name_core::placeholder::is_placeholder_path(p)
    })
}

/// Size, modification time and kind — the line the window prints under the
/// preview's title, now the terminal's too (X7).
///
/// A file that cannot be measured has no details rather than a zero: a zero
/// is a fact and "could not ask" is not one.
pub fn details_of(path: &str, lang: Lang) -> Vec<String> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let mut facts = vec![rgy_launcher::settings::size_text(metadata.len())];
    if let Some(when) = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| rgy_core::time::format_utc(age.as_secs()))
    {
        facts.push(when);
    }
    facts.push(
        rgy_launcher::text::thing_of(rgy_launcher::results::IconKind::of(path), lang).to_string(),
    );
    vec![facts.join(" · ")]
}

fn of_with<F: FnOnce(&[u8]) -> bool>(
    path: &str,
    lang: Lang,
    line: u32,
    is_placeholder: F,
) -> Preview {
    let text = Text::for_lang(lang);
    let title = name_of(path);
    if is_placeholder(path.as_bytes()) {
        return Preview {
            title,
            lines: vec![rgy_launcher::text::cloud_placeholder_preview(lang).to_string()],
            ..Preview::default()
        };
    }
    if rgy_launcher::results::is_adapter_previewable(path)
        && let Some(preview) = adapter_preview(path, &title, lang, text, line)
    {
        return preview;
    }
    if line > 0
        && let Some(preview) = stream_around(path, &title, lang, text, line)
    {
        return preview;
    }
    let bytes = match read_head(path) {
        Ok(b) => b,
        Err(e) => {
            return Preview {
                title,
                lines: vec![text.file_not_read.replace("{e}", &e.to_string())],
                ..Preview::default()
            };
        }
    };

    if is_binary(&bytes) {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        return Preview {
            title,
            lines: vec![rgy_launcher::text::fill(
                text.binary_file,
                &[&rgy_launcher::counted(size, lang, text.byte, text.bytes)],
            )],
            ..Preview::default()
        };
    }

    let content = String::from_utf8_lossy(&bytes);
    let mut lines = Vec::new();
    let mut empty = false;
    for line in content.lines() {
        if lines.len() >= MAX_LINES {
            lines.push("…".to_string());
            break;
        }
        lines.push(cap_line(line));
    }
    if lines.is_empty() {
        lines.push(text.empty_file.to_string());
        empty = true;
    }
    // The match, when the head reached it, and the head when it did not.
    if let Some((window, start_line, highlight_line)) = around(&content, line, text) {
        return Preview {
            title,
            lines: window,
            start_line,
            highlight_line,
            ..Preview::default()
        };
    }
    Preview {
        title,
        lines,
        start_line: if empty { 0 } else { 1 },
        ..Preview::default()
    }
}

const MAX_ADAPTER_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 4096;

/// Truncates a single display line to `MAX_LINE_BYTES` at a UTF-8 boundary so
/// minified or single-line payloads never inflate memory or stall rendering.
fn cap_line(line: &str) -> String {
    if line.len() <= MAX_LINE_BYTES {
        return line.to_string();
    }
    let mut end = MAX_LINE_BYTES;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = line[..end].to_string();
    out.push('…');
    out
}

/// Extract plain text from container/document formats (`.pdf`, `.docx`, `.xlsx`,
/// `.zip`, etc.) using `rgy-adapters`, bounded to `MAX_ADAPTER_BYTES`, `MAX_BYTES`,
/// `MAX_LINES`, and `MAX_LINE_BYTES`.
fn adapter_preview(
    path: &str,
    title: &str,
    _lang: Lang,
    text: &Text,
    line: u32,
) -> Option<Preview> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_ADAPTER_BYTES) {
        return None;
    }
    use rgy_name_core::content::AdapterReader as _;
    let rendered = rgy_adapters::Adapters.rendered(path.as_bytes());
    if rendered.is_empty() {
        return None;
    }
    let mut joined = String::new();
    let cap = MAX_BYTES as usize;
    for chunk in rendered {
        if joined.len() >= cap {
            break;
        }
        let s = String::from_utf8_lossy(&chunk.bytes);
        if !joined.is_empty() && !joined.ends_with('\n') && !s.is_empty() {
            joined.push('\n');
        }
        let remain = cap.saturating_sub(joined.len());
        if s.len() <= remain {
            joined.push_str(&s);
        } else {
            let mut end = remain;
            while end > 0 && !s.is_char_boundary(end) {
                end -= 1;
            }
            joined.push_str(&s[..end]);
            break;
        }
    }
    if joined.trim().is_empty() {
        return None;
    }
    if let Some((window, start_line, highlight_line)) = around(&joined, line, text) {
        return Some(Preview {
            title: title.to_string(),
            lines: window,
            start_line,
            highlight_line,
            ..Preview::default()
        });
    }
    let mut lines = Vec::new();
    for l in joined.lines() {
        if lines.len() >= MAX_LINES {
            lines.push("…".to_string());
            break;
        }
        lines.push(cap_line(l));
    }
    Some(Preview {
        title: title.to_string(),
        start_line: if lines.is_empty() { 0 } else { 1 },
        lines,
        ..Preview::default()
    })
}

/// Stream a file up to `MAX_SEEK_BYTES` to reach `line > 0` even past `MAX_BYTES`.
fn stream_around(path: &str, title: &str, lang: Lang, text: &Text, line: u32) -> Option<Preview> {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => {
            return Some(Preview {
                title: title.to_string(),
                lines: vec![text.file_not_read.replace("{e}", &e.to_string())],
                ..Preview::default()
            });
        }
    };
    let mut reader = BufReader::new(file.take(MAX_SEEK_BYTES));
    let at = usize::try_from(line).ok()?;
    let start = (at - 1).saturating_sub(CONTEXT);
    let mut buf = Vec::new();
    let mut idx = 0usize;
    let mut bytes_checked = 0usize;
    let mut window = Vec::new();
    let mut has_more = false;
    let mut reached = false;
    loop {
        buf.clear();
        let read = match reader.read_until(b'\n', &mut buf) {
            Ok(n) => n,
            Err(e) => {
                return Some(Preview {
                    title: title.to_string(),
                    lines: vec![text.file_not_read.replace("{e}", &e.to_string())],
                    ..Preview::default()
                });
            }
        };
        if read == 0 {
            break;
        }
        if bytes_checked < MAX_BYTES as usize {
            let check = &buf[..buf.len().min(MAX_BYTES as usize - bytes_checked)];
            if is_binary(check) {
                let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                return Some(Preview {
                    title: title.to_string(),
                    lines: vec![rgy_launcher::text::fill(
                        text.binary_file,
                        &[&rgy_launcher::counted(size, lang, text.byte, text.bytes)],
                    )],
                    ..Preview::default()
                });
            }
            bytes_checked += check.len();
        }
        if idx + 1 == at {
            reached = true;
        }
        if idx >= start {
            if window.len() >= MAX_LINES {
                has_more = true;
                break;
            }
            let text_line = String::from_utf8_lossy(&buf);
            let stripped = text_line.trim_end_matches(['\r', '\n']);
            window.push(cap_line(stripped));
        }
        idx += 1;
    }
    if !reached {
        return None;
    }
    if start > 0 {
        window.insert(
            0,
            text.preview_lines_above.replace("{}", &start.to_string()),
        );
    }
    if has_more {
        window.push("…".to_string());
    }
    Some(Preview {
        title: title.to_string(),
        lines: window,
        start_line: (start + 1) as u32,
        highlight_line: Some(line),
        ..Preview::default()
    })
}

/// The lines of `content` around `line`, `CONTEXT` of them above it, or
/// `None` when there is no line to open at or the text does not reach it.
fn around(content: &str, line: u32, text: &Text) -> Option<(Vec<String>, u32, Option<u32>)> {
    if line == 0 {
        return None;
    }
    let at = usize::try_from(line).ok()?;
    let all: Vec<&str> = content.lines().collect();
    if all.len() < at {
        return None;
    }
    let start = (at - 1).saturating_sub(CONTEXT);
    let mut window: Vec<String> = all[start..]
        .iter()
        .take(MAX_LINES)
        .map(|text| cap_line(text))
        .collect();
    if start > 0 {
        window.insert(
            0,
            text.preview_lines_above.replace("{}", &start.to_string()),
        );
    }
    if all.len() > start + MAX_LINES {
        window.push("…".to_string());
    }
    Some((window, (start + 1) as u32, Some(line)))
}

/// The preview that says the file is being read.
///
/// The read happens on a thread of its own — the file may be on a share
/// that is not there, and the read blocks for the SMB timeout — so the
/// panel has something to show while it waits. A panel that is empty
/// looks like a bug.
pub fn pending(path: &str, lang: Lang) -> Preview {
    Preview {
        title: name_of(path),
        lines: vec![Text::for_lang(lang).reading.to_string()],
        ..Preview::default()
    }
}

/// Re-export archive extension check so `rgxy` stays dependency-free.
pub fn is_archive_path(path: &str) -> bool {
    rgy_adapters::is_archive_path(path)
}

/// List archive members in memory (`(member_name, size_bytes)`).
pub fn list_archive_members(path: &str) -> Result<Vec<(String, usize)>, String> {
    rgy_adapters::list_archive_members(std::path::Path::new(path))
}

/// Apply the configured adapter view policy (`"source"`, `"render"`, `"both"`).
pub fn apply_adapter_policy(name: &str) {
    rgy_adapters::set_policy_name(name);
}

/// Build a preview for a specific [`rgy_launcher::PreviewTab`] (`Content`, `Outline`, `Inspect`).
pub fn of_tab(path: &str, lang: Lang, line: u32, tab: rgy_launcher::PreviewTab) -> Preview {
    if let Some((archive, member)) = rgy_launcher::query::split_archive_query(path)
        && !member.is_empty()
    {
        return match tab {
            rgy_launcher::PreviewTab::Content => {
                match rgy_adapters::read_archive_member(
                    std::path::Path::new(archive),
                    member,
                    MAX_BYTES as usize,
                ) {
                    Ok(bytes) if is_binary(&bytes) => {
                        let text = Text::for_lang(lang);
                        Preview {
                            title: format!("{member} ({})", name_of(archive)),
                            lines: vec![rgy_launcher::text::fill(
                                text.binary_file,
                                &[&rgy_launcher::counted(
                                    bytes.len() as u64,
                                    lang,
                                    text.byte,
                                    text.bytes,
                                )],
                            )],
                            tab,
                            ..Preview::default()
                        }
                    }
                    Ok(bytes) => {
                        let content = String::from_utf8_lossy(&bytes);
                        let lines: Vec<String> =
                            content.lines().take(MAX_LINES).map(cap_line).collect();
                        Preview {
                            title: format!("{member} ({})", name_of(archive)),
                            lines,
                            start_line: 1,
                            tab,
                            ..Preview::default()
                        }
                    }
                    Err(e) => Preview {
                        title: name_of(member),
                        lines: vec![e],
                        tab,
                        ..Preview::default()
                    },
                }
            }
            _ => Preview {
                title: name_of(member),
                lines: vec![format!("{}!/ {member}", archive)],
                tab,
                ..Preview::default()
            },
        };
    }
    match tab {
        rgy_launcher::PreviewTab::Content => of(path, lang, line),
        rgy_launcher::PreviewTab::Outline => {
            let lines = match rgy_adapters::outline_lines(std::path::Path::new(path)) {
                Ok(l) if !l.is_empty() => l,
                Ok(_) => vec!["(no outline sections)".to_string()],
                Err(e) => vec![e],
            };
            Preview {
                title: name_of(path),
                lines,
                start_line: 1,
                tab,
                ..Preview::default()
            }
        }
        rgy_launcher::PreviewTab::Inspect => {
            let lines = match rgy_adapters::inspect_file(std::path::Path::new(path)) {
                Ok(info) => {
                    let mut out = vec![
                        format!(
                            "adapters: {}",
                            if info.adapters.is_empty() {
                                "(plain / none)".to_string()
                            } else {
                                info.adapters.join(", ")
                            }
                        ),
                        format!("policy:   {}", rgy_adapters::policy_name()),
                        format!("size:     {} bytes", info.size),
                        format!("units:    {}", info.unit_count),
                        String::new(),
                    ];
                    for (k, v) in info.facts {
                        out.push(format!("{k}: {v}"));
                    }
                    out
                }
                Err(e) => vec![e],
            };
            Preview {
                title: name_of(path),
                lines,
                start_line: 0,
                tab,
                ..Preview::default()
            }
        }
    }
}

/// Maximum bytes read when extracting an archive member to disk (`16 MiB`).
const MAX_EXTRACT_BYTES: usize = 16 * 1024 * 1024;

/// Maximum bytes read when copying an archive member's text content (`1 MiB`).
const MAX_ARCHIVE_COPY_BYTES: usize = 1024 * 1024;

/// Parse a 1-based line number from a rendered `PreviewTab::Outline` row
/// (e.g. `"  L42: [heading=Intro] # Intro"`, `"foo.rs:120"`, or `"line 88"`).
pub fn parse_outline_line_number(line: &str) -> Option<u32> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Canonical `rgx --outline` section format: `L123: [...]` or `L123 ...`
    if let Some(rest) = trimmed
        .strip_prefix('L')
        .or_else(|| trimmed.strip_prefix('l'))
    {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty()
            && rest[digits.len()..]
                .starts_with(|c: char| c == ':' || c.is_ascii_whitespace() || c == '-')
            && let Ok(n) = digits.parse::<u32>()
            && n >= 1
        {
            return Some(n);
        }
    }
    // `line 123` / `Line 123`
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pos) = lower.find("line ") {
        let rest = &trimmed[pos + 5..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(n) = digits.parse::<u32>()
            && n >= 1
        {
            return Some(n);
        }
    }
    // `path:123` or `symbol:123`
    for token in trimmed.split_whitespace() {
        if let Some((_, after)) = token.rsplit_once(':') {
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty()
                && digits.len() == after.trim_end_matches([',', ')', ']']).len()
                && let Ok(n) = digits.parse::<u32>()
                && n >= 1
            {
                return Some(n);
            }
        }
    }
    None
}

/// Sanitize an archive member path into a single safe filename with no traversal segments.
fn sanitize_member_filename(member: &str) -> String {
    let base = member
        .rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("extracted.bin");
    let cleaned: String = base
        .chars()
        .filter(|&c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        String::from("extracted.bin")
    } else {
        trimmed.to_string()
    }
}

/// Read an archive member (`archive.zip!/member`) as UTF-8 text for clipboard copy.
pub fn read_archive_member_text(archive_member_path: &str) -> Result<String, String> {
    let (archive, member) = rgy_launcher::query::split_archive_query(archive_member_path)
        .filter(|(_, m)| !m.is_empty())
        .ok_or_else(|| String::from("not an archive member path"))?;
    let bytes = rgy_adapters::read_archive_member(
        std::path::Path::new(archive),
        member,
        MAX_ARCHIVE_COPY_BYTES,
    )?;
    if is_binary(&bytes) {
        return Err(format!("binary member ({} bytes)", bytes.len()));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Extract an archive member (`archive.zip!/member`) to `dest_dir` (or beside the archive).
///
/// Sanitizes the member filename against path traversal (`../`) and avoids overwriting
/// existing files by appending `-1`, `-2`, ... before the extension.
pub fn extract_archive_member(
    archive_member_path: &str,
    dest_dir: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let (archive, member) = rgy_launcher::query::split_archive_query(archive_member_path)
        .filter(|(_, m)| !m.is_empty())
        .ok_or_else(|| String::from("select an archive member (archive!/member)"))?;
    let archive_path = std::path::Path::new(archive);
    let bytes = rgy_adapters::read_archive_member(archive_path, member, MAX_EXTRACT_BYTES)?;
    let dir = match dest_dir {
        Some(d) => d.to_path_buf(),
        None => archive_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir),
    };
    let safe_name = sanitize_member_filename(member);
    let mut candidate = dir.join(&safe_name);
    if candidate.exists() {
        let path_obj = std::path::Path::new(&safe_name);
        let stem = path_obj
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("extracted");
        let ext = path_obj.extension().and_then(|e| e.to_str());
        for idx in 1..=999u32 {
            let alt = match ext {
                Some(e) => format!("{stem}-{idx}.{e}"),
                None => format!("{stem}-{idx}"),
            };
            let try_path = dir.join(alt);
            if !try_path.exists() {
                candidate = try_path;
                break;
            }
        }
    }
    std::fs::write(&candidate, &bytes).map_err(|e| e.to_string())?;
    Ok(candidate)
}

/// Extract a semantic chunk formatted with `// <path>:<start>-<end>` header for clipboard copy.
pub fn chunk_for_clipboard(path: &str, line: u32) -> Result<String, String> {
    if let Some((archive, member)) = rgy_launcher::query::split_archive_query(path)
        && !member.is_empty()
    {
        let bytes =
            rgy_adapters::read_archive_member(std::path::Path::new(archive), member, 16 * 1024)?;
        let text = String::from_utf8_lossy(&bytes);
        let (s, e, body) = rgy_adapters::chunk_text_around("text", &text, line);
        return Ok(format!("// {path}:{s}-{e}\n{body}"));
    }
    let (s, e, body) = rgy_adapters::chunk_around(std::path::Path::new(path), line)?;
    Ok(format!("// {path}:{s}-{e}\n{body}"))
}

/// Render the active `rgx` adapter catalog and policy into a [`Preview`] panel.
pub fn adapters_report(lang: Lang) -> Preview {
    let catalog = rgy_adapters::adapter_catalog();
    let avail = catalog.iter().filter(|a| a.available).count();
    let mut lines = vec![
        format!(
            "active policy: {}  (adapters.policy in Settings: source / render / both)",
            rgy_adapters::policy_name()
        ),
        format!(
            "registered: {} adapters ({} available)",
            catalog.len(),
            avail
        ),
        String::new(),
    ];
    for info in catalog {
        let mark = if info.available { "ok " } else { "off" };
        let exts = info.extensions.join(", ");
        lines.push(format!("[{mark}] {:<18} {exts}", info.name));
    }
    Preview {
        title: rgy_launcher::text::action_adapters_label(lang).to_string(),
        lines,
        start_line: 0,
        tab: rgy_launcher::PreviewTab::Inspect,
        ..Preview::default()
    }
}

/// The beginning of the file, and only the beginning.
///
/// The file is opened and the first [`MAX_BYTES`] are read: the preview
/// shows a screenful, and reading a whole video to cut it afterwards is
/// what froze the launcher and filled its memory.
fn read_head(path: &str) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    read_at_most(&mut file, MAX_BYTES)
}

/// At most `limit` bytes, and no more.
///
/// The cap is the whole point of this function: the reader is stopped at
/// the cap, and the bytes past it are never read — a file of two
/// gigabytes is read as the screenful the preview shows.
fn read_at_most<R: Read>(reader: &mut R, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The name of a path: the last component.
fn name_of(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    match trimmed.rfind(['/', '\\']) {
        Some(i) => trimmed[i + 1..].to_string(),
        None => trimmed.to_string(),
    }
}

/// Whether the bytes are text.
///
/// A NUL byte is the sign: it cannot be in a text file, and it is in
/// every binary one that is worth telling apart from text.
fn is_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that never ends, and counts what it gave.
    ///
    /// The count is the point: a reader that gave more than the cap would
    /// be a preview that reads whole files.
    struct Endless {
        given: usize,
    }

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            for byte in buf.iter_mut() {
                *byte = b'a';
            }
            self.given += buf.len();
            Ok(buf.len())
        }
    }

    /// A path in the temp folder, for a test that needs a file.
    fn temp_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "rgy-search-ui-preview-{tag}-{}",
            std::process::id()
        ))
    }

    #[test]
    fn the_name_is_the_last_component() {
        assert_eq!(name_of("/home/dana/notes.txt"), "notes.txt");
        assert_eq!(name_of("C:\\Users\\dana\\notes.txt"), "notes.txt");
        assert_eq!(name_of("notes.txt"), "notes.txt");
    }

    #[test]
    fn a_nul_byte_makes_a_file_binary() {
        assert!(is_binary(b"a\0b"));
        assert!(!is_binary(b"a text file\n"));
    }

    #[test]
    fn a_file_that_is_not_there_says_so() {
        let preview = of("/tmp/rgy-search-ui-no-such-file-12345", Lang::English, 0);
        assert!(!preview.lines.is_empty());
        assert!(
            preview.lines[0].contains("could not be read"),
            "{:?}",
            preview.lines
        );
    }

    #[test]
    fn the_preview_reads_at_most_the_cap() {
        // The read stops at the cap: the bytes past it are never read,
        // and a file of two gigabytes is read as the screenful the
        // preview shows.
        let mut reader = Endless { given: 0 };
        let bytes = read_at_most(&mut reader, MAX_BYTES).expect("the bytes are read");
        assert_eq!(bytes.len(), MAX_BYTES as usize);
        assert_eq!(
            reader.given, MAX_BYTES as usize,
            "nothing past the cap was read"
        );
    }

    #[test]
    fn the_preview_shows_the_first_lines_of_a_text_file() {
        let path = temp_path("notes.txt");
        std::fs::write(&path, "first line\nsecond line\n").expect("the file is written");
        let preview = of(path.to_str().expect("the path is text"), Lang::English, 0);
        let _ = std::fs::remove_file(&path);
        assert!(preview.title.contains("notes.txt"), "{}", preview.title);
        assert_eq!(preview.lines, vec!["first line", "second line"]);
    }

    #[test]
    fn a_binary_file_says_so_and_does_not_panic() {
        let path = temp_path("binario.bin");
        let mut data = vec![b'a'; 32];
        data.push(0);
        std::fs::write(&path, &data).expect("the file is written");
        let preview = of(path.to_str().expect("the path is text"), Lang::English, 0);
        let _ = std::fs::remove_file(&path);
        assert!(preview.lines[0].contains("binary"), "{:?}", preview.lines);
    }

    #[test]
    fn an_empty_file_says_so() {
        let path = temp_path("vazio.txt");
        std::fs::write(&path, b"").expect("the file is written");
        let preview = of(path.to_str().expect("the path is text"), Lang::English, 0);
        let _ = std::fs::remove_file(&path);
        assert!(preview.lines[0].contains("empty"), "{:?}", preview.lines);
    }

    #[test]
    fn deep_line_past_head_cap_is_found_and_localized() {
        let path = temp_path("deep.txt");
        let mut content = String::new();
        // > 70 KiB so line 1500 sits well past MAX_BYTES (64 KiB)
        for i in 1..=1600 {
            content.push_str(&format!(
                "line {i:04}: padding text to exceed sixty four kilobytes\n"
            ));
        }
        std::fs::write(&path, &content).expect("write deep file");
        let en = of(path.to_str().unwrap(), Lang::English, 1500);
        assert_eq!(en.highlight_line, Some(1500));
        assert_eq!(en.start_line, 1497);
        assert!(en.lines[0].contains("lines above"), "{:?}", en.lines[0]);
        assert!(en.lines.iter().any(|l| l.contains("line 1500")));

        let pt = of(path.to_str().unwrap(), Lang::Portuguese, 1500);
        assert!(pt.lines[0].contains("linhas acima"), "{:?}", pt.lines[0]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn adapter_preview_reads_text_from_zip_archive() {
        let path = std::env::temp_dir().join(format!(
            "rgy-search-ui-preview-{}-sample_archive.zip",
            std::process::id()
        ));
        let payload = b"hello from zip adapter preview";
        let name = b"hello.txt";
        // Build a minimal uncompressed (STORE) single-entry ZIP archive in memory.
        let crc = crc32_ieee(payload);
        let size = payload.len() as u32;
        let name_len = name.len() as u16;
        let mut zip = Vec::new();
        // Local file header
        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&name_len.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(payload);
        let cd_offset = zip.len() as u32;
        // Central directory header
        zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&name_len.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;
        // End of central directory
        zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        std::fs::write(&path, &zip).expect("write zip");
        let preview = of(path.to_str().unwrap(), Lang::English, 0);
        let _ = std::fs::remove_file(&path);
        let joined = preview.lines.join("\n");
        assert!(
            joined.contains("hello from zip adapter preview"),
            "{joined}"
        );
    }

    #[test]
    fn cloud_placeholder_skips_file_open_and_explains_why() {
        let path = std::env::temp_dir().join(format!(
            "rgy-search-ui-preview-cloud-{}.txt",
            std::process::id()
        ));
        std::fs::write(&path, b"SECRET_SHOULD_NOT_BE_READ\n").expect("write temp file");
        let en = of_with(path.to_str().unwrap(), Lang::English, 0, |_| true);
        let pt = of_with(path.to_str().unwrap(), Lang::Portuguese, 1, |_| true);
        let _ = std::fs::remove_file(&path);
        assert!(en.lines[0].contains("cloud placeholder"), "{:?}", en.lines);
        assert!(pt.lines[0].contains("nuvem"), "{:?}", pt.lines);
    }

    #[test]
    fn outline_line_number_parser_handles_canonical_and_fallback_formats() {
        assert_eq!(
            parse_outline_line_number("  L42: [heading=Overview] # Overview"),
            Some(42)
        );
        assert_eq!(parse_outline_line_number("L7: [fn] main"), Some(7));
        assert_eq!(parse_outline_line_number("  src/lib.rs:128"), Some(128));
        assert_eq!(parse_outline_line_number("section at line 99"), Some(99));
        assert_eq!(
            parse_outline_line_number("Outline: foo.rs (12 bytes)"),
            None
        );
        assert_eq!(parse_outline_line_number("  (no outline sections)"), None);
    }

    #[test]
    fn extract_and_copy_archive_member_sanitizes_and_avoids_overwrite() {
        let dir =
            std::env::temp_dir().join(format!("rgy-search-ui-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let zip_path = dir.join("sample.zip");

        let body = b"archive member text payload\nline two\n";
        let name = b"../../nested/notes.txt";
        let crc = crc32_ieee(body);
        let size = body.len() as u32;
        let name_len = name.len() as u16;
        let mut zip = Vec::new();
        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&name_len.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(body);
        let cd_offset = zip.len() as u32;
        zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&name_len.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;
        zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&zip_path, &zip).expect("write zip");

        let spec = format!("{}!/{}", zip_path.display(), "../../nested/notes.txt");
        let text = read_archive_member_text(&spec).expect("read archive member text");
        assert!(text.contains("archive member text payload"), "{text}");

        let first = extract_archive_member(&spec, Some(&dir)).expect("first extract");
        assert_eq!(first, dir.join("notes.txt"));
        assert_eq!(std::fs::read(&first).expect("read extracted"), body);

        let second = extract_archive_member(&spec, Some(&dir)).expect("second extract");
        assert_eq!(second, dir.join("notes-1.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn crc32_ieee(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
}
