// SPDX-License-Identifier: AGPL-3.0-only

//! Content search over the live name index, confirmed on rgx-core's byte
//! engine.
//!
//! This module is the replacement for the persisted trigram index. It keeps
//! the same public surface the CLIs, the daemon and the adapter registry use,
//! but it holds no on-disk index of its own: the candidate paths come from a
//! name search over [`crate::live::Live`], and every candidate is confirmed
//! against the bytes on disk right now. The pack store in `rgx-core`'s
//! `tv_runtime` is the accelerator for large trees; this path is the
//! correctness oracle, and it is the only path when no pack has been built.
//!
//! There is a reason the index is gone rather than rewritten. A second index
//! means a second thing to keep in sync with the tree, a second on-disk
//! format, and a second answer to "is this file's content current?" — the
//! bytes on disk answer that question once, and this module asks them.
//!
//! The old `Segment` / `Docs` / `Content` lifecycle is kept as an inert
//! shell so the daemon's content thread and the CLI's index probe keep
//! compiling unchanged; it writes no files and rules nothing out. The
//! daemon's `spawn_content` loop therefore waits on the change bell instead
//! of building segments, and every content answer goes through
//! [`verify_paths_with`].
//!
//! The candidates are read on the tree's own pool (`rgy-par`), at the width
//! `RGY_NUM_THREADS` names, and the verdicts are folded back in candidate
//! order: the answer is the one-thread answer, and the time budget is
//! checked before every candidate read, on every worker, so it still brakes
//! the scan.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::live::Live;
use crate::name_query::{GrepMode, Query, Searcher};
use crate::placeholder;
use rgx_core::regex::ByteRegex;

/// The default largest file the content path will confirm (1 MiB).
pub const MAX_FILE: u64 = 1 << 20;

/// Default maximum byte width of a displayed line before switching to
/// match-centered snippets (`[col N] …snippet…`).
pub const DEFAULT_MAX_COLUMNS: usize = 400;

/// Why a candidate was left out of the answer.
pub const SKIP_UNOPENABLE: &str = "it could not be opened; it is locked, unreadable, or gone";
pub const SKIP_NOT_A_FILE: &str = "it is not a regular file; it is a folder, a pipe, or a device";
pub const SKIP_READ_FAILED: &str = "the read failed; the file could not be read to the end";
pub const SKIP_TOO_LARGE: &str = "the file exceeds the maximum content search size";

/// How many candidates one result is worth scanning.
const CANDIDATES_PER_FILE: usize = 16;
/// The hard ceiling on candidates, so ten results never name the whole tree.
const MAX_CANDIDATES: usize = 200_000;

/// The declaring keywords a `sym:` pattern looks for.
const DEFINES: &str = "fn|func|function|def|class|struct|enum|trait|interface|type|typealias|impl|let|const|var|val|static|module|mod|protocol|extension|macro_rules!|define|typedef|union|object|record|namespace|actor";

/// Escape every regex metacharacter in a literal.
fn re_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if matches!(c, '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '#') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Format a content search pattern and mode into an effective regex string
/// (handling literal escaping, `sym:` definition expansion, and optional `(?i)`).
pub fn effective_tv_pattern(pattern: &str, mode: GrepMode, case_insensitive: bool) -> String {
    let body = match mode {
        GrepMode::Literal | GrepMode::Fuzzy | GrepMode::JsonPath | GrepMode::Fact => re_escape(pattern),
        GrepMode::Regex => pattern.to_string(),
        GrepMode::Symbol => format!(r"(?-u:\b)(?:{DEFINES})(?:<[^>\n]*>)?[ \t*&]+(?:mut[ \t]+)?{}(?-u:\b)", re_escape(pattern)),
    };
    if case_insensitive { format!("(?i){body}") } else { body }
}

/// Advance `pos` forward past any UTF-8 continuation bytes (`0b10xx_xxxx`).
#[inline]
fn snap_utf8_start(b: &[u8], mut pos: usize) -> usize {
    pos = pos.min(b.len());
    let mut steps = 0usize;
    while pos < b.len() && (b[pos] & 0xC0) == 0x80 && steps < 3 {
        pos += 1;
        steps += 1;
    }
    pos
}

/// Pull `pos` backward to the start of a UTF-8 codepoint if it splits one.
#[inline]
fn snap_utf8_end(b: &[u8], pos: usize) -> usize {
    let pos = pos.min(b.len());
    if pos == 0 || pos == b.len() || (b[pos] & 0xC0) != 0x80 {
        return pos;
    }
    let mut p = pos - 1;
    let mut steps = 0usize;
    while p > 0 && (b[p] & 0xC0) == 0x80 && steps < 3 {
        p -= 1;
        steps += 1;
    }
    p
}

/// Strip trailing `\r`/`\n` from a matched line slice.
#[inline]
fn strip_line_end(bytes: &[u8]) -> &[u8] {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed.strip_suffix(b"\r").unwrap_or(trimmed)
}

/// Format one matched single-line byte slice with UTF-8-safe truncation.
#[inline]
fn format_single_line(bytes: &[u8], max_columns: usize) -> String {
    let trimmed = strip_line_end(bytes);
    if max_columns == 0 || trimmed.len() <= max_columns {
        return String::from_utf8_lossy(trimmed).trim_end().to_string();
    }
    let end = snap_utf8_end(trimmed, max_columns);
    format!("{}…", String::from_utf8_lossy(&trimmed[..end]).trim_end())
}

/// Truncate an already-decoded display line at a valid UTF-8 codepoint boundary
/// up to `max_columns` bytes (`0` = unlimited), appending `…` when cut.
#[inline]
pub fn truncate_utf8_display(text: &str, max_columns: usize) -> alloc::borrow::Cow<'_, str> {
    if max_columns == 0 || text.len() <= max_columns {
        return alloc::borrow::Cow::Borrowed(text);
    }
    let end = snap_utf8_end(text.as_bytes(), max_columns);
    alloc::borrow::Cow::Owned(format!("{}…", text[..end].trim_end()))
}

/// Emit match-centered UTF-8-safe snippets for a line wider than `max_cols`.
///
/// Nearby matches that fit completely inside the previously emitted snippet
/// share that window; each later match gets its own `[col N] …snippet…` hit
/// until `max_per_file` is reached (setting `*truncated = true` when another
/// match exists beyond the cap). When `count_omitted` is true, remaining
/// matches beyond `max_per_file` are still counted into `*match_count` without
/// allocating any snippet strings.
#[allow(clippy::too_many_arguments)]
fn emit_long_line_snippets(
    trimmed: &[u8],
    line_no: usize,
    max_cols: usize,
    max_per_file: usize,
    count_omitted: bool,
    out: &mut Vec<(usize, String)>,
    match_count: &mut usize,
    truncated: &mut bool,
    mut next_match: impl FnMut(usize) -> Option<(usize, usize)>,
) {
    let mut pos = 0usize;
    let mut last_win_end = 0usize;
    let mut emitted_any = false;
    while pos <= trimmed.len() {
        let Some((m_start, m_end)) = next_match(pos) else {
            break;
        };
        let advance = m_end.max(m_start.saturating_add(1));
        if emitted_any && m_end <= last_win_end {
            if advance <= pos {
                break;
            }
            pos = advance;
            continue;
        }
        let m_len = m_end.saturating_sub(m_start);
        let (raw_start, raw_end) = if m_len >= max_cols {
            (m_start, m_start.saturating_add(max_cols).min(trimmed.len()))
        } else {
            let ctx = (max_cols - m_len) / 2;
            let mut ws = m_start.saturating_sub(ctx);
            let we = ws.saturating_add(max_cols).min(trimmed.len());
            if we == trimmed.len() {
                ws = we.saturating_sub(max_cols);
            }
            (ws, we)
        };
        if out.len() >= max_per_file {
            *truncated = true;
            if !count_omitted {
                return;
            }
            *match_count += 1;
            emitted_any = true;
            last_win_end = raw_end;
            if advance <= pos {
                break;
            }
            pos = advance;
            continue;
        }
        let w_start = snap_utf8_start(trimmed, raw_start).min(snap_utf8_end(trimmed, m_start));
        let mut w_end = snap_utf8_end(trimmed, raw_end);
        if w_end <= w_start && w_start < trimmed.len() {
            w_end = snap_utf8_start(trimmed, (w_start + 1).min(trimmed.len()));
        }
        let prefix = if w_start > 0 { "…" } else { "" };
        let suffix = if w_end < trimmed.len() { "…" } else { "" };
        let slice = String::from_utf8_lossy(&trimmed[w_start..w_end]);
        let body = if w_end == trimmed.len() { slice.trim_end() } else { slice.as_ref() };
        out.push((line_no, format!("[col {}] {prefix}{body}{suffix}", m_start + 1)));
        *match_count += 1;
        emitted_any = true;
        last_win_end = w_end;
        if advance <= pos {
            break;
        }
        pos = advance;
    }
    if !emitted_any {
        if out.len() >= max_per_file {
            *truncated = true;
            if count_omitted {
                *match_count += 1;
            }
            return;
        }
        out.push((line_no, format_single_line(trimmed, max_cols)));
        *match_count += 1;
    }
}

/// Push hits from one regex-matched single line into `out`, incrementing
/// `*match_count` and setting `*truncated` when additional matches exist past
/// `max_per_file`.
#[allow(clippy::too_many_arguments)]
fn push_regex_line(
    g: &Grep,
    mode: CollectMode,
    max_per_file: usize,
    line_no: usize,
    raw_line: &[u8],
    out: &mut Vec<(usize, String)>,
    match_count: &mut usize,
    truncated: &mut bool,
) {
    if mode == CollectMode::CountOnly {
        *match_count += 1;
        return;
    }
    let trimmed = strip_line_end(raw_line);
    if mode == CollectMode::LineNumbersOnly {
        if out.len() >= max_per_file {
            *truncated = true;
            if g.count_omitted {
                *match_count += 1;
            }
            return;
        }
        out.push((line_no, String::new()));
        *match_count += 1;
        return;
    }
    if g.max_columns == 0 || trimmed.len() <= g.max_columns {
        if out.len() >= max_per_file {
            *truncated = true;
            if g.count_omitted {
                *match_count += 1;
            }
            return;
        }
        out.push((line_no, String::from_utf8_lossy(trimmed).trim_end().to_string()));
        *match_count += 1;
        return;
    }
    emit_long_line_snippets(trimmed, line_no, g.max_columns, max_per_file, g.count_omitted, out, match_count, truncated, |pos| {
        g.re.search(trimmed, pos).map(|m| (m.start, m.end))
    });
}

fn is_ndjson_path(path: &[u8]) -> bool {
    let p = path.trim_ascii_end();
    p.len() >= 6 && p[p.len() - 6..].eq_ignore_ascii_case(b".jsonl") || p.len() >= 7 && p[p.len() - 7..].eq_ignore_ascii_case(b".ndjson")
}

struct LineCollectSink<'a> {
    g: &'a Grep,
    mode: CollectMode,
    max_per_file: usize,
    out: &'a mut Vec<(usize, String)>,
    match_count: &'a mut usize,
    truncated: &'a mut bool,
}

impl rgx_core::searcher::Sink for LineCollectSink<'_> {
    type Error = core::convert::Infallible;

    fn matched(&mut self, mat: &rgx_core::searcher::SinkMatch<'_>) -> Result<bool, Self::Error> {
        let line_no = mat.line_number.unwrap_or(1) as usize;
        push_regex_line(self.g, self.mode, self.max_per_file, line_no, mat.bytes, self.out, self.match_count, self.truncated);
        Ok(self.mode == CollectMode::CountOnly || !*self.truncated || self.g.count_omitted)
    }

    fn context(&mut self, _ctx: &rgx_core::searcher::SinkContext<'_>) -> Result<bool, Self::Error> {
        Ok(true)
    }

    fn finish(&mut self, _fin: &rgx_core::searcher::SinkFinish<'_>) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Extracted match payload from one buffer (`lines`, total `match_count`, `truncated`).
struct Collected {
    lines: Vec<(usize, String)>,
    match_count: usize,
    truncated: bool,
}

/// Extract up to `max_per_file` matching entries (or count only in
/// [`CollectMode::CountOnly`]) and report total matches and truncation.
fn collect_lines_with(
    g: &Grep,
    mode: CollectMode,
    max_per_file: usize,
    buf: &[u8],
    path: Option<&[u8]>,
    scratch: &mut rgx_core::searcher::Scratch,
    offsets: &mut Vec<usize>,
) -> Collected {
    let mut out = Vec::new();
    let mut match_count = 0usize;
    let mut truncated = false;
    if buf.is_empty() || (mode != CollectMode::CountOnly && max_per_file == 0 && !g.count_omitted) {
        return Collected { lines: out, match_count: 0, truncated: false };
    }
    if let Some((ref matcher, ci)) = g.fuzzy {
        return collect_fuzzy_lines(buf, matcher, ci, mode, max_per_file, g.max_columns, g.count_omitted);
    }
    if let Some(ref proj) = g.json_proj {
        return collect_json_path_lines(buf, path, proj, g.json_needle.as_deref(), g.json_ci, mode, max_per_file, g.max_columns, g.count_omitted);
    }
    if !g.multiline {
        if g.mode == GrepMode::Literal
            && g.pattern.chars().any(char::is_uppercase)
            && !g.pattern.contains('\n')
            && !g.pattern.contains('\r')
            && path.is_some_and(is_ndjson_path)
            && !buf[..buf.len().min(65_536)].contains(&0)
        {
            rgx_core::json_venturi::ndjson_prefilter_each(buf, g.pattern.as_bytes(), |line_no, line| {
                push_regex_line(g, mode, max_per_file, line_no, line, &mut out, &mut match_count, &mut truncated);
                mode == CollectMode::CountOnly || !truncated || g.count_omitted
            });
            return Collected { lines: out, match_count, truncated };
        }
        let cfg = rgx_core::searcher::Config {
            binary: rgx_core::searcher::BinaryDetection::Quit(0),
            line_numbers: mode != CollectMode::CountOnly,
            quit_after: None,
            ..rgx_core::searcher::Config::default()
        };
        let searcher = rgx_core::searcher::Searcher::with_candidates(g.re.as_ref(), g.re.as_ref(), cfg);
        let mut sink = LineCollectSink { g, mode, max_per_file, out: &mut out, match_count: &mut match_count, truncated: &mut truncated };
        let _ = searcher.search_slice_with_scratch(buf, &mut sink, scratch, offsets);
        return Collected { lines: out, match_count, truncated };
    }

    let mut last_line_start = usize::MAX;
    let mut counted_at = 0usize;
    let mut counted_lines = 1usize;
    let mut at = 0usize;
    while let Some(m) = g.re.search(buf, at) {
        let (start, end) = (m.start, m.end);
        let ls = rgx_core::memchr::memrchr(b'\n', &buf[..start]).map_or(0, |p| p + 1);
        if ls == last_line_start {
            at = if end > start { end } else { start + 1 };
            continue;
        }
        last_line_start = ls;
        at = if end > start { end } else { start + 1 };
        if mode == CollectMode::CountOnly {
            match_count += 1;
            continue;
        }
        if out.len() >= max_per_file {
            truncated = true;
            if g.count_omitted {
                match_count += 1;
                continue;
            }
            break;
        }
        if start > counted_at {
            counted_lines += rgx_core::memchr::memchr_iter(b'\n', &buf[counted_at..start]).count();
            counted_at = start;
        }
        let line_no = counted_lines;
        if mode == CollectMode::LineNumbersOnly {
            out.push((line_no, String::new()));
            match_count += 1;
        } else {
            let last_byte = if end > start { end - 1 } else { start };
            let le = rgx_core::memchr::memchr(b'\n', &buf[last_byte..]).map_or(buf.len(), |p| last_byte + p);
            let cap_end = snap_utf8_end(buf, le.min(ls + 4000));
            let text = String::from_utf8_lossy(&buf[ls..cap_end.max(ls)]).replace("\r\n", "\n").trim_end().to_string();
            out.push((line_no, text));
            match_count += 1;
        }
    }
    Collected { lines: out, match_count, truncated }
}

fn collect_lines(g: &Grep, buf: &[u8]) -> Vec<(usize, String)> {
    let mut scratch = rgx_core::searcher::Scratch::new();
    let mut offsets = Vec::new();
    collect_lines_with(g, g.collect_mode, g.max_per_file, buf, None, &mut scratch, &mut offsets).lines
}

#[allow(clippy::too_many_arguments)]
fn collect_fuzzy_lines(
    buf: &[u8],
    matcher: &rgx_core::fuzzy::FuzzyMatcher,
    case_insensitive: bool,
    mode: CollectMode,
    max_per_file: usize,
    max_columns: usize,
    count_omitted: bool,
) -> Collected {
    if buf[..buf.len().min(65_536)].contains(&0) {
        return Collected { lines: Vec::new(), match_count: 0, truncated: false };
    }
    let mut out = Vec::new();
    let mut match_count = 0usize;
    let mut truncated = false;
    let mut lower = Vec::new();
    for (idx, raw) in buf.split(|&b| b == b'\n').enumerate() {
        let trimmed = raw.strip_suffix(b"\r").unwrap_or(raw);
        if trimmed.is_empty() {
            continue;
        }
        let hay = if case_insensitive {
            lower.clear();
            lower.extend(trimmed.iter().map(u8::to_ascii_lowercase));
            lower.as_slice()
        } else {
            trimmed
        };
        if matcher.find_from(hay, 0).is_some() {
            if mode == CollectMode::CountOnly {
                match_count += 1;
            } else if mode == CollectMode::LineNumbersOnly {
                if out.len() >= max_per_file {
                    truncated = true;
                    if count_omitted {
                        match_count += 1;
                        continue;
                    }
                    break;
                }
                out.push((idx + 1, String::new()));
                match_count += 1;
            } else if max_columns == 0 || trimmed.len() <= max_columns {
                if out.len() >= max_per_file {
                    truncated = true;
                    if count_omitted {
                        match_count += 1;
                        continue;
                    }
                    break;
                }
                out.push((idx + 1, String::from_utf8_lossy(trimmed).trim_end().to_string()));
                match_count += 1;
            } else {
                emit_long_line_snippets(
                    trimmed,
                    idx + 1,
                    max_columns,
                    max_per_file,
                    count_omitted,
                    &mut out,
                    &mut match_count,
                    &mut truncated,
                    |pos| matcher.find_from(hay, pos).map(|m| (m.start, m.end)),
                );
                if truncated && !count_omitted {
                    break;
                }
            }
        }
    }
    Collected { lines: out, match_count, truncated }
}

fn find_needle_span(hay: &[u8], needle: &[u8], ci: bool, pos: usize) -> Option<(usize, usize)> {
    if needle.is_empty() || pos + needle.len() > hay.len() {
        return None;
    }
    if ci {
        hay[pos..]
            .windows(needle.len())
            .position(|w| w.iter().zip(needle.iter()).all(|(a, b)| a.to_ascii_lowercase() == *b))
            .map(|rel| (pos + rel, pos + rel + needle.len()))
    } else {
        rgx_core::memchr::memmem::find(&hay[pos..], needle).map(|rel| (pos + rel, pos + rel + needle.len()))
    }
}

fn contains_needle(hay: &[u8], needle: &[u8], ci: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    find_needle_span(hay, needle, ci, 0).is_some()
}

#[allow(clippy::too_many_arguments)]
fn collect_json_path_lines(
    buf: &[u8],
    path: Option<&[u8]>,
    proj: &rgx_core::json_venturi::JsonProjection,
    needle: Option<&[u8]>,
    needle_ci: bool,
    mode: CollectMode,
    max_per_file: usize,
    max_columns: usize,
    count_omitted: bool,
) -> Collected {
    let mut out = Vec::new();
    let mut match_count = 0usize;
    let mut truncated = false;
    let (is_ndjson, is_jsonc) = match path {
        Some(p) => {
            let s = String::from_utf8_lossy(p);
            let pp = Path::new(s.as_ref());
            if !rgx_core::json_venturi::is_json_or_ndjson_path(pp) && !rgx_core::json_venturi::is_jsonc_path(pp) {
                return Collected { lines: out, match_count: 0, truncated: false };
            }
            (rgx_core::json_venturi::is_ndjson_path(pp), rgx_core::json_venturi::is_jsonc_path(pp))
        }
        None => (false, false),
    };
    let mut on_line = |line_no: usize, projected: &[u8]| -> bool {
        if let Some(n) = needle
            && !contains_needle(projected, n, needle_ci)
        {
            return true;
        }
        if mode == CollectMode::CountOnly {
            match_count += 1;
            return true;
        }
        let ln = line_no.max(1);
        let trimmed = strip_line_end(projected);
        if mode == CollectMode::LineNumbersOnly {
            if out.len() >= max_per_file {
                truncated = true;
                if count_omitted {
                    match_count += 1;
                    return true;
                }
                return false;
            }
            out.push((ln, String::new()));
            match_count += 1;
            return true;
        }
        if max_columns == 0 || trimmed.len() <= max_columns {
            if out.len() >= max_per_file {
                truncated = true;
                if count_omitted {
                    match_count += 1;
                    return true;
                }
                return false;
            }
            out.push((ln, String::from_utf8_lossy(trimmed).trim_end().to_string()));
            match_count += 1;
            return true;
        }
        if let Some(n) = needle {
            emit_long_line_snippets(trimmed, ln, max_columns, max_per_file, count_omitted, &mut out, &mut match_count, &mut truncated, |pos| {
                find_needle_span(trimmed, n, needle_ci, pos)
            });
        } else {
            if out.len() >= max_per_file {
                truncated = true;
                if count_omitted {
                    match_count += 1;
                    return true;
                }
                return false;
            }
            out.push((ln, format_single_line(trimmed, max_columns)));
            match_count += 1;
        }
        !truncated || count_omitted
    };
    if is_jsonc {
        let _ = proj.project_jsonc_bytes_each(buf, &mut on_line);
    } else {
        let _ = proj.project_bytes_each(buf, is_ndjson, &mut on_line);
    }
    Collected { lines: out, match_count, truncated }
}

fn parse_fuzzy_spec(pattern: &str) -> (&str, u32) {
    let trimmed = pattern.trim();
    if let Some((k_str, rest)) = trimmed.split_once(':')
        && let Ok(k) = k_str.parse::<u32>()
        && (1..=3).contains(&k)
        && !rest.trim().is_empty()
    {
        return (rest.trim(), k);
    }
    let k = if trimmed.len() >= 10 { 2 } else { 1 };
    (trimmed, k)
}

fn parse_jpath_spec(pattern: &str) -> Result<(String, Option<String>), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("empty jpath expression".to_string());
    }
    if let Some((expr, rest)) = trimmed.split_once(char::is_whitespace) {
        let needle = rest.trim();
        if needle.is_empty() { Ok((expr.to_string(), None)) } else { Ok((expr.to_string(), Some(needle.to_string()))) }
    } else {
        Ok((trimmed.to_string(), None))
    }
}

fn parse_fact_spec(pattern: &str) -> Result<(rgx_core::filter::Filter, Option<String>), String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err("empty fact filter".to_string());
    }
    if let Some((flt, inner)) = trimmed.split_once(" -- ") {
        let filter = rgx_core::filter::Filter::parse(flt.trim())?;
        let pat = inner.trim();
        return Ok((filter, (!pat.is_empty()).then(|| pat.to_string())));
    }
    if let Ok(filter) = rgx_core::filter::Filter::parse(trimmed) {
        return Ok((filter, None));
    }
    if let Some((first, rest)) = trimmed.split_once(char::is_whitespace) {
        let filter = rgx_core::filter::Filter::parse(first.trim())?;
        let pat = rest.trim();
        return Ok((filter, (!pat.is_empty()).then(|| pat.to_string())));
    }
    Err(format!("invalid fact filter `{trimmed}`"))
}

/// A path is bytes. On unix the OS takes them as they are; on Windows the
/// lossy UTF-8 spelling is the one the console uses too (see
/// `rgy_engine::console::spell`).
pub(crate) fn path_of(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(windows)]
    {
        Some(PathBuf::from(String::from_utf8_lossy(bytes).into_owned()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        Some(PathBuf::from(std::str::from_utf8(bytes).ok()?))
    }
}

/// Open a regular file, refusing cloud placeholders and non-regular entries.
/// A placeholder is not refused with an error: reading it would download the
/// Open a regular file, refusing cloud placeholders and non-regular entries.
/// A placeholder is not refused with an error: reading it would download the
/// user's file, and a search must never do that without being asked.
pub fn open_regular(path: &[u8]) -> Option<std::fs::File> {
    open_regular_sized(path).map(|(f, _)| f)
}

/// Like [`open_regular`], also returning a bounded byte-length hint from
/// `metadata()` so callers can pre-allocate their read buffer in one call.
pub fn open_regular_sized(path: &[u8]) -> Option<(std::fs::File, usize)> {
    open_regular_with_limit(path, MAX_FILE * 4).ok()
}

/// Why [`open_regular_with_limit`] refused a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// Missing, locked, unreadable, cloud placeholder, or not a regular file.
    Unopenable,
    /// Regular file size exceeds the configured `max_bytes` cap.
    TooLarge,
}

/// Like [`open_regular_sized`], enforcing `max_bytes` (`0` = unlimited) before
/// opening or allocating, and distinguishing size skips from unreadable files.
pub fn open_regular_with_limit(path: &[u8], max_bytes: u64) -> Result<(std::fs::File, usize), OpenError> {
    open_checked(path, max_bytes).map_err(|e| match e {
        Refused::TooLarge => OpenError::TooLarge,
        Refused::Placeholder | Refused::Unopenable => OpenError::Unopenable,
    })
}

/// [`OpenError`], with the placeholder told apart so the search can name it.
enum Refused {
    Placeholder,
    Unopenable,
    TooLarge,
}

fn open_checked(path: &[u8], max_bytes: u64) -> Result<(std::fs::File, usize), Refused> {
    let p = path_of(path).ok_or(Refused::Unopenable)?;
    // Stat BEFORE File::open so a Unix FIFO / named pipe is rejected without
    // blocking the worker thread indefinitely in open(O_RDONLY), and a cloud
    // placeholder is refused before an open that could download it.
    let meta = std::fs::metadata(&p).map_err(|_| Refused::Unopenable)?;
    if placeholder::attributes_of(&meta).is_some_and(placeholder::is_placeholder) {
        return Err(Refused::Placeholder);
    }
    if !meta.is_file() {
        return Err(Refused::Unopenable);
    }
    if max_bytes > 0 && meta.len() > max_bytes {
        return Err(Refused::TooLarge);
    }
    let f = std::fs::File::open(p).map_err(|_| Refused::Unopenable)?;
    let fmeta = f.metadata().map_err(|_| Refused::Unopenable)?;
    if !fmeta.is_file() {
        return Err(Refused::Unopenable);
    }
    if max_bytes > 0 && fmeta.len() > max_bytes {
        return Err(Refused::TooLarge);
    }
    let cap = if max_bytes == 0 { fmeta.len().min(64 << 20) } else { fmeta.len().min(max_bytes) };
    let hint = usize::try_from(cap).unwrap_or(usize::MAX);
    Ok((f, hint))
}

/// How [`Grep`] collects matches from each file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CollectMode {
    /// Collect up to `max_per_file` formatted `(line_no, text)` hits.
    #[default]
    Full,
    /// Collect `(line_no, String::new())` without formatting text or snippets
    /// (used for deduplicating `--count` across `OR` alternatives).
    LineNumbersOnly,
    /// Count matching lines without allocating any `lines` entries (fast `--count`).
    CountOnly,
}

/// The compiled content pattern.
pub struct Grep {
    pub pattern: String,
    pub mode: GrepMode,
    /// Match across line breaks (`-U`) and return full multi-line spans.
    pub multiline: bool,
    /// Let `.` match `\n` (`--multiline-dotall`; implies `multiline`).
    pub dot_all: bool,
    pub max_per_file: usize,
    /// Largest file size in bytes to read (default [`MAX_FILE`]; `0` = unlimited).
    pub max_file_size: u64,
    /// Max byte width of a displayed line before switching to match snippets (`0` = unlimited).
    pub max_columns: usize,
    /// Optional total emitted match cap across all files (stops scanning once reached).
    pub max_total_matches: Option<usize>,
    /// Match collection strategy (`Full`, `LineNumbersOnly`, or zero-alloc `CountOnly`).
    pub collect_mode: CollectMode,
    /// Continue counting matches past `max_per_file` into `FileMatches::match_count`
    /// without allocating additional strings (exact omission reporting with bounded RAM).
    pub count_omitted: bool,
    /// Stop reading candidates after this long (None = read them all).
    pub budget: Option<std::time::Duration>,
    re: Box<ByteRegex>,
    fuzzy: Option<(rgx_core::fuzzy::FuzzyMatcher, bool)>,
    json_proj: Option<rgx_core::json_venturi::JsonProjection>,
    json_needle: Option<Vec<u8>>,
    json_ci: bool,
    fact_tape: Option<rgx_core::CompiledFilterTape>,
    fact_has_inner: bool,
}

impl Grep {
    /// Compile `pattern` on the tree's one regex engine (single-line defaults).
    ///
    /// Smart case: a pattern with no upper-case letter is case-insensitive.
    /// A `sym:` pattern becomes a definition regex; unknown syntax that the
    /// byte engine refuses is refused here, with the pattern named, rather
    /// than quietly matching nothing.
    pub fn new(pattern: &str, mode: GrepMode) -> Result<Grep, String> {
        Self::new_with_options(pattern, mode, false, false)
    }

    /// Compile `pattern` with explicit `multiline` (`-U`) and `dot_all`
    /// (`--multiline-dotall`) flags. `dot_all` implies `multiline`.
    pub fn new_with_options(pattern: &str, mode: GrepMode, multiline: bool, dot_all: bool) -> Result<Grep, String> {
        let multiline = multiline || dot_all;
        let smart_ci = !pattern.chars().any(char::is_uppercase);
        let mut fuzzy = None;
        let mut json_proj = None;
        let mut json_needle = None;
        let mut json_ci = false;
        let mut fact_tape = None;
        let mut fact_has_inner = false;
        let (re, effective_ml) = match mode {
            GrepMode::Fuzzy => {
                let (needle, k) = parse_fuzzy_spec(pattern);
                if needle.is_empty() {
                    return Err("empty fuzzy pattern".to_string());
                }
                let ci = !needle.chars().any(char::is_uppercase);
                let pat_bytes: Vec<u8> = if ci { needle.bytes().map(|b| b.to_ascii_lowercase()).collect() } else { needle.as_bytes().to_vec() };
                fuzzy = Some((rgx_core::fuzzy::FuzzyMatcher::new(&pat_bytes, k), ci));
                let dummy = ByteRegex::new_multiline(b"a", false, false).map(Box::new).map_err(|e| format!("{e}"))?;
                (dummy, false)
            }
            GrepMode::JsonPath => {
                let (expr, needle_opt) = parse_jpath_spec(pattern)?;
                let proj = rgx_core::json_venturi::JsonProjection::new(&[expr])?;
                json_proj = Some(proj);
                if let Some(n) = needle_opt {
                    let ci = !n.chars().any(char::is_uppercase);
                    json_ci = ci;
                    json_needle = Some(if ci { n.bytes().map(|b| b.to_ascii_lowercase()).collect() } else { n.into_bytes() });
                }
                let dummy = ByteRegex::new_multiline(b"a", false, false).map(Box::new).map_err(|e| format!("{e}"))?;
                (dummy, false)
            }
            GrepMode::Fact => {
                let (filter, inner_opt) = parse_fact_spec(pattern)?;
                fact_tape = Some(filter.compile_bitmask_tape());
                let re = if let Some(inner) = inner_opt {
                    fact_has_inner = true;
                    let inner_ci = !inner.chars().any(char::is_uppercase);
                    ByteRegex::new_multiline(re_escape(&inner).as_bytes(), inner_ci, false)
                        .map(Box::new)
                        .map_err(|e| format!("the pattern `{inner}`: {e}"))?
                } else {
                    ByteRegex::new_multiline(b"a", false, false).map(Box::new).map_err(|e| format!("{e}"))?
                };
                (re, false)
            }
            GrepMode::Literal | GrepMode::Regex | GrepMode::Symbol => {
                let src = match mode {
                    GrepMode::Literal => re_escape(pattern),
                    GrepMode::Regex => pattern.to_string(),
                    GrepMode::Symbol => format!(r"(?-u:\b)(?:{DEFINES})(?:<[^>\n]*>)?[ \t*&]+(?:mut[ \t]+)?{}(?-u:\b)", re_escape(pattern)),
                    _ => unreachable!(),
                };
                let case_insensitive = smart_ci && mode != GrepMode::Symbol;
                let re = ByteRegex::new_multiline(src.as_bytes(), case_insensitive, dot_all)
                    .map(Box::new)
                    .map_err(|e| format!("the pattern `{pattern}`: {e}"))?;
                (re, multiline)
            }
        };
        Ok(Grep {
            pattern: pattern.to_string(),
            mode,
            multiline: effective_ml,
            dot_all,
            max_per_file: 5,
            max_file_size: MAX_FILE,
            max_columns: DEFAULT_MAX_COLUMNS,
            max_total_matches: None,
            collect_mode: CollectMode::Full,
            count_omitted: false,
            budget: Some(std::time::Duration::from_millis(250)),
            re,
            fuzzy,
            json_proj,
            json_needle,
            json_ci,
            fact_tape,
            fact_has_inner,
        })
    }

    /// The matching lines of a buffer the caller already has — a plain
    /// file's bytes or an adapter's rendered text.
    pub fn lines_in(&self, buf: &[u8]) -> Vec<(usize, String)> {
        collect_lines(self, buf)
    }
}

/// The answer to a content search.
#[derive(Default)]
pub struct GrepResult {
    pub files: Vec<FileMatches>,
    pub candidates: usize,
    pub read: usize,
    /// Total match entries collected across [`Self::files`].
    pub total_matches: usize,
    /// False if the time budget ran out before every candidate was read.
    pub complete: bool,
    /// True if scanning stopped early due to the file or total-match limit.
    pub limit_reached: bool,
    /// Candidates remaining unread when the scan stopped early.
    pub unread_candidates: usize,
    /// Matched files that had additional matches omitted by `max_per_file`.
    pub truncated_files: usize,
    /// Total matches omitted in listed files due to `max_per_file` (exact when `Grep::count_omitted` is set).
    pub omitted_in_listed: usize,
    /// Candidate files skipped because they exceeded `max_file_size`.
    pub oversized: usize,
    /// Paths that exceeded `max_file_size` when checked on disk (populated for deduplication).
    pub oversized_paths: Vec<Vec<u8>>,
    pub skipped: Vec<Skipped>,
    pub error: Option<String>,
}

/// A candidate the search could not confirm, and why.
pub struct Skipped {
    pub path: Vec<u8>,
    pub reason: &'static str,
}

/// One file that matched, with its matching lines.
pub struct FileMatches {
    pub path: Vec<u8>,
    pub lines: Vec<(usize, String)>,
    /// Total matches found in this file (`>= lines.len()`).
    pub match_count: usize,
    /// True when more matches existed in this file past `max_per_file` or `max_total_matches`.
    pub truncated: bool,
}

/// Result of attempting to render a file through an [`AdapterReader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterOutcome {
    /// No adapter claimed the file (fall through to plain-byte search).
    Unclaimed,
    /// An adapter decoded the file and streamed its rendered documents.
    Handled,
    /// An adapter claimed the file, but its size exceeded `max_bytes`.
    TooLarge,
}

/// The bytes an adapter rendered for one path.
pub struct Rendered {
    pub path: Vec<u8>,
    pub bytes: Vec<u8>,
}

/// The adapter seam: a file an adapter claims is read through it, so a
/// PDF's words and an archive member's content are searched like any other
/// file's bytes. An empty vector means no adapter claims the file.
///
/// The search does not check for a cloud placeholder before it asks: an
/// implementation opens files with [`open_regular_with_limit`], which does.
pub trait AdapterReader: Send + Sync {
    fn rendered(&self, path: &[u8]) -> Vec<Rendered>;

    /// Stream rendered documents one at a time, stopping early as soon as
    /// `on_unit` returns `false`. Returns `true` when at least one document
    /// was supplied by an adapter, or `false` when no adapter claimed the file.
    fn for_each_rendered(&self, path: &[u8], on_unit: &mut dyn FnMut(Rendered) -> bool) -> bool {
        let units = self.rendered(path);
        if units.is_empty() {
            return false;
        }
        for unit in units {
            if !on_unit(unit) {
                break;
            }
        }
        true
    }

    /// Stream rendered documents enforcing `max_bytes` (`0` = unlimited) so
    /// oversized documents/archives are reported as [`AdapterOutcome::TooLarge`]
    /// instead of silently truncated.
    fn for_each_rendered_with_limit(&self, path: &[u8], _max_bytes: u64, on_unit: &mut dyn FnMut(Rendered) -> bool) -> AdapterOutcome {
        if self.for_each_rendered(path, on_unit) { AdapterOutcome::Handled } else { AdapterOutcome::Unclaimed }
    }

    /// Return file and adapter metadata facts as `(name, value)` pairs for `fact:` filtering.
    fn facts(&self, _path: &[u8]) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// How much of a path a query rules out. Retained as a public type for the
/// API the plan used to expose; with no index there is no narrowing plan.
#[derive(Debug, Clone)]
pub enum TQ {
    All,
    Tri(u32),
    Pair(u32),
    And(Vec<TQ>),
    Or(Vec<TQ>),
}

/// The world a content search runs in.
pub struct Scope<'a> {
    pub root: &'a [u8],
    pub live: &'a Live,
    pub home: &'a [u8],
    pub index: Option<&'a Content>,
    pub adapter: Option<&'a dyn AdapterReader>,
}

/// How many candidates one worker claims at a time.
///
/// A chunk is the unit the pool's counter hands out: a file read is orders
/// of magnitude dearer than the hand-off, and a chunk small enough to be
/// stolen keeps a worker that drew slow files from holding the round
/// behind it.
const CHUNK: usize = 8;

/// Chunks per worker in one round: more pieces than workers, so a worker
/// that finishes early steals one.
const CHUNKS_PER_WORKER: usize = 2;

/// The smallest candidate list worth a pool: below it the hand-off costs
/// more than the reads it would share.
const PARALLEL_MIN: usize = CHUNK * 2;

/// What reading one candidate produced.
enum Verdict {
    /// The bytes carried matching lines.
    Match(FileMatches),
    /// The candidate exceeded `max_file_size` and was not read.
    TooLarge,
    /// The candidate was not read, and why.
    Skip(&'static str),
    /// The bytes were read, and nothing matched.
    NoMatch,
}

/// Read one candidate: an adapter's rendering if one claims the path,
/// otherwise the bytes on disk, enforcing `g.max_file_size` (`0` = unlimited).
///
/// `buf` is the caller's scratch. A worker reads one candidate at a time,
/// so the buffer is reused instead of allocated per file; `lines_in`
/// returns owned lines, so nothing in the answer points into it.
fn read_candidate(
    g: &Grep,
    path: &[u8],
    adapter: Option<&dyn AdapterReader>,
    buf: &mut Vec<u8>,
    scratch: &mut rgx_core::searcher::Scratch,
    offsets: &mut Vec<usize>,
) -> Verdict {
    if let Some(ref tape) = g.fact_tape {
        if placeholder::is_placeholder_path(path) {
            return Verdict::Skip(placeholder::PLACEHOLDER_REASON);
        }
        if tape.tape.out.is_const() == Some(false) {
            return Verdict::NoMatch;
        }
        let path_str = String::from_utf8_lossy(path);
        let fmt = rgx_core::filter::ext_of(&path_str).unwrap_or("unknown");
        let mut fields = rgx_core::filter::file_facts(&path_str, fmt);
        if let Some(a) = adapter {
            for (k, v) in a.facts(path) {
                fields.push(rgx_core::filter::Field::new(&k, &v));
            }
        }
        if !tape.matches(&fields) {
            return Verdict::NoMatch;
        }
        if !g.fact_has_inner {
            let summary = fields.iter().take(6).map(|f| format!("{}={}", f.name, f.value)).collect::<Vec<_>>().join(" · ");
            let lines = if g.collect_mode == CollectMode::CountOnly { Vec::new() } else { alloc::vec![(1, summary)] };
            return Verdict::Match(FileMatches { path: path.to_vec(), lines, match_count: 1, truncated: false });
        }
    }
    // `jpath:` operates directly on raw JSON/JSONC/NDJSON bytes (bypassing adapters).
    if let Some(a) = adapter
        && g.json_proj.is_none()
    {
        let mut lines = Vec::new();
        let mut match_count = 0usize;
        let mut truncated = false;
        let outcome = a.for_each_rendered_with_limit(path, g.max_file_size, &mut |unit| {
            let room = g.max_per_file.saturating_sub(lines.len());
            let unit_mode = if g.collect_mode == CollectMode::CountOnly || room == 0 { CollectMode::CountOnly } else { g.collect_mode };
            let collected = collect_lines_with(g, unit_mode, room, &unit.bytes, Some(path), scratch, offsets);
            match_count += collected.match_count;
            if collected.truncated || (room == 0 && collected.match_count > 0) {
                truncated = true;
            }
            lines.extend(collected.lines);
            g.collect_mode == CollectMode::CountOnly || !truncated || g.count_omitted
        });
        match outcome {
            AdapterOutcome::TooLarge => return Verdict::TooLarge,
            AdapterOutcome::Handled => {
                return if match_count == 0 {
                    Verdict::NoMatch
                } else {
                    Verdict::Match(FileMatches { path: path.to_vec(), lines, match_count, truncated })
                };
            }
            AdapterOutcome::Unclaimed => {}
        }
    }
    let (file, hint) = match open_checked(path, g.max_file_size) {
        Ok(pair) => pair,
        Err(Refused::Placeholder) => return Verdict::Skip(placeholder::PLACEHOLDER_REASON),
        Err(Refused::TooLarge) => return Verdict::TooLarge,
        Err(Refused::Unopenable) => return Verdict::Skip(SKIP_UNOPENABLE),
    };
    use std::io::Read;
    buf.clear();
    buf.reserve(hint);
    let read_res = if g.max_file_size == 0 {
        let mut f = file;
        f.read_to_end(buf)
    } else {
        file.take(g.max_file_size.saturating_add(1)).read_to_end(buf)
    };
    if read_res.is_err() {
        return Verdict::Skip(SKIP_READ_FAILED);
    }
    if g.max_file_size > 0 && buf.len() as u64 > g.max_file_size {
        return Verdict::TooLarge;
    }
    let collected = collect_lines_with(g, g.collect_mode, g.max_per_file, buf, Some(path), scratch, offsets);
    if collected.match_count == 0 {
        Verdict::NoMatch
    } else {
        Verdict::Match(FileMatches {
            path: path.to_vec(),
            lines: collected.lines,
            match_count: collected.match_count,
            truncated: collected.truncated,
        })
    }
}

/// Take one candidate's verdict into the answer.
///
/// `false` when the answer is full, so the walk stops exactly where the
/// one-thread loop's `limit` / `max_total_matches` check stopped it.
fn record(r: &mut GrepResult, path: &[u8], v: Verdict, limit: usize, max_total_matches: Option<usize>) -> bool {
    match v {
        Verdict::Match(mut f) => {
            r.read += 1;
            let hit_per_file_cap = f.truncated;
            let per_file_omitted = f.match_count.saturating_sub(f.lines.len());
            if let Some(cap) = max_total_matches {
                let room = cap.saturating_sub(r.total_matches);
                if room == 0 {
                    r.limit_reached = true;
                    return false;
                }
                if f.lines.len() > room {
                    f.lines.truncate(room);
                    f.truncated = true;
                    r.limit_reached = true;
                }
            }
            if hit_per_file_cap {
                r.truncated_files += 1;
                r.omitted_in_listed += per_file_omitted;
            }
            let counted = if f.lines.is_empty() { f.match_count } else { f.lines.len() };
            r.total_matches += counted;
            r.files.push(f);
            let full_files = r.files.len() >= limit;
            let full_matches = max_total_matches.is_some_and(|cap| r.total_matches >= cap);
            !(full_files || full_matches)
        }
        Verdict::TooLarge => {
            r.oversized += 1;
            r.oversized_paths.push(path.to_vec());
            true
        }
        Verdict::Skip(reason) => {
            r.skipped.push(Skipped { path: path.to_vec(), reason });
            true
        }
        Verdict::NoMatch => {
            r.read += 1;
            true
        }
    }
}

/// The walk as it was written: one candidate after another, in order.
///
/// This is the reference the parallel walk is held to, and it is the path
/// a single worker takes: with the width at one, or too few candidates to
/// be worth a pool, [`verify_paths_with`] chooses it.
fn verify_sequential(g: &Grep, paths: &[impl AsRef<[u8]> + Sync], limit: usize, adapter: Option<&dyn AdapterReader>) -> GrepResult {
    let mut r = GrepResult { candidates: paths.len(), complete: true, ..Default::default() };
    let began = std::time::Instant::now();
    let mut buf = Vec::new();
    let mut scratch = rgx_core::searcher::Scratch::new();
    let mut offsets = Vec::new();
    let mut processed = 0usize;
    for p in paths {
        if r.files.len() >= limit || g.max_total_matches.is_some_and(|cap| r.total_matches >= cap) {
            r.limit_reached = true;
            break;
        }
        if let Some(b) = g.budget
            && began.elapsed() >= b
        {
            r.complete = false;
            break;
        }
        let path = p.as_ref();
        let v = read_candidate(g, path, adapter, &mut buf, &mut scratch, &mut offsets);
        processed += 1;
        if !record(&mut r, path, v, limit, g.max_total_matches) {
            break;
        }
    }
    r.unread_candidates = paths.len().saturating_sub(processed);
    if r.unread_candidates > 0 && r.complete {
        r.limit_reached = true;
    }
    r
}

/// The walk split across the pool's workers, at a width the caller names.
///
/// The answer keeps the candidate order: each worker's verdicts are folded
/// back in candidate order, so the files, the skip notes, their lines and
/// their order are the ones [`verify_sequential`] produces. A round is a
/// batch of chunks claimed from the pool's counter; the fold between
/// rounds is where the limit and the budget stop the work, so a round is
/// the most work that can run past the stopping point.
///
/// The budget keeps its meaning per candidate: every worker checks the
/// clock before it opens the next file, and the fold ends the answer at
/// the first candidate no worker read, so the answer is the prefix one
/// ordered reader could have reached in the same wall time.
fn verify_parallel_at<T: AsRef<[u8]> + Sync>(width: usize, g: &Grep, paths: &[T], limit: usize, adapter: Option<&dyn AdapterReader>) -> GrepResult {
    let n = paths.len();
    let width = width.max(1);
    let mut r = GrepResult { candidates: n, complete: true, ..Default::default() };
    let began = std::time::Instant::now();
    // Adaptive round sizing: start small when a low limit/match cap is requested
    // so common words stop after reading a handful of files instead of a full
    // multi-core wave, then double each round up to `full_round` so rare words
    // saturate every worker with deterministic candidate-order parity.
    let full_round = width.saturating_mul(CHUNKS_PER_WORKER).saturating_mul(CHUNK).min(n.max(1));
    let effective_cap = g.max_total_matches.map_or(limit, |m| limit.min(m));
    let mut round = if effective_cap < full_round { effective_cap.saturating_mul(4).clamp(CHUNK, full_round) } else { full_round };
    struct WorkerState {
        buf: Vec<u8>,
        scratch: rgx_core::searcher::Scratch,
        offsets: Vec<usize>,
    }
    struct PooledBuf<'a> {
        pool: &'a std::sync::Mutex<Vec<WorkerState>>,
        state: WorkerState,
    }
    impl Drop for PooledBuf<'_> {
        fn drop(&mut self) {
            if self.state.buf.capacity() <= 8 * 1024 * 1024
                && let Ok(mut g) = self.pool.lock()
            {
                g.push(WorkerState {
                    buf: core::mem::take(&mut self.state.buf),
                    scratch: core::mem::replace(&mut self.state.scratch, rgx_core::searcher::Scratch::new()),
                    offsets: core::mem::take(&mut self.state.offsets),
                });
            }
        }
    }
    let pool: std::sync::Mutex<Vec<WorkerState>> = std::sync::Mutex::new(Vec::with_capacity(width));
    let mut at = 0;
    let mut processed = 0usize;
    while at < n {
        let end = (at + round).min(n);
        let chunks = (end - at).div_ceil(CHUNK);
        let parts = rgy_par::each_index_at(
            width,
            chunks,
            || PooledBuf {
                pool: &pool,
                state: pool.lock().ok().and_then(|mut g| g.pop()).unwrap_or_else(|| WorkerState {
                    buf: Vec::new(),
                    scratch: rgx_core::searcher::Scratch::new(),
                    offsets: Vec::new(),
                }),
            },
            |pooled, ci| {
                let start = at + ci * CHUNK;
                let stop = end.min(start + CHUNK);
                let mut out = Vec::with_capacity(stop - start);
                for p in &paths[start..stop] {
                    if let Some(b) = g.budget
                        && began.elapsed() >= b
                    {
                        break;
                    }
                    let st = &mut pooled.state;
                    out.push(read_candidate(g, p.as_ref(), adapter, &mut st.buf, &mut st.scratch, &mut st.offsets));
                }
                out
            },
        );

        let mut done = false;
        for (ci, part) in parts.into_iter().enumerate() {
            let start = at + ci * CHUNK;
            let stop = end.min(start + CHUNK);
            // A chunk shorter than its range is a worker that met the
            // deadline: every candidate from there on was not read, and the
            // answer ends where one reader would have ended it.
            let spent = part.len() < stop - start;
            for (k, v) in part.into_iter().enumerate() {
                processed = start + k + 1;
                if !record(&mut r, paths[start + k].as_ref(), v, limit, g.max_total_matches) {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
            if spent {
                r.complete = false;
                done = true;
            }
        }
        if done {
            break;
        }
        at = end;
        round = round.saturating_mul(2).min(full_round);
    }
    r.unread_candidates = n.saturating_sub(processed);
    if r.unread_candidates > 0 && r.complete {
        r.limit_reached = true;
    }
    r
}

/// Confirm `paths` against the bytes on disk.
///
/// Each candidate is opened, capped at `MAX_FILE * 4` bytes, and matched with
/// [`Grep::lines_in`]. An adapter that claims the path supplies its rendered
/// bytes instead. The `limit` caps files returned, and `budget` caps the
/// wall time; a search that stopped early says so with `complete = false`.
///
/// The candidates are read on the pool's workers, at the width
/// [`rgy_par::read_workers`] reports (what the caller set, `RGY_NUM_THREADS`,
/// or the machine's threads up to twelve). The answer is folded back in candidate order, so it is the same
/// answer the one-thread walk gives: the same files, in the same order.
/// A width of one, or a list too short to be worth a hand-off, runs the
/// one-thread walk itself.
pub fn verify_paths_with(g: &Grep, paths: &[impl AsRef<[u8]> + Sync], limit: usize, adapter: Option<&dyn AdapterReader>) -> GrepResult {
    if limit == 0 {
        return GrepResult { candidates: paths.len(), complete: true, ..Default::default() };
    }
    let width = rgy_par::read_workers();
    if width <= 1 || paths.len() < PARALLEL_MIN {
        return verify_sequential(g, paths, limit, adapter);
    }
    verify_parallel_at(width, g, paths, limit, adapter)
}

/// [`verify_paths_with`] with no adapter.
pub fn verify_paths(g: &Grep, paths: &[impl AsRef<[u8]> + Sync], limit: usize) -> GrepResult {
    verify_paths_with(g, paths, limit, None)
}

/// [`verify_paths`] plus the skip notes a caller wants on stderr.
pub fn verify(g: &Grep, paths: &[impl AsRef<[u8]> + Sync], limit: usize) -> GrepResult {
    let r = verify_paths(g, paths, limit);
    let mut err = std::io::stderr().lock();
    for s in &r.skipped {
        use std::io::Write;
        let _ = err.write_all(format!("{}: {}\n", String::from_utf8_lossy(&s.path), s.reason).as_bytes());
    }
    r
}

/// Join an index-relative path onto a normalized root (`/` separated).
fn join_normalized_root(root_prefix: &[u8], rel: &[u8]) -> Vec<u8> {
    let rel = rel.strip_prefix(b"/").unwrap_or(rel);
    let mut full = Vec::with_capacity(root_prefix.len() + 1 + rel.len());
    full.extend_from_slice(root_prefix);
    if !full.is_empty() && !full.ends_with(b"/") && !rel.is_empty() {
        full.push(b'/');
    }
    full.extend_from_slice(rel);
    full
}

/// Candidate paths produced by [`scan_all_paths`], plus how many matching
/// entries exceeded `max_file_size` and were held back.
pub struct ScanCandidates {
    pub paths: Vec<Vec<u8>>,
    pub oversized: usize,
    /// Populated only when `collect_oversized` is requested (multi-alternative deduplication).
    pub oversized_paths: Vec<Vec<u8>>,
}

/// Every candidate file a content query selects, newest first, with no
/// `limit × 16` or 200,000 cap. Files larger than `max_file_size` (when non-zero)
/// are counted in [`ScanCandidates::oversized`] rather than silently dropped.
pub fn scan_all_paths(root: &[u8], live: &Live, q: Query, max_file_size: u64) -> ScanCandidates {
    scan_all_paths_ex(root, live, q, max_file_size, false)
}

/// Like [`scan_all_paths`], optionally recording oversized paths for
/// cross-alternative deduplication without allocating them on single-alternative queries.
pub fn scan_all_paths_ex(root: &[u8], live: &Live, mut q: Query, max_file_size: u64, collect_oversized: bool) -> ScanCandidates {
    q.kind = Some(rgy_discovery::walk::KIND_FILE);
    q.limit = usize::MAX;
    let root_prefix: Vec<u8> = root.iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect();
    let mut p = Vec::new();
    let mut files: Vec<(Vec<u8>, u32)> = Vec::new();
    let mut oversized = 0usize;
    let mut oversized_paths = Vec::new();
    for h in (Searcher { live }).search(&q) {
        let (path, size, mtime) = match h.over {
            Some(path) => {
                let sz = live.over.get(&path).map_or(0, |e| e.size);
                (path, sz, h.mtime)
            }
            None => {
                let idx = h.idx as usize;
                live.base.path(idx, &mut p);
                (join_normalized_root(&root_prefix, &p), live.base.size_of(idx), live.base.mtime()[idx])
            }
        };
        if max_file_size > 0 && size > max_file_size {
            oversized += 1;
            if collect_oversized {
                oversized_paths.push(path);
            }
            continue;
        }
        files.push((path, mtime));
    }
    files.sort_by_key(|(_, m)| std::cmp::Reverse(*m));
    ScanCandidates { paths: files.into_iter().map(|(p, _)| p).collect(), oversized, oversized_paths }
}

/// The candidate files a content query might match, newest first.
///
/// Retained for interactive callers (`searchd`) that pass a bounded `q.limit`;
/// one-shot CLI searches use [`scan_all_paths`] via [`answer_with`].
pub fn scan_paths(root: &[u8], live: &Live, mut q: Query) -> Vec<Vec<u8>> {
    q.kind = Some(rgy_discovery::walk::KIND_FILE);
    q.limit = q.limit.max(1).saturating_mul(CANDIDATES_PER_FILE).min(MAX_CANDIDATES);
    q.size = (q.size.0, q.size.1.min(MAX_FILE));
    let root_prefix: Vec<u8> = root.iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect();
    let mut p = Vec::new();
    let mut files: Vec<(Vec<u8>, u32)> = Searcher { live }
        .search(&q)
        .into_iter()
        .map(|h| match h.over {
            Some(path) => (path, h.mtime),
            None => {
                live.base.path(h.idx as usize, &mut p);
                (join_normalized_root(&root_prefix, &p), live.base.mtime()[h.idx as usize])
            }
        })
        .collect();
    files.sort_by_key(|(_, m)| std::cmp::Reverse(*m));
    files.into_iter().map(|(p, _)| p).collect()
}

/// Grep `g` over the files `q` selects under `root`.
pub fn answer(g: &Grep, q: &Query, root: &[u8], live: &Live, home: &[u8], index: Option<&Content>, limit: usize) -> GrepResult {
    answer_with(g, q, Scope { root, live, home, index, adapter: None }, limit)
}

/// [`answer`] with the full scope, including an adapter reader.
pub fn answer_with(g: &Grep, q: &Query, scope: Scope<'_>, limit: usize) -> GrepResult {
    let _ = scope.index; // no persisted index: the direct path is the answer
    let scanned = scan_all_paths(scope.root, scope.live, q.clone_for_scan(), g.max_file_size);
    let mut r = verify_paths_with(g, &scanned.paths, limit, scope.adapter);
    r.oversized += scanned.oversized;
    if !r.complete {
        r.error = Some("the content search ran out of its time budget".to_string());
    }
    r
}

/// The plan the daemon asks for: which paths the index can vouch for, and
/// which must be read directly. Uses [`scan_all_paths`] so the daemon is not
/// silently capped at 800 candidates (its wall-clock budget bounds latency).
pub fn plan(g: &Grep, q: &Query, root: &[u8], live: &Live, _home: &[u8], _index: Option<&Content>) -> (HashSet<Vec<u8>>, Vec<Vec<u8>>, GrepResult) {
    let scanned = scan_all_paths(root, live, q.clone_for_scan(), g.max_file_size);
    let r = GrepResult { candidates: scanned.paths.len(), oversized: scanned.oversized, complete: true, ..Default::default() };
    (HashSet::new(), scanned.paths, r)
}

/// The docs a directory (and its tree) would index. With no index there is
/// nothing to build, so the daemon's content thread waits on the tree
/// changing instead of walking it on a timer.
#[derive(Default)]
pub struct Docs {
    paths: Vec<Vec<u8>>,
}

impl Docs {
    pub fn len(&self) -> usize {
        self.paths.len()
    }
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
    pub fn batches(&self) -> Vec<std::ops::Range<usize>> {
        if self.paths.is_empty() { Vec::new() } else { core::iter::once(0..self.paths.len()).collect() }
    }
}

/// A persisted segment. The replacement keeps no segments; the type stays
/// so the daemon's lifecycle compiles unchanged.
#[derive(Clone, Default)]
pub struct Segment {
    pub id: u64,
    pub ndocs: usize,
    pub live_docs: usize,
}

impl Segment {
    pub fn path(&self, _d: u32) -> &[u8] {
        b""
    }
    pub fn is_dead(&self, _d: u32) -> bool {
        false
    }
}

/// The inert content index. `open` and `open_shared` never read or write a
/// file; `segs` is always empty, so the CLI's index probe declines it and
/// the daemon answers through the direct path.
pub struct Content {
    pub dir: PathBuf,
    pub segs: Vec<Segment>,
    next_id: u64,
    _seen: BTreeMap<Vec<u8>, u32>,
}

impl Content {
    pub fn open_shared(dir: PathBuf) -> Content {
        Content::open(dir)
    }
    pub fn open(dir: PathBuf) -> Content {
        Content { dir, segs: Vec::new(), next_id: 0, _seen: BTreeMap::new() }
    }
    pub fn docs(&self) -> usize {
        self.segs.iter().map(|s| s.live_docs).sum()
    }
    pub fn bytes(&self) -> usize {
        0
    }
    pub fn diff(&mut self, _wants: Vec<(Vec<u8>, bool, Docs)>) -> Docs {
        Docs::default()
    }
    pub fn changed_dirs(&self, _since: u32) -> Vec<Vec<u8>> {
        Vec::new()
    }
    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
    pub fn push(&mut self, seg: Segment) {
        self.segs.push(seg);
    }
    pub fn sync(&mut self, _live: &Live, _home: &[u8], _dirs: &[Vec<u8>], _trees: &[Vec<u8>], _root: &[u8]) -> usize {
        0
    }
    pub fn merge_plan(&self) -> Option<Vec<u64>> {
        None
    }
    pub fn segments(&self, ids: &[u64]) -> Vec<&Segment> {
        self.segs.iter().filter(|s| ids.contains(&s.id)).collect()
    }
    pub fn replace(&mut self, ids: &[u64], seg: Segment) {
        self.segs.retain(|s| !ids.contains(&s.id));
        self.segs.push(seg);
    }
    pub fn search(&self, _g: &Grep, _filt: &Query) -> GrepResult {
        GrepResult::default()
    }
    pub fn covers(&self, _root: &[u8], _path: &[u8], _home: &[u8], _q: &Query) -> bool {
        false
    }
}

/// No segment is ever built: the direct path is the only index.
pub fn build_segment(_dir: &Path, _id: u64, _docs: &Docs, _range: std::ops::Range<usize>) -> Option<Segment> {
    None
}
pub fn merge(_dir: &Path, _id: u64, _segs: &[&Segment]) -> Option<Segment> {
    None
}

/// A path the content path would have indexed. Retained for API parity; the
/// replacement indexes nothing.
pub fn eligible(path: &[u8], size: u64, _home: &[u8]) -> bool {
    size <= MAX_FILE && !placeholder::is_placeholder_path(path)
}
pub fn in_scope(path: &[u8], home: &[u8]) -> bool {
    home.is_empty() || path.starts_with(home)
}
pub fn wanted(_live: &Live, _home: &[u8], _dir: &[u8], _recursive: bool, _root: &[u8]) -> Docs {
    Docs::default()
}
pub fn wants(_live: &Live, _home: &[u8], _dirs: &[Vec<u8>], _trees: &[Vec<u8>], _root: &[u8]) -> Vec<(Vec<u8>, bool, Docs)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }
    impl TempDir {
        fn new() -> TempDir {
            let mut p = std::env::temp_dir();
            p.push(format!(
                "rgy-content-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::fs::create_dir_all(&p).unwrap();
            TempDir { path: p }
        }
        fn file(&self, name: &str, bytes: &[u8]) -> Vec<u8> {
            let p = self.path.join(name);
            let b = p.to_string_lossy().into_owned().into_bytes();
            std::fs::write(&p, bytes).unwrap();
            b
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn a_literal_finds_the_lines_it_matches() {
        let g = Grep::new("needle", GrepMode::Literal).unwrap();
        let lines = g.lines_in(b"one\na needle here\ntwo\nneedle again\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].0, 2);
        assert!(lines[0].1.contains("needle"));
    }

    #[test]
    fn smart_case_is_case_insensitive_without_capitals() {
        let g = Grep::new("needle", GrepMode::Literal).unwrap();
        assert_eq!(g.lines_in(b"NEEDLE").len(), 1);
        let g = Grep::new("Needle", GrepMode::Literal).unwrap();
        assert_eq!(g.lines_in(b"NEEDLE").len(), 0);
    }

    #[test]
    fn a_refused_pattern_is_refused_by_the_engine() {
        assert!(Grep::new(r"\p{L}+", GrepMode::Regex).is_err());
        assert!(Grep::new(r"foo(?=bar)", GrepMode::Regex).is_err());
    }

    #[test]
    fn a_symbol_pattern_matches_a_declaration() {
        let g = Grep::new("widget", GrepMode::Symbol).unwrap();
        assert_eq!(g.lines_in(b"fn widget() -> u32 { 1 }").len(), 1);
        assert_eq!(g.lines_in(b"let x = widget;").len(), 0);
    }

    #[test]
    fn verify_reads_real_files_and_skips_missing_ones() {
        let d = TempDir::new();
        let a = d.file("a.txt", b"alpha\nbeta\n");
        let b = d.file("b.txt", b"nothing here\n");
        let missing = d.path.join("gone.txt").to_string_lossy().into_owned().into_bytes();
        let g = Grep::new("alpha", GrepMode::Literal).unwrap();
        let r = verify_paths_with(&g, &[a, b, missing], 10, None);
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].lines[0].0, 1);
        assert_eq!(r.skipped.len(), 1);
        assert_eq!(r.skipped[0].reason, SKIP_UNOPENABLE);
        assert!(r.complete);
    }

    /// The budget is what truncates an answer, and dropping it is what stops
    /// the truncation.
    ///
    /// `Grep::new` brings a 250 ms wall-clock budget, which is right for a
    /// preview and wrong for a one-shot command: on a loaded machine the
    /// budget can be spent before the first file is read, and a corpus that
    /// does contain the pattern answers "no match". This is the control for
    /// that: the same files, the same pattern, twice — once with the budget
    /// gone at zero and once with none at all.
    #[test]
    fn the_budget_is_what_truncates_the_answer() {
        let d = TempDir::new();
        let paths: Vec<Vec<u8>> = (0..4).map(|i| d.file(&format!("b{i}.txt"), b"needle\n")).collect();

        // A budget that has already run out: nothing is read, and the answer
        // says it is not complete.
        let mut spent = Grep::new("needle", GrepMode::Literal).unwrap();
        spent.budget = Some(std::time::Duration::ZERO);
        let r = verify_paths_with(&spent, &paths, 10, None);
        assert!(!r.complete, "the budget was spent, so the answer is partial");
        assert!(r.files.is_empty(), "and no file was read");

        // No budget at all: every file is read, and the answer is whole.
        let mut whole = Grep::new("needle", GrepMode::Literal).unwrap();
        whole.budget = None;
        let r = verify_paths_with(&whole, &paths, 10, None);
        assert!(r.complete, "with no budget the answer is whole");
        assert_eq!(r.files.len(), 4, "and every file was read");
    }

    #[test]
    fn the_limit_caps_the_answer() {
        let d = TempDir::new();
        let paths: Vec<Vec<u8>> = (0..4).map(|i| d.file(&format!("f{i}.txt"), b"hit\n")).collect();
        let g = Grep::new("hit", GrepMode::Literal).unwrap();
        let r = verify_paths_with(&g, &paths, 2, None);
        assert_eq!(r.files.len(), 2);
    }

    /// The whole answer as one comparable value: the files with their lines,
    /// the skip notes, the counters and the order. Two walks that produced
    /// the same search produce the same fingerprint.
    fn fingerprint(r: &GrepResult) -> String {
        let mut s = format!("candidates={} read={} complete={}\n", r.candidates, r.read, r.complete);
        for f in &r.files {
            s.push_str(&format!("file {:?} {:?}\n", String::from_utf8_lossy(&f.path), f.lines));
        }
        for k in &r.skipped {
            s.push_str(&format!("skip {:?} {}\n", String::from_utf8_lossy(&k.path), k.reason));
        }
        s
    }

    /// The parallel walk is the same search as the one-thread walk: same
    /// files, same lines, same skip notes, same counters, same order.
    #[test]
    fn the_parallel_walk_answers_what_the_one_thread_walk_answers() {
        let d = TempDir::new();
        let mut paths: Vec<Vec<u8>> = (0..24)
            .map(|i| {
                let body = if i % 3 == 0 { format!("alpha\nneedle at {i}\nomega\n") } else { format!("alpha\nnothing at {i}\nomega\n") };
                d.file(&format!("f{i:02}.txt"), body.as_bytes())
            })
            .collect();
        // A candidate that is gone and one that is not a regular file: both
        // are skipped, and the notes are part of the answer.
        paths.push(d.path.join("gone.txt").to_string_lossy().into_owned().into_bytes());
        paths.push(d.path.to_string_lossy().into_owned().into_bytes());

        let mut g = Grep::new("needle", GrepMode::Literal).unwrap();
        g.budget = None;
        let one = verify_sequential(&g, &paths, 100, None);
        let many = verify_parallel_at(4, &g, &paths, 100, None);
        assert_eq!(fingerprint(&one), fingerprint(&many));
        assert_eq!(many.files.len(), 8, "every third file carries the pattern");
    }

    /// The limit ends both walks in the same place, and a skip a worker
    /// reached past that place is not in the answer: the answer is the
    /// candidate-order prefix, not whatever the workers happened to touch.
    #[test]
    fn the_parallel_walk_stops_at_the_limit_where_the_walk_does() {
        let d = TempDir::new();
        let mut paths: Vec<Vec<u8>> =
            (0..24).map(|i| d.file(&format!("g{i:02}.txt"), if i % 4 == 0 { b"needle\n".as_slice() } else { b"plain\n".as_slice() })).collect();
        // The missing candidate sits after the second match: the workers
        // reach it, the answer must not.
        paths.insert(5, d.path.join("gone.txt").to_string_lossy().into_owned().into_bytes());

        let mut g = Grep::new("needle", GrepMode::Literal).unwrap();
        g.budget = None;
        let one = verify_sequential(&g, &paths, 2, None);
        let many = verify_parallel_at(4, &g, &paths, 2, None);
        assert_eq!(fingerprint(&one), fingerprint(&many));
        assert_eq!(many.files.len(), 2);
        assert!(many.skipped.is_empty(), "the skip after the limit is not in the answer");
    }

    /// A budget already spent stops the parallel walk before any worker
    /// reads a candidate: the deadline is checked inside the workers, not
    /// after they all finish.
    #[test]
    fn the_parallel_walk_stops_at_a_spent_budget_without_reading_candidates() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(AtomicUsize);
        impl AdapterReader for Counting {
            fn rendered(&self, path: &[u8]) -> Vec<Rendered> {
                self.0.fetch_add(1, Ordering::Relaxed);
                vec![Rendered { path: path.to_vec(), bytes: b"needle\n".to_vec() }]
            }
        }
        let paths: Vec<Vec<u8>> = (0..4096).map(|i| format!("virtual/{i:04}.txt").into_bytes()).collect();
        let mut g = Grep::new("needle", GrepMode::Literal).unwrap();
        g.budget = Some(std::time::Duration::ZERO);
        let counted = Counting(AtomicUsize::new(0));
        let r = verify_parallel_at(4, &g, &paths, 10_000, Some(&counted));
        assert!(!r.complete, "the budget ran out");
        assert!(r.files.is_empty(), "and no candidate was read");
        assert_eq!(counted.0.load(Ordering::Relaxed), 0, "no worker read a candidate after the deadline");

        // The control: without the budget the same scan reads every
        // candidate, so zero above is the deadline and not a counter that
        // never runs.
        g.budget = None;
        let counted = Counting(AtomicUsize::new(0));
        let r = verify_parallel_at(4, &g, &paths, 10_000, Some(&counted));
        assert!(r.complete);
        assert_eq!(r.files.len(), 4096, "every candidate answered, in candidate order");
        assert_eq!(r.files[0].path, paths[0]);
        assert_eq!(r.files[4095].path, paths[4095]);
        assert_eq!(counted.0.load(Ordering::Relaxed), 4096);
    }

    /// A budget that runs out mid-corpus stops the walk there: it does not
    /// read the rest of the corpus, and it does not wait for the work the
    /// budget was meant to bound. The corpus below needs about five seconds
    /// of worker time at four workers; a 20 ms budget has to come back.
    #[test]
    fn the_parallel_walk_stops_mid_corpus_when_the_budget_runs_out() {
        struct Slow;
        impl AdapterReader for Slow {
            fn rendered(&self, path: &[u8]) -> Vec<Rendered> {
                std::thread::sleep(std::time::Duration::from_millis(5));
                vec![Rendered { path: path.to_vec(), bytes: b"needle\n".to_vec() }]
            }
        }
        let paths: Vec<Vec<u8>> = (0..4096).map(|i| format!("slow/{i:04}.txt").into_bytes()).collect();
        let mut g = Grep::new("needle", GrepMode::Literal).unwrap();
        g.budget = Some(std::time::Duration::from_millis(20));
        let began = std::time::Instant::now();
        let r = verify_parallel_at(4, &g, &paths, 100_000, Some(&Slow));
        let took = began.elapsed();
        assert!(!r.complete);
        assert!(r.files.len() < paths.len(), "the answer stopped at the budget");
        assert!(took < std::time::Duration::from_secs(3), "the walk waited for work the budget had bounded: {took:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_placeholder_is_named_and_never_opened() {
        unsafe extern "system" {
            fn SetFileAttributesW(path: *const u16, attributes: u32) -> i32;
        }
        use std::os::windows::ffi::OsStrExt;
        let d = TempDir::new();
        let p = d.file("cloud.txt", b"needle\n");
        let wide: Vec<u16> = d.path.join("cloud.txt").as_os_str().encode_wide().chain([0]).collect();
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), placeholder::FILE_ATTRIBUTE_OFFLINE) }, 0);

        let g = Grep::new("needle", GrepMode::Literal).unwrap();
        let r = verify_paths_with(&g, core::slice::from_ref(&p), 10, None);
        assert!(r.files.is_empty());
        assert_eq!(r.skipped.iter().map(|s| s.reason).collect::<Vec<_>>(), [placeholder::PLACEHOLDER_REASON]);
        assert!(open_regular(&p).is_none());
        assert_eq!(open_regular_with_limit(&p, 0).err(), Some(OpenError::Unopenable));
    }

    #[test]
    fn an_adapter_supplies_the_bytes() {
        struct One;
        impl AdapterReader for One {
            fn rendered(&self, path: &[u8]) -> Vec<Rendered> {
                vec![Rendered { path: path.to_vec(), bytes: b"rendered marker\n".to_vec() }]
            }
        }
        let d = TempDir::new();
        let p = d.file("a.bin", b"plain bytes\n");
        let g = Grep::new("rendered", GrepMode::Literal).unwrap();
        assert!(verify_paths_with(&g, core::slice::from_ref(&p), 10, None).files.is_empty());
        assert_eq!(verify_paths_with(&g, &[p], 10, Some(&One)).files.len(), 1);
    }

    #[test]
    fn no_segments_are_ever_built() {
        let d = TempDir::new();
        assert!(build_segment(&d.path, 1, &Docs::default(), 0..0).is_none());
        assert!(merge(&d.path, 2, &[]).is_none());
        let mut c = Content::open(d.path.join("content"));
        assert!(c.segs.is_empty());
        c.push(Segment { id: 1, ndocs: 0, live_docs: 0 });
        assert_eq!(c.docs(), 0);
    }

    #[test]
    fn multiline_matches_across_newlines_and_returns_full_span() {
        let g = Grep::new_with_options(r"alpha\s*\n\s*beta", GrepMode::Regex, true, false).unwrap();
        let hay = b"header\r\n  alpha  \r\n  beta tail\r\nfooter\n";
        let lines = g.lines_in(hay);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].0, 2);
        assert_eq!(lines[0].1, "  alpha  \n  beta tail");

        let opt_cr = Grep::new_with_options(r"alpha[ \t]*\r?\n[ \t]*beta", GrepMode::Regex, true, false).unwrap();
        assert_eq!(opt_cr.lines_in(hay), vec![(2, "  alpha  \n  beta tail".to_string())]);

        let star_nl = Grep::new_with_options(r"alpha.*\nbeta", GrepMode::Regex, true, false).unwrap();
        assert_eq!(star_nl.lines_in(b"alpha one\nbeta two\n"), vec![(1, "alpha one\nbeta two".to_string())]);
        assert!(star_nl.lines_in(b"alpha one\nmiddle\nbeta two\n").is_empty(), "without dot_all, .* must not cross the middle newline");
    }

    #[test]
    fn multiline_dotall_allows_dot_to_cross_newlines() {
        let hay = b"alpha one\nbeta two\n";
        let no_dot = Grep::new_with_options("alpha.*beta", GrepMode::Regex, true, false).unwrap();
        assert!(no_dot.lines_in(hay).is_empty(), "dot must not cross newline without dot_all");

        let with_dot = Grep::new_with_options("alpha.*beta", GrepMode::Regex, true, true).unwrap();
        assert!(with_dot.multiline, "dot_all implies multiline");
        let lines = with_dot.lines_in(hay);
        assert_eq!(lines, vec![(1, "alpha one\nbeta two".to_string())]);
    }

    #[test]
    fn fuzzy_mode_matches_single_edit_typo() {
        let g = Grep::new("autenticacao", GrepMode::Fuzzy).unwrap();
        let hits = g.lines_in(b"unrelated line\nflow de autenticaco ativo\n");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].0, 2);
    }

    #[test]
    fn jpath_mode_projects_json_and_ndjson_with_optional_needle() {
        let d = TempDir::new();
        let jp = d.file("cfg.json", br#"{"users":[{"role":"admin"},{"role":"guest"}]}"#);
        let g = Grep::new("$.users[*].role admin", GrepMode::JsonPath).unwrap();
        let res = verify_paths(&g, &[jp], 10);
        assert_eq!(res.files.len(), 1);
        assert!(res.files[0].lines[0].1.contains("admin"), "{:?}", res.files[0].lines);

        let jc = d.file("cfg.jsonc", b"{\n// comment\n\"role\": \"owner\",\n}");
        let gc = Grep::new("$.role owner", GrepMode::JsonPath).unwrap();
        let resc = verify_paths(&gc, &[jc], 10);
        assert_eq!(resc.files.len(), 1);

        let nd = d.file("events.jsonl", b"{\"level\":\"info\"}\n{\"level\":\"error\"}\n");
        let gn = Grep::new("$.level error", GrepMode::JsonPath).unwrap();
        let resn = verify_paths(&gn, &[nd], 10);
        assert_eq!(resn.files.len(), 1);
        assert_eq!(resn.files[0].lines[0].0, 2);
    }

    #[test]
    fn fact_mode_filters_files_and_optionally_greps_inner_content() {
        let d = TempDir::new();
        let p_json = d.file("a.json", br#"{"hello":"world"}"#);
        let p_txt = d.file("b.txt", b"hello world");

        let only_fact = Grep::new("ext:json", GrepMode::Fact).unwrap();
        let r1 = verify_paths(&only_fact, &[p_json.clone(), p_txt.clone()], 10);
        assert_eq!(r1.files.len(), 1);
        assert_eq!(r1.files[0].path, p_json);

        let fact_and_text = Grep::new("ext:json -- world", GrepMode::Fact).unwrap();
        let r2 = verify_paths(&fact_and_text, &[p_json.clone(), p_txt], 10);
        assert_eq!(r2.files.len(), 1);
        assert_eq!(r2.files[0].path, p_json);
    }

    #[test]
    fn scan_all_paths_reads_past_800_and_counts_oversized() {
        use crate::name_index::Index;
        use rgy_discovery::walk::{KIND_FILE, Listing, NONE, RawEnt};

        let mut names = Vec::new();
        let mut ents = Vec::new();
        for i in 0..1200u32 {
            let name = format!("f{i:04}.txt");
            let name_off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            ents.push(RawEnt { name_off, name_len: name.len() as u16, kind: KIND_FILE, size: 64, mtime: i, child: NONE });
        }
        for i in 0..3u32 {
            let name = format!("big{i}.pdf");
            let name_off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            ents.push(RawEnt { name_off, name_len: name.len() as u16, kind: KIND_FILE, size: MAX_FILE + 4096, mtime: 2000 + i, child: NONE });
        }
        let base = Index::build(vec![Listing { id: 0, names, ents }], 0, 0, &[]);
        let live = Live::with_root(base, b"/root");
        let q = Query::default(); // default q.limit == 50 (legacy scan_paths capped at 50 * 16 = 800)
        let capped = scan_all_paths(b"/root", &live, q.clone(), MAX_FILE);
        assert_eq!(capped.paths.len(), 1200, "must not cap at 800");
        assert_eq!(capped.oversized, 3, "must report >1 MiB files instead of dropping them");

        let unlimited = scan_all_paths(b"/root", &live, q, 0);
        assert_eq!(unlimited.paths.len(), 1203, "max_file_size=0 includes oversized files");
        assert_eq!(unlimited.oversized, 0);
    }

    #[test]
    fn verify_reports_oversized_and_allows_raising_cap() {
        let d = TempDir::new();
        let mut big = vec![b'a'; (MAX_FILE as usize) + 64];
        big.extend_from_slice(b"\nUNIQUE_BIG_NEEDLE\n");
        let p = d.file("large.txt", &big);

        let mut g = Grep::new("UNIQUE_BIG_NEEDLE", GrepMode::Literal).unwrap();
        g.budget = None;
        let r_default = verify_paths_with(&g, core::slice::from_ref(&p), 10, None);
        assert!(r_default.files.is_empty());
        assert_eq!(r_default.oversized, 1, "oversized file must be counted");

        g.max_file_size = 2 << 20;
        let r_raised = verify_paths_with(&g, core::slice::from_ref(&p), 10, None);
        assert_eq!(r_raised.files.len(), 1);
        assert_eq!(r_raised.oversized, 0);

        g.max_file_size = 0;
        let r_unbounded = verify_paths_with(&g, &[p], 10, None);
        assert_eq!(r_unbounded.files.len(), 1);
        assert_eq!(r_unbounded.oversized, 0);
    }

    #[test]
    fn long_line_centers_match_past_400_and_extracts_all_150_minified_matches() {
        // 1. Single match past byte 2000 must appear in the snippet.
        let mut far = vec![b'x'; 2000];
        far.extend_from_slice(b"DEEP_TOKEN_999");
        far.extend_from_slice(&vec![b'y'; 2000]);
        let g_far = Grep::new("DEEP_TOKEN_999", GrepMode::Literal).unwrap();
        let hits = g_far.lines_in(&far);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, 1);
        assert!(hits[0].1.contains("[col 2001]"), "got: {}", hits[0].1);
        assert!(hits[0].1.contains("DEEP_TOKEN_999"), "match text must be visible: {}", hits[0].1);

        // 2. Minified JSON with 150 matches on 1 line.
        let mut json = String::from("[");
        for i in 0..150usize {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&format!(r#"{{"id":{i:03},"pad":"{}","tag":"hit_{i:03}"}}"#, "p".repeat(160)));
        }
        json.push(']');

        let mut g = Grep::new("hit_", GrepMode::Literal).unwrap();
        g.max_per_file = 5;
        g.max_columns = 120;
        g.count_omitted = true;
        let mut scratch = rgx_core::searcher::Scratch::new();
        let mut offsets = Vec::new();
        let preview = collect_lines_with(&g, g.collect_mode, g.max_per_file, json.as_bytes(), None, &mut scratch, &mut offsets);
        assert_eq!(preview.lines.len(), 5);
        assert!(preview.truncated, "remaining matches past --max-count 5 must set truncated");
        assert!(preview.match_count >= 100, "exact match_count must count omitted snippets without allocating: {}", preview.match_count);
        for (_, text) in &preview.lines {
            assert!(text.contains("[col ") && text.contains("hit_"), "bad snippet: {text}");
        }

        g.max_per_file = usize::MAX;
        let all = collect_lines_with(&g, g.collect_mode, g.max_per_file, json.as_bytes(), None, &mut scratch, &mut offsets);
        assert!(!all.truncated);
        assert!(all.lines.len() >= 100, "expected many distinct snippets, got {}", all.lines.len());
        let joined = all.lines.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join("\n");
        for i in 0..150usize {
            let tok = format!("hit_{i:03}");
            assert!(joined.contains(&tok), "missing {tok} across snippets");
        }

        // 3. --count mode counts matching lines (1) without snippet expansion or allocation.
        g.collect_mode = CollectMode::CountOnly;
        let counted = collect_lines_with(&g, g.collect_mode, g.max_per_file, json.as_bytes(), None, &mut scratch, &mut offsets);
        assert!(counted.lines.is_empty(), "CountOnly must allocate zero lines");
        assert_eq!(counted.match_count, 1);
    }

    #[test]
    fn long_line_utf8_boundaries_never_panic_or_split_multibyte_chars() {
        let mut line = String::new();
        for _ in 0..200 {
            line.push_str("🦀日本語");
        }
        line.push_str("MATCH_HERE");
        for _ in 0..200 {
            line.push_str("éçñ🚀");
        }
        for cols in [10usize, 11, 12, 13, 25, 64, 200, 400] {
            let mut g = Grep::new("MATCH_HERE", GrepMode::Literal).unwrap();
            g.max_columns = cols;
            let hits = g.lines_in(line.as_bytes());
            assert_eq!(hits.len(), 1, "cols={cols}");
            assert!(hits[0].1.contains("MATCH_HERE"), "cols={cols}: {}", hits[0].1);
            assert!(!hits[0].1.contains('\u{FFFD}'), "split UTF-8 at cols={cols}: {}", hits[0].1);
        }
    }

    #[test]
    fn verify_limit_and_unread_candidates_match_sequential_and_parallel() {
        let d = TempDir::new();
        let paths: Vec<Vec<u8>> = (0..40).map(|i| d.file(&format!("u{i:02}.txt"), b"hit\nhit\nhit\n")).collect();
        for cap in [1usize, 7, 100] {
            let mut g = Grep::new("hit", GrepMode::Literal).unwrap();
            g.budget = None;
            g.max_per_file = 5;
            g.max_total_matches = Some(cap);

            let seq = verify_sequential(&g, &paths, cap, None);
            let par = verify_parallel_at(4, &g, &paths, cap, None);
            assert_eq!(seq.total_matches, par.total_matches, "cap={cap}");
            assert_eq!(seq.limit_reached, par.limit_reached, "cap={cap}");
            assert_eq!(seq.unread_candidates, par.unread_candidates, "cap={cap}");
            assert_eq!(seq.truncated_files, 0, "limit clip must not masquerade as max_per_file truncation (cap={cap})");
            assert_eq!(par.truncated_files, 0, "cap={cap}");
            assert_eq!(seq.files.len(), par.files.len(), "cap={cap}");
        }
    }

    #[test]
    fn scan_all_paths_has_no_200k_ceiling() {
        use crate::name_index::Index;
        use rgy_discovery::walk::{KIND_FILE, Listing, NONE, RawEnt};

        let n = MAX_CANDIDATES + 5;
        let mut names = Vec::with_capacity(n * 11);
        let mut ents = Vec::with_capacity(n);
        for i in 0..n {
            let name = format!("f{i}.txt");
            let name_off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            ents.push(RawEnt {
                name_off,
                name_len: name.len() as u16,
                kind: KIND_FILE,
                size: if i < 3 { MAX_FILE + 1 } else { 10 },
                mtime: 1_700_000_000,
                child: NONE,
            });
        }
        let live = Live::new(Index::build(vec![Listing { id: 0, names, ents }], 0, 1_700_000_000, b"/"));
        let scanned = scan_all_paths(b"/", &live, Query::default(), MAX_FILE);
        assert_eq!(scanned.paths.len(), n - 3, "must exceed MAX_CANDIDATES (200,000)");
        assert_eq!(scanned.oversized, 3);
    }

    #[test]
    fn count_only_and_count_omitted_are_exact_with_bounded_memory() {
        let d = TempDir::new();
        let body = "a\n".repeat(50_000);
        let p = d.file("many.txt", body.as_bytes());

        // CountOnly: zero lines allocated, exact count of 50,000.
        let mut g_count = Grep::new("a", GrepMode::Literal).unwrap();
        g_count.budget = None;
        g_count.max_per_file = usize::MAX;
        g_count.collect_mode = CollectMode::CountOnly;
        let rc = verify_paths_with(&g_count, core::slice::from_ref(&p), usize::MAX, None);
        assert_eq!(rc.files.len(), 1);
        assert!(rc.files[0].lines.is_empty(), "CountOnly must allocate zero strings");
        assert_eq!(rc.files[0].match_count, 50_000);
        assert_eq!(rc.total_matches, 50_000);

        // Full + count_omitted + max_per_file = 5: only 5 Strings allocated, exact 49,995 omitted.
        let mut g_list = Grep::new("a", GrepMode::Literal).unwrap();
        g_list.budget = None;
        g_list.max_per_file = 5;
        g_list.count_omitted = true;
        let rl = verify_paths_with(&g_list, &[p], 10, None);
        assert_eq!(rl.files.len(), 1);
        assert_eq!(rl.files[0].lines.len(), 5, "must retain only max_per_file strings");
        assert_eq!(rl.files[0].match_count, 50_000);
        assert!(rl.files[0].truncated);
        assert_eq!(rl.omitted_in_listed, 49_995);
    }
}
