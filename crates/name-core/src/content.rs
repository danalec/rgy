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

/// The largest file the content path will confirm. Four times this is the
/// cap on bytes read, the same pair the adapter reader uses.
pub const MAX_FILE: u64 = 1 << 20;

/// Why a candidate was left out of the answer.
pub const SKIP_UNOPENABLE: &str = "it could not be opened; it is locked, unreadable, or gone";
pub const SKIP_NOT_A_FILE: &str = "it is not a regular file; it is a folder, a pipe, or a device";
pub const SKIP_READ_FAILED: &str = "the read failed; the file could not be read to the end";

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

/// Format one matched single-line byte slice with the legacy 400-byte preview cap.
#[inline]
fn format_single_line(bytes: &[u8]) -> String {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    String::from_utf8_lossy(&trimmed[..trimmed.len().min(400)]).trim_end().to_string()
}

fn is_ndjson_path(path: &[u8]) -> bool {
    let p = path.trim_ascii_end();
    p.len() >= 6 && p[p.len() - 6..].eq_ignore_ascii_case(b".jsonl") || p.len() >= 7 && p[p.len() - 7..].eq_ignore_ascii_case(b".ndjson")
}

/// Push one matched line, or one snippet per stretch of matches when the line is wider than
/// `max_columns`: its head would hide the match, and one hit would hide the others.
fn push_line(g: &Grep, line_no: usize, bytes: &[u8], out: &mut Vec<(usize, String)>) {
    let Some(width) = g.max_columns else {
        out.push((line_no, format_single_line(bytes)));
        return;
    };
    let line = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.len() <= width {
        out.push((line_no, String::from_utf8_lossy(line).trim_end().to_string()));
        return;
    }
    let inside_char = |i: usize| line.get(i).is_some_and(|b| b & 0xC0 == 0x80);
    let (mut at, mut covered) = (0usize, 0usize);
    while out.len() < g.max_per_file
        && let Some(m) = g.re.search(line, at)
    {
        at = m.end.max(m.start + 1);
        if m.end <= covered && covered > 0 {
            continue;
        }
        let mut start = m.start.saturating_sub(width.saturating_sub(m.end - m.start) / 2);
        let mut end = (start + width).min(line.len());
        // A match can start inside a character, and bytes need not be UTF-8: never cross the match.
        while start < m.start && inside_char(start) {
            start += 1;
        }
        while end > m.end && inside_char(end) {
            end -= 1;
        }
        covered = end;
        let head = if start > 0 { "…" } else { "" };
        let tail = if end < line.len() { "…" } else { "" };
        out.push((line_no, format!("[col {}] {head}{}{tail}", m.start + 1, String::from_utf8_lossy(&line[start..end]))));
    }
}

struct LineCollectSink<'a> {
    g: &'a Grep,
    out: &'a mut Vec<(usize, String)>,
}

impl rgx_core::searcher::Sink for LineCollectSink<'_> {
    type Error = core::convert::Infallible;

    fn matched(&mut self, mat: &rgx_core::searcher::SinkMatch<'_>) -> Result<bool, Self::Error> {
        let line_no = mat.line_number.unwrap_or(1) as usize;
        push_line(self.g, line_no, mat.bytes, self.out);
        Ok(self.out.len() < self.g.max_per_file)
    }

    fn context(&mut self, _ctx: &rgx_core::searcher::SinkContext<'_>) -> Result<bool, Self::Error> {
        Ok(true)
    }

    fn finish(&mut self, _fin: &rgx_core::searcher::SinkFinish<'_>) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// Extract up to `max_per_file` matching lines.
/// Single-line queries route through `rgx_core::searcher::Searcher` (`BinaryDetection::Quit(0)`,
/// `line_numbers: true`) with caller-owned reusable `Scratch` + candidate `offsets` (plus
/// `ndjson_prefilter_each` for case-sensitive literal `.jsonl`/`.ndjson` scans).
fn collect_lines_with(
    g: &Grep,
    buf: &[u8],
    path: Option<&[u8]>,
    scratch: &mut rgx_core::searcher::Scratch,
    offsets: &mut Vec<usize>,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    if g.max_per_file == 0 || buf.is_empty() {
        return out;
    }
    if let Some((ref matcher, ci)) = g.fuzzy {
        return collect_fuzzy_lines(buf, matcher, ci, g.max_per_file);
    }
    if let Some(ref proj) = g.json_proj {
        return collect_json_path_lines(buf, path, proj, g.json_needle.as_deref(), g.json_ci, g.max_per_file);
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
                push_line(g, line_no, line, &mut out);
                out.len() < g.max_per_file
            });
            return out;
        }
        let cfg = rgx_core::searcher::Config {
            binary: rgx_core::searcher::BinaryDetection::Quit(0),
            line_numbers: true,
            quit_after: Some(g.max_per_file as u64),
            ..rgx_core::searcher::Config::default()
        };
        let searcher = rgx_core::searcher::Searcher::with_candidates(g.re.as_ref(), g.re.as_ref(), cfg);
        let mut sink = LineCollectSink { g, out: &mut out };
        let _ = searcher.search_slice_with_scratch(buf, &mut sink, scratch, offsets);
        return out;
    }

    let mut last_line_start = usize::MAX;
    let mut counted_at = 0usize;
    let mut counted_lines = 1usize;
    let mut at = 0usize;
    while let Some(m) = g.re.search(buf, at) {
        let (start, end) = (m.start, m.end);
        if start > counted_at {
            counted_lines += rgx_core::memchr::memchr_iter(b'\n', &buf[counted_at..start]).count();
            counted_at = start;
        }
        let line_no = counted_lines;
        let ls = rgx_core::memchr::memrchr(b'\n', &buf[..start]).map_or(0, |p| p + 1);
        if ls == last_line_start {
            at = if end > start { end } else { start + 1 };
            continue;
        }
        last_line_start = ls;
        at = if end > start { end } else { start + 1 };
        let last_byte = if end > start { end - 1 } else { start };
        let le = rgx_core::memchr::memchr(b'\n', &buf[last_byte..]).map_or(buf.len(), |p| last_byte + p);
        let text = String::from_utf8_lossy(&buf[ls..le.min(ls + 4000)]).replace("\r\n", "\n").trim_end().to_string();
        out.push((line_no, text));
        if out.len() >= g.max_per_file {
            break;
        }
    }
    out
}

fn collect_lines(g: &Grep, buf: &[u8]) -> Vec<(usize, String)> {
    let mut scratch = rgx_core::searcher::Scratch::new();
    let mut offsets = Vec::new();
    collect_lines_with(g, buf, None, &mut scratch, &mut offsets)
}

fn collect_fuzzy_lines(buf: &[u8], matcher: &rgx_core::fuzzy::FuzzyMatcher, case_insensitive: bool, max_per_file: usize) -> Vec<(usize, String)> {
    if buf[..buf.len().min(65_536)].contains(&0) {
        return Vec::new();
    }
    let mut out = Vec::new();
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
            out.push((idx + 1, format_single_line(trimmed)));
            if out.len() >= max_per_file {
                break;
            }
        }
    }
    out
}

fn contains_needle(hay: &[u8], needle: &[u8], ci: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    if ci {
        hay.windows(needle.len()).any(|w| w.iter().zip(needle.iter()).all(|(a, b)| a.to_ascii_lowercase() == *b))
    } else {
        rgx_core::memchr::memmem::find(hay, needle).is_some()
    }
}

fn collect_json_path_lines(
    buf: &[u8],
    path: Option<&[u8]>,
    proj: &rgx_core::json_venturi::JsonProjection,
    needle: Option<&[u8]>,
    needle_ci: bool,
    max_per_file: usize,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let (is_ndjson, is_jsonc) = match path {
        Some(p) => {
            let s = String::from_utf8_lossy(p);
            let pp = Path::new(s.as_ref());
            if !rgx_core::json_venturi::is_json_or_ndjson_path(pp) && !rgx_core::json_venturi::is_jsonc_path(pp) {
                return out;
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
        out.push((line_no.max(1), format_single_line(projected)));
        out.len() < max_per_file
    };
    if is_jsonc {
        let _ = proj.project_jsonc_bytes_each(buf, &mut on_line);
    } else {
        let _ = proj.project_bytes_each(buf, is_ndjson, &mut on_line);
    }
    out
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
fn path_of(bytes: &[u8]) -> Option<PathBuf> {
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
    if placeholder::is_placeholder_path(path) {
        return None;
    }
    open_regular_unchecked_sized(path)
}

fn open_regular_unchecked_sized(path: &[u8]) -> Option<(std::fs::File, usize)> {
    let p = path_of(path)?;
    // Stat BEFORE File::open so a Unix FIFO / named pipe is rejected without
    // blocking the worker thread indefinitely in open(O_RDONLY).
    let meta = std::fs::metadata(&p).ok()?;
    if !meta.is_file() {
        return None;
    }
    let f = std::fs::File::open(p).ok()?;
    let fmeta = f.metadata().ok()?;
    if !fmeta.is_file() {
        return None;
    }
    let hint = usize::try_from(fmeta.len().min(MAX_FILE * 4)).unwrap_or(usize::MAX);
    Some((f, hint))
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
    /// Show a line wider than this as snippets around its matches (None = its first 400 bytes).
    pub max_columns: Option<usize>,
    /// Leave out files over this many bytes.
    pub max_file: u64,
    /// Stop reading candidates after this long (None = read them all).
    pub budget: Option<std::time::Duration>,
    re: Box<ByteRegex>,
    fuzzy: Option<(rgx_core::fuzzy::FuzzyMatcher, bool)>,
    json_proj: Option<rgx_core::json_venturi::JsonProjection>,
    json_needle: Option<Vec<u8>>,
    json_ci: bool,
    fact_filter: Option<rgx_core::filter::Filter>,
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
        let mut fact_filter = None;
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
                fact_filter = Some(filter);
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
            max_columns: None,
            max_file: MAX_FILE,
            budget: Some(std::time::Duration::from_millis(250)),
            re,
            fuzzy,
            json_proj,
            json_needle,
            json_ci,
            fact_filter,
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
    /// False if the time budget ran out before every candidate was read.
    pub complete: bool,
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
}

/// The bytes an adapter rendered for one path.
pub struct Rendered {
    pub path: Vec<u8>,
    pub bytes: Vec<u8>,
}

/// The adapter seam: a file an adapter claims is read through it, so a
/// PDF's words and an archive member's content are searched like any other
/// file's bytes. An empty vector means no adapter claims the file.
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
    /// The candidate was not read, and why.
    Skip(&'static str),
    /// The bytes were read, and nothing matched.
    NoMatch,
}

/// Read one candidate the way the walk always has: an adapter's rendering
/// if one claims the path, otherwise the bytes on disk, capped at
/// `MAX_FILE * 4`.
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
    if placeholder::is_placeholder_path(path) {
        return Verdict::Skip(placeholder::PLACEHOLDER_REASON);
    }
    if let Some(ref filter) = g.fact_filter {
        let path_str = String::from_utf8_lossy(path);
        let fmt = rgx_core::filter::ext_of(&path_str).unwrap_or("unknown");
        let mut fields = rgx_core::filter::file_facts(&path_str, fmt);
        if let Some(a) = adapter {
            for (k, v) in a.facts(path) {
                fields.push(rgx_core::filter::Field::new(&k, &v));
            }
        }
        if !filter.matches(&fields) {
            return Verdict::NoMatch;
        }
        if !g.fact_has_inner {
            let summary = fields.iter().take(6).map(|f| format!("{}={}", f.name, f.value)).collect::<Vec<_>>().join(" · ");
            return Verdict::Match(FileMatches { path: path.to_vec(), lines: alloc::vec![(1, summary)] });
        }
    }
    // `jpath:` operates directly on raw JSON/JSONC/NDJSON bytes (bypassing adapters).
    if let Some(a) = adapter
        && g.json_proj.is_none()
    {
        let mut lines = Vec::new();
        let handled = a.for_each_rendered(path, &mut |unit| {
            for hit in collect_lines_with(g, &unit.bytes, Some(path), scratch, offsets) {
                lines.push(hit);
                if lines.len() >= g.max_per_file {
                    return false;
                }
            }
            lines.len() < g.max_per_file
        });
        if handled {
            return if lines.is_empty() { Verdict::NoMatch } else { Verdict::Match(FileMatches { path: path.to_vec(), lines }) };
        }
    }
    let Some((file, hint)) = open_regular_unchecked_sized(path) else {
        return Verdict::Skip(SKIP_UNOPENABLE);
    };
    use std::io::Read;
    buf.clear();
    buf.reserve(hint);
    if file.take(g.max_file.max(MAX_FILE * 4)).read_to_end(buf).is_err() {
        return Verdict::Skip(SKIP_READ_FAILED);
    }
    let lines = collect_lines_with(g, buf, Some(path), scratch, offsets);
    if lines.is_empty() { Verdict::NoMatch } else { Verdict::Match(FileMatches { path: path.to_vec(), lines }) }
}

/// Take one candidate's verdict into the answer.
///
/// `false` when the answer is full, so the walk stops exactly where the
/// one-thread loop's `r.files.len() >= limit` check stopped it.
fn record(r: &mut GrepResult, path: &[u8], v: Verdict, limit: usize) -> bool {
    match v {
        Verdict::Match(f) => {
            r.read += 1;
            r.files.push(f);
            r.files.len() < limit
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
    for p in paths {
        if r.files.len() >= limit {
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
        if !record(&mut r, path, v, limit) {
            break;
        }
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
    // Enough chunks for every worker to be handed one and steal another,
    // and few enough that a scan whose answer is in the first files does
    // not read far past them.
    let round = width.saturating_mul(CHUNKS_PER_WORKER).saturating_mul(CHUNK).min(n.max(1));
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
                if !record(&mut r, paths[start + k].as_ref(), v, limit) {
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
/// [`rgy_par::workers`] reports (`RGY_NUM_THREADS`, or what the caller
/// set). The answer is folded back in candidate order, so it is the same
/// answer the one-thread walk gives: the same files, in the same order.
/// A width of one, or a list too short to be worth a hand-off, runs the
/// one-thread walk itself.
pub fn verify_paths_with(g: &Grep, paths: &[impl AsRef<[u8]> + Sync], limit: usize, adapter: Option<&dyn AdapterReader>) -> GrepResult {
    if limit == 0 {
        return GrepResult { candidates: paths.len(), complete: true, ..Default::default() };
    }
    let width = rgy_par::workers();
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

/// The candidate files a content query might match, newest first.
///
/// This is a name search with the filters still applied: `grep:` on its own
/// names every file, and `grep:foo ext:pdf` names only PDFs. The limit is
/// expanded because most candidates will not carry a match.
pub fn scan_paths(root: &[u8], live: &Live, q: Query) -> Vec<Vec<u8>> {
    scan_paths_up_to(root, live, q, MAX_FILE)
}

/// [`scan_paths`] with the file size cap named by the caller.
pub fn scan_paths_up_to(root: &[u8], live: &Live, mut q: Query, max_file: u64) -> Vec<Vec<u8>> {
    q.kind = Some(rgy_discovery::walk::KIND_FILE);
    if q.limit != usize::MAX {
        q.limit = q.limit.max(1).saturating_mul(CANDIDATES_PER_FILE).min(MAX_CANDIDATES);
    }
    q.size = (q.size.0, q.size.1.min(max_file));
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

/// `q` with its hit limit lifted, so [`scan_paths`] names every candidate.
pub fn exhaustive(q: &Query) -> Query {
    Query { limit: usize::MAX, ..q.clone() }
}

/// How many files `q` selects that are over `max_file` bytes.
pub fn oversize_count(live: &Live, q: &Query, max_file: u64) -> usize {
    let mut q = q.clone_for_scan();
    q.kind = Some(rgy_discovery::walk::KIND_FILE);
    q.limit = usize::MAX;
    q.size = (q.size.0.max(max_file.saturating_add(1)), q.size.1);
    if q.size.0 > q.size.1 {
        return 0;
    }
    Searcher { live }.search(&q).len()
}

/// Grep `g` over the files `q` selects under `root`.
pub fn answer(g: &Grep, q: &Query, root: &[u8], live: &Live, home: &[u8], index: Option<&Content>, limit: usize) -> GrepResult {
    answer_with(g, q, Scope { root, live, home, index, adapter: None }, limit)
}

/// [`answer`] with the full scope, including an adapter reader.
pub fn answer_with(g: &Grep, q: &Query, scope: Scope<'_>, limit: usize) -> GrepResult {
    let _ = scope.index; // no persisted index: the direct path is the answer
    let paths = scan_paths_up_to(scope.root, scope.live, q.clone_for_scan(), g.max_file);
    let mut r = verify_paths_with(g, &paths, limit, scope.adapter);
    if !r.complete {
        r.error = Some("the content search ran out of its time budget".to_string());
    }
    r
}

/// The plan the daemon asks for: which paths the index can vouch for, and
/// which must be read directly. With no index, nothing is covered and every
/// candidate is read — the union is still the exact answer.
pub fn plan(g: &Grep, q: &Query, root: &[u8], live: &Live, _home: &[u8], _index: Option<&Content>) -> (HashSet<Vec<u8>>, Vec<Vec<u8>>, GrepResult) {
    let _ = g;
    let bare = scan_paths(root, live, q.clone_for_scan());
    let r = GrepResult { candidates: bare.len(), complete: true, ..Default::default() };
    (HashSet::new(), bare, r)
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

    #[test]
    fn an_exhaustive_scan_has_no_candidate_ceiling() {
        use rgy_discovery::walk::{Listing, NONE, RawEnt};
        let n = MAX_CANDIDATES + 5;
        let (mut names, mut ents) = (Vec::new(), Vec::new());
        for i in 0..n {
            let name = format!("f{i}.txt");
            let size = if i < 3 { MAX_FILE + 1 } else { 10 };
            ents.push(RawEnt {
                name_off: names.len() as u32,
                name_len: name.len() as u16,
                kind: rgy_discovery::walk::KIND_FILE,
                size,
                mtime: 1_700_000_000,
                child: NONE,
            });
            names.extend_from_slice(name.as_bytes());
        }
        let live = Live::new(crate::name_index::Index::build(vec![Listing { id: 0, names, ents }], 0, 1_700_000_000, b"/"));
        let q = Query::default();
        assert_eq!(scan_paths(b"/", &live, exhaustive(&q)).len(), n - 3);
        assert_eq!(oversize_count(&live, &q, MAX_FILE), 3);
    }

    #[test]
    fn a_snippet_of_bytes_that_are_not_utf8_does_not_panic() {
        let lines: [Vec<u8>; 4] = [
            vec![0x80; 300],
            "€x".repeat(200).into_bytes(),
            [vec![0x80; 150], b"x".to_vec(), vec![0xBF; 150]].concat(),
            "é".repeat(300).into_bytes(),
        ];
        for pat in [".", "^", "x", "a*", "x*$"] {
            for width in [1, 2, 3, 7, 200] {
                let mut g = Grep::new(pat, GrepMode::Regex).unwrap();
                g.max_columns = Some(width);
                for line in &lines {
                    for (_, text) in g.lines_in(line) {
                        assert!(text.starts_with("[col ") || line.len() <= width, "{text}");
                    }
                }
            }
        }
    }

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
}
