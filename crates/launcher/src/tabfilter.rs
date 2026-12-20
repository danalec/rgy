// SPDX-License-Identifier: Apache-2.0

//! Portable `.tabfilter` tab presets: serialization, parsing, and duplicate detection.
//!
//! A `.tabfilter` file carries one [`Tab`] configuration (label, engine filters,
//! language preference, sort order, search mode, pin state, and accent color) in
//! plain UTF-8 key/value TSV matching the house format of `settings.tsv` and
//! `rgy-export.tsv`.
//!
//! This module lives in `#![no_std]` (`alloc`) so the GUI (Windows and X11),
//! the TUI (`search-ui`), and the CLI (`rgxy`) share one parser, one validator,
//! and one duplicate-detection rule with zero drift.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::lang_pref::LangOrder;
use crate::layer::SearchMode;
use crate::order::Sort;
use crate::query::one_line;
use crate::tabs::{Tab, Tabs};
use crate::text::Lang;
use crate::theme::Rgb;

/// File extension (without leading dot) for single-tab portable filter presets.
pub const TABFILTER_EXT: &str = "tabfilter";

/// File extension (without leading dot) for multi-tab preset packs and profiles.
pub const TABPACK_EXT: &str = "tabpack";

/// First line of a v1 `.tabfilter` file.
pub const HEADER: &str = "# rgy tabfilter v1";

/// First line of a v2 multi-tab `.tabfilter` or `.tabpack` file.
pub const HEADER_V2: &str = "# rgy tabfilter v2";

/// Section delimiter beginning each tab inside a v2 multi-tab `.tabfilter` / `.tabpack`.
pub const TAB_MARKER: &str = "@@tab";

/// Custom URI scheme prefix for clickable/pasteable tab preset links.
pub const RGXY_URI_PREFIX: &str = "rgxy://";

/// Second descriptive comment line written by [`render`].
const HEADER_NOTE: &str = "# portable rgxy tab preset; open with rgxy to import";

/// Second descriptive comment line written by [`render_pack`].
const HEADER_V2_NOTE: &str = "# portable rgxy multi-tab preset pack; open with rgxy to import";

/// Hard upper bound on `.tabfilter` / `.tabpack` file size (256 KiB) to guard
/// against accidentally opening huge or binary files via OS file association.
pub const MAX_FILE_BYTES: usize = 256 * 1024;

/// Optional descriptive metadata carried by `.tabfilter` / `.tabpack` files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabMeta {
    /// Human-readable description of what the preset searches for.
    pub description: String,
    /// Optional author or source attribution.
    pub author: String,
    /// Searchable keyword tags.
    pub tags: Vec<String>,
}

impl TabMeta {
    /// Whether all metadata fields are empty.
    pub fn is_empty(&self) -> bool {
        self.description.trim().is_empty() && self.author.trim().is_empty() && self.tags.is_empty()
    }

    /// Format `tags` as canonical comma-separated string.
    pub fn tags_csv(&self) -> String {
        let mut out = String::new();
        for (i, tag) in self.tags.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            out.push_str(tag);
        }
        out
    }

    /// Parse comma/whitespace-separated tag tokens into a normalized unique list.
    pub fn parse_tags_csv(raw: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for part in raw.split(',') {
            let cleaned = sanitize_field(part);
            if !cleaned.is_empty() && !out.iter().any(|t| t.eq_ignore_ascii_case(&cleaned)) {
                out.push(cleaned);
            }
        }
        out
    }

    /// Whether a library entry with `(label, filters, self)` matches `needle`
    /// (case-insensitive substring match over label, filters, description, author, and tags).
    pub fn matches_query(&self, label: &str, filters: &str, needle: &str) -> bool {
        let q = needle.trim().to_lowercase();
        if q.is_empty() {
            return true;
        }
        label.to_lowercase().contains(&q)
            || filters.to_lowercase().contains(&q)
            || self.description.to_lowercase().contains(&q)
            || self.author.to_lowercase().contains(&q)
            || self.tags.iter().any(|t| t.to_lowercase().contains(&q))
    }
}

/// One parsed tab entry inside a `.tabfilter` or `.tabpack`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTabEntry {
    /// The parsed tab preset ready to be inserted or compared against existing tabs.
    pub tab: Tab,
    /// Optional descriptive metadata (`description`, `author`, `tags`).
    pub meta: TabMeta,
    /// Non-blocking warnings (e.g. unrecognized keys from a newer version).
    pub warnings: Vec<String>,
}

/// A successfully parsed single-tab `.tabfilter` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTabFilter {
    /// The parsed tab preset ready to be inserted or compared against existing tabs.
    pub tab: Tab,
    /// Optional descriptive metadata (`description`, `author`, `tags`).
    pub meta: TabMeta,
    /// Non-blocking warnings (e.g. unrecognized keys from a newer version).
    pub warnings: Vec<String>,
}

impl ParsedTabFilter {
    /// Convert into a [`ParsedTabEntry`].
    pub fn into_entry(self) -> ParsedTabEntry {
        ParsedTabEntry {
            tab: self.tab,
            meta: self.meta,
            warnings: self.warnings,
        }
    }
}

/// A parsed single-tab or multi-tab `.tabfilter` / `.tabpack` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTabPack {
    /// All parsed tab entries in file order (guaranteed non-empty on `Ok`).
    pub tabs: Vec<ParsedTabEntry>,
    /// Optional profile name (`profile\t<name>` header key in v2 packs).
    pub profile_name: Option<String>,
    /// Pack-level non-blocking warnings.
    pub warnings: Vec<String>,
}

/// Decoded payload from the OS clipboard (`rgxy://` URI or TSV `.tabfilter`/`.tabpack`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardTabPayload {
    /// Single tab encoded as an `rgxy://tabfilter?...` URI.
    Uri(ParsedTabEntry),
    /// Single or multi-tab TSV preset/pack document.
    Pack(ParsedTabPack),
}

/// Known standard user directories used to keep `in:` / `dir:` filters portable across machines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownDirs {
    /// User home directory (`$HOME`).
    pub home: Option<String>,
    /// Documents directory (`$DOCUMENTS`).
    pub documents: Option<String>,
    /// Downloads directory (`$DOWNLOADS`).
    pub downloads: Option<String>,
    /// Desktop directory (`$DESKTOP`).
    pub desktop: Option<String>,
}

/// Result of expanding portable `$HOME`/`$DOCUMENTS`/`$DOWNLOADS`/`$DESKTOP` variables in filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExpandedFilters {
    /// Filter text with known portable variables expanded to local paths.
    pub filters: String,
    /// Concrete local directory paths extracted from `in:` / `-in:` / `dir:` / `-dir:` tokens.
    pub dirs: Vec<String>,
    /// Variable names (e.g. `"$DOCUMENTS"`) that could not be expanded on this machine.
    pub unresolved_vars: Vec<String>,
}

/// How an incoming `.tabfilter` collides with an existing tab in the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateKind {
    /// Same label (case-insensitive) AND same effective filter/mode/sort/lang configuration.
    Exact,
    /// Same effective filter/mode/sort/lang configuration, under a different label.
    SameFilters,
    /// Same label (case-insensitive), with different filters or options.
    SameLabel,
}

/// Details of an existing tab that collides with an incoming `.tabfilter`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateMatch {
    /// Zero-based index in [`Tabs`].
    pub index: usize,
    /// Collision category.
    pub kind: DuplicateKind,
    /// Current label of the existing tab.
    pub existing_label: String,
}

fn split_ext(path: &str) -> Option<&str> {
    let trimmed = path.trim().trim_matches('"');
    let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then_some(ext)
}

/// Whether `path` ends with `.tabfilter` (ASCII case-insensitive).
pub fn has_tabfilter_ext(path: &str) -> bool {
    split_ext(path).is_some_and(|ext| ext.eq_ignore_ascii_case(TABFILTER_EXT))
}

/// Whether `path` ends with `.tabpack` (ASCII case-insensitive).
pub fn has_tabpack_ext(path: &str) -> bool {
    split_ext(path).is_some_and(|ext| ext.eq_ignore_ascii_case(TABPACK_EXT))
}

/// Whether `path` ends with `.tabfilter` or `.tabpack` (ASCII case-insensitive).
pub fn has_tabfilter_or_pack_ext(path: &str) -> bool {
    split_ext(path).is_some_and(|ext| {
        ext.eq_ignore_ascii_case(TABFILTER_EXT) || ext.eq_ignore_ascii_case(TABPACK_EXT)
    })
}

/// Whether `raw` begins with the `rgxy://` custom URI scheme (ASCII case-insensitive).
pub fn is_rgxy_uri(raw: &str) -> bool {
    let trimmed = raw.trim().trim_matches('"');
    trimmed
        .get(..RGXY_URI_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(RGXY_URI_PREFIX))
}

/// Convert a tab label into a safe lowercase ASCII filename slug (without extension).
pub fn slugify_tab_name(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        String::from("tab")
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Sanitize a single-line TSV field value: strip control characters and tabs/newlines.
fn sanitize_field(raw: &str) -> String {
    one_line("", raw).trim().to_string()
}

/// Write canonical key/value fields for one tab entry into `out`.
fn render_entry_fields(out: &mut String, tab: &Tab, meta: &TabMeta) {
    let label = sanitize_field(&tab.label);
    let filters = sanitize_field(&tab.filters);
    out.push_str("label\t");
    out.push_str(&label);
    out.push('\n');
    out.push_str("filters\t");
    out.push_str(&filters);
    out.push('\n');

    if !tab.lang_order.is_auto() {
        out.push_str("langs\t");
        out.push_str(&tab.lang_order.format_csv());
        out.push('\n');
    }
    if let Some(sort) = tab.sort {
        out.push_str("sort\t");
        out.push_str(sort.name());
        out.push('\n');
    }
    if let Some(mode) = effective_mode(tab.mode) {
        out.push_str("mode\t");
        out.push_str(mode.name());
        out.push('\n');
    }
    if tab.pinned {
        out.push_str("pinned\ton\n");
    }
    if let Some(rgb) = tab.accent {
        out.push_str("accent\t");
        out.push_str(&rgb.hex());
        out.push('\n');
    }
    let desc = sanitize_field(&meta.description);
    if !desc.is_empty() {
        out.push_str("description\t");
        out.push_str(&desc);
        out.push('\n');
    }
    let author = sanitize_field(&meta.author);
    if !author.is_empty() {
        out.push_str("author\t");
        out.push_str(&author);
        out.push('\n');
    }
    if !meta.tags.is_empty() {
        let mut clean_tags: Vec<String> = Vec::new();
        for t in &meta.tags {
            let s = sanitize_field(t);
            if !s.is_empty() && !clean_tags.iter().any(|x| x.eq_ignore_ascii_case(&s)) {
                clean_tags.push(s);
            }
        }
        if !clean_tags.is_empty() {
            out.push_str("tags\t");
            out.push_str(&clean_tags.join(", "));
            out.push('\n');
        }
    }
}

/// Render `tab` into the canonical UTF-8 `.tabfilter` v1 text format.
pub fn render(tab: &Tab) -> String {
    render_with_meta(tab, &TabMeta::default())
}

/// Render `tab` and optional descriptive [`TabMeta`] into UTF-8 `.tabfilter` v1 format.
pub fn render_with_meta(tab: &Tab, meta: &TabMeta) -> String {
    let mut out = String::new();
    out.push_str(HEADER);
    out.push('\n');
    out.push_str(HEADER_NOTE);
    out.push('\n');
    render_entry_fields(&mut out, tab, meta);
    out
}

/// Render multiple tabs with optional metadata and optional profile name into v2 `.tabfilter`/`.tabpack`.
pub fn render_pack(entries: &[ParsedTabEntry], profile_name: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str(HEADER_V2);
    out.push('\n');
    out.push_str(HEADER_V2_NOTE);
    out.push('\n');
    if let Some(name) = profile_name.map(sanitize_field).filter(|s| !s.is_empty()) {
        out.push_str("profile\t");
        out.push_str(&name);
        out.push('\n');
    }
    for entry in entries {
        out.push_str(TAB_MARKER);
        out.push('\n');
        render_entry_fields(&mut out, &entry.tab, &entry.meta);
    }
    out
}

/// Convenience wrapper to render plain `&[Tab]` values as a v2 pack without extra metadata.
pub fn render_tabs_pack(tabs: &[Tab], profile_name: Option<&str>) -> String {
    let entries: Vec<ParsedTabEntry> = tabs
        .iter()
        .map(|tab| ParsedTabEntry {
            tab: tab.clone(),
            meta: TabMeta::default(),
            warnings: Vec::new(),
        })
        .collect();
    render_pack(&entries, profile_name)
}

#[derive(Default)]
struct EntryBuilder {
    tab: Tab,
    meta: TabMeta,
    warnings: Vec<String>,
    saw_known_key: bool,
}

impl EntryBuilder {
    fn apply_kv(&mut self, key: &str, val: &str) {
        match key {
            "label" => {
                self.tab.label = sanitize_field(val);
                self.saw_known_key = true;
            }
            "filters" => {
                self.tab.filters = sanitize_field(val);
                self.saw_known_key = true;
            }
            "langs" => {
                self.tab.lang_order = LangOrder::parse(val);
                self.saw_known_key = true;
            }
            "sort" => {
                if val.is_empty()
                    || val.eq_ignore_ascii_case("inherit")
                    || val.eq_ignore_ascii_case("global")
                    || val.eq_ignore_ascii_case("none")
                {
                    self.tab.sort = None;
                } else if let Some(sort) = Sort::named(val) {
                    self.tab.sort = Some(sort);
                } else {
                    self.warnings.push(format!("unknown sort value '{val}'"));
                }
                self.saw_known_key = true;
            }
            "mode" => {
                if val.is_empty() || val.eq_ignore_ascii_case("names") {
                    self.tab.mode = None;
                } else if let Some(mode) = SearchMode::named(val) {
                    self.tab.mode = effective_mode(Some(mode));
                } else {
                    self.warnings.push(format!("unknown mode value '{val}'"));
                }
                self.saw_known_key = true;
            }
            "pinned" => {
                match val.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => self.tab.pinned = true,
                    "off" | "false" | "0" | "no" => self.tab.pinned = false,
                    _ => self.warnings.push(format!("unknown pinned value '{val}'")),
                }
                self.saw_known_key = true;
            }
            "accent" => {
                if val.is_empty()
                    || val.eq_ignore_ascii_case("none")
                    || val.eq_ignore_ascii_case("auto")
                {
                    self.tab.accent = None;
                } else if let Some(rgb) = Rgb::parse(val) {
                    self.tab.accent = Some(rgb);
                } else {
                    self.warnings.push(format!("invalid accent color '{val}'"));
                }
                self.saw_known_key = true;
            }
            "description" | "desc" => {
                self.meta.description = sanitize_field(val);
                self.saw_known_key = true;
            }
            "author" => {
                self.meta.author = sanitize_field(val);
                self.saw_known_key = true;
            }
            "tags" => {
                self.meta.tags = TabMeta::parse_tags_csv(val);
                self.saw_known_key = true;
            }
            other => {
                self.warnings.push(format!("unknown key '{other}'"));
            }
        }
    }

    fn finish(self) -> Result<ParsedTabEntry, String> {
        if !self.saw_known_key {
            return Err(String::from("tabfilter contains no tab fields"));
        }
        if self.tab.label.is_empty() && !has_meaningful_config(&self.tab) {
            return Err(String::from(
                "tabfilter has neither a label nor any filters",
            ));
        }
        Ok(ParsedTabEntry {
            tab: self.tab,
            meta: self.meta,
            warnings: self.warnings,
        })
    }
}

/// Parse either a v1 single-tab `.tabfilter` or a v2 multi-tab `.tabfilter`/`.tabpack`.
pub fn parse_many(text: &str) -> Result<ParsedTabPack, String> {
    if text.len() > MAX_FILE_BYTES {
        return Err(format!(
            "tabfilter exceeds {} KiB limit",
            MAX_FILE_BYTES / 1024
        ));
    }
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let Some(first_raw) = stripped.lines().next() else {
        return Err(String::from("the file is empty: it is not a tabfilter"));
    };
    let first = first_raw.trim_end_matches('\r').trim();
    let is_v2 = if first == HEADER {
        false
    } else if first == HEADER_V2 {
        true
    } else {
        let shown: String = first.chars().take(60).collect();
        return Err(format!(
            "unsupported or missing tabfilter header: `{shown}`"
        ));
    };

    let mut profile_name: Option<String> = None;
    let pack_warnings: Vec<String> = Vec::new();
    let mut entries: Vec<ParsedTabEntry> = Vec::new();
    let mut current: Option<EntryBuilder> = if is_v2 {
        None
    } else {
        Some(EntryBuilder::default())
    };

    for raw_line in stripped.lines().skip(1) {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if is_v2
            && (trimmed == TAB_MARKER
                || trimmed.starts_with("@@tab\t")
                || trimmed.starts_with("@@tab "))
        {
            if let Some(prev) = current.take() {
                entries.push(prev.finish()?);
            }
            let mut next = EntryBuilder::default();
            if let Some(inline_label) = trimmed
                .strip_prefix(TAB_MARKER)
                .map(sanitize_field)
                .filter(|s| !s.is_empty())
            {
                next.tab.label = inline_label;
                next.saw_known_key = true;
            }
            current = Some(next);
            continue;
        }
        let Some((key_raw, val_raw)) = line.split_once('\t') else {
            return Err(format!(
                "malformed line (expected key<TAB>value): `{}`",
                trimmed.chars().take(48).collect::<String>()
            ));
        };
        let key = key_raw.trim();
        let val = val_raw.trim();
        if is_v2 && current.is_none() {
            match key {
                "profile" | "name" => {
                    let clean = sanitize_field(val);
                    if !clean.is_empty() {
                        profile_name = Some(clean);
                    }
                    continue;
                }
                _ => {
                    // Single-tab v2 file that omitted leading @@tab marker.
                    current = Some(EntryBuilder::default());
                }
            }
        }
        if let Some(builder) = current.as_mut() {
            builder.apply_kv(key, val);
        }
    }

    if let Some(last) = current.take() {
        entries.push(last.finish()?);
    }
    if entries.is_empty() {
        return Err(String::from("tabfilter contains no tab fields"));
    }

    Ok(ParsedTabPack {
        tabs: entries,
        profile_name,
        warnings: pack_warnings,
    })
}

/// Parse a `.tabfilter`/`.tabpack` document and fill omitted labels from `fallback_label`.
pub fn parse_many_with_fallback_label(
    text: &str,
    fallback_label: &str,
) -> Result<ParsedTabPack, String> {
    let mut pack = parse_many(text)?;
    let cleaned = sanitize_field(fallback_label);
    let base = if cleaned.is_empty() { "Tab" } else { &cleaned };
    let multi = pack.tabs.len() > 1;
    for (idx, entry) in pack.tabs.iter_mut().enumerate() {
        if entry.tab.label.trim().is_empty() {
            entry.tab.label = if multi {
                format!("{base} ({})", idx + 1)
            } else {
                base.to_string()
            };
        }
    }
    Ok(pack)
}

/// Parse a single-tab `.tabfilter` v1 (or 1-entry v2) document.
pub fn parse(text: &str) -> Result<ParsedTabFilter, String> {
    let mut pack = parse_many(text)?;
    if pack.tabs.len() > 1 {
        return Err(String::from(
            "tabfilter pack contains multiple tabs; use multi-tab import",
        ));
    }
    let mut entry = pack.tabs.remove(0);
    let mut warnings = pack.warnings;
    warnings.append(&mut entry.warnings);
    Ok(ParsedTabFilter {
        tab: entry.tab,
        meta: entry.meta,
        warnings,
    })
}

/// Parse a single-tab `.tabfilter` document and supply `fallback_label` (e.g. file stem)
/// if the file omitted or cleared `label`.
pub fn parse_with_fallback_label(
    text: &str,
    fallback_label: &str,
) -> Result<ParsedTabFilter, String> {
    let mut parsed = parse(text)?;
    if parsed.tab.label.trim().is_empty() {
        let cleaned = sanitize_field(fallback_label);
        parsed.tab.label = if cleaned.is_empty() {
            String::from("Tab")
        } else {
            cleaned
        };
    }
    Ok(parsed)
}

/// Normalize filter whitespace for structural equivalence comparison.
pub fn normalize_filters(filters: &str) -> String {
    let mut out = String::new();
    for (i, token) in filters.split_whitespace().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        out.push_str(token);
    }
    out
}

/// Treat `None` and `Some(SearchMode::Names)` identically (both mean default name search).
fn effective_mode(mode: Option<SearchMode>) -> Option<SearchMode> {
    match mode {
        None | Some(SearchMode::Names) => None,
        other => other,
    }
}

/// Whether `tab` carries any non-default filter, language, sort, or mode configuration.
fn has_meaningful_config(tab: &Tab) -> bool {
    !normalize_filters(&tab.filters).is_empty()
        || !tab.lang_order.is_auto()
        || tab.sort.is_some()
        || effective_mode(tab.mode).is_some()
}

/// Whether two tabs share the exact same functional search configuration.
fn same_config(a: &Tab, b: &Tab) -> bool {
    normalize_filters(&a.filters) == normalize_filters(&b.filters)
        && a.lang_order == b.lang_order
        && a.sort == b.sort
        && effective_mode(a.mode) == effective_mode(b.mode)
}

/// Case-insensitive trimmed label comparison (Unicode-aware via `to_lowercase`).
fn same_label(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    !a.is_empty() && !b.is_empty() && a.to_lowercase() == b.to_lowercase()
}

/// Check whether `incoming` collides with an existing tab in `existing`.
///
/// Priority order:
/// 1. [`DuplicateKind::Exact`] — same label and same functional configuration.
/// 2. [`DuplicateKind::SameFilters`] — same non-empty configuration under a different label.
/// 3. [`DuplicateKind::SameLabel`] — same label with different filters/options.
pub fn find_duplicate(existing: &Tabs, incoming: &Tab) -> Option<DuplicateMatch> {
    for (index, tab) in existing.all().iter().enumerate() {
        if same_label(&tab.label, &incoming.label) && same_config(tab, incoming) {
            return Some(DuplicateMatch {
                index,
                kind: DuplicateKind::Exact,
                existing_label: tab.label.clone(),
            });
        }
    }
    if has_meaningful_config(incoming) {
        for (index, tab) in existing.all().iter().enumerate() {
            if same_config(tab, incoming) {
                return Some(DuplicateMatch {
                    index,
                    kind: DuplicateKind::SameFilters,
                    existing_label: tab.label.clone(),
                });
            }
        }
    }
    for (index, tab) in existing.all().iter().enumerate() {
        if same_label(&tab.label, &incoming.label) {
            return Some(DuplicateMatch {
                index,
                kind: DuplicateKind::SameLabel,
                existing_label: tab.label.clone(),
            });
        }
    }
    None
}

/// Strip a trailing `" (N)"` numeric duplicate suffix if present.
fn strip_dup_suffix(label: &str) -> &str {
    let trimmed = label.trim();
    let Some(without_close) = trimmed.strip_suffix(')') else {
        return trimmed;
    };
    let Some((base, num)) = without_close.rsplit_once(" (") else {
        return trimmed;
    };
    if !base.is_empty() && !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
        base
    } else {
        trimmed
    }
}

/// Return a label that does not collide case-insensitively with any tab in `existing`.
///
/// If `base_label` is already unused, returns it trimmed; otherwise appends `(2)`, `(3)`, ...
pub fn unique_duplicate_label(existing: &Tabs, base_label: &str) -> String {
    let trimmed = base_label.trim();
    let seed = if trimmed.is_empty() { "Tab" } else { trimmed };
    if !existing.all().iter().any(|t| same_label(&t.label, seed)) {
        return seed.to_string();
    }
    let root = strip_dup_suffix(seed);
    let mut n = 2usize;
    loop {
        let candidate = format!("{root} ({n})");
        if !existing
            .all()
            .iter()
            .any(|t| same_label(&t.label, &candidate))
        {
            return candidate;
        }
        n += 1;
    }
}

/// Split query filter string into shell-like tokens preserving quoted segments (e.g. `in:"My Docs"`).
fn split_filter_tokens(filters: &str) -> Vec<&str> {
    let bytes = filters.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b.is_ascii_whitespace() {
                break;
            }
            i += 1;
        }
        tokens.push(&filters[start..i]);
    }
    tokens
}

fn strip_dir_filter_prefix(token: &str) -> Option<(&str, &str)> {
    for prefix in ["-in:", "in:", "-dir:", "dir:"] {
        if let Some(rest) = token
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
        {
            return Some((rest, &token[prefix.len()..]));
        }
    }
    None
}

fn unquote_filter_val(raw: &str) -> (&str, Option<char>) {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        (&raw[1..raw.len() - 1], Some('"'))
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        (&raw[1..raw.len() - 1], Some('\''))
    } else {
        (raw, None)
    }
}

fn format_dir_token(prefix: &str, path: &str, original_quote: Option<char>) -> String {
    let needs_quote = path.chars().any(char::is_whitespace);
    if needs_quote {
        let q = original_quote.unwrap_or('"');
        format!("{prefix}{q}{path}{q}")
    } else {
        format!("{prefix}{path}")
    }
}

fn is_windows_abs(path: &str) -> bool {
    let b = path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || path.starts_with("\\\\")
}

fn trim_trailing_seps(path: &str) -> &str {
    let mut end = path.len();
    while end > 0 {
        let b = path.as_bytes()[end - 1];
        if b == b'/' || b == b'\\' {
            // Preserve drive root slash like `C:\` or POSIX `/`.
            if end == 1 || (end == 3 && is_windows_abs(path)) {
                break;
            }
            end -= 1;
        } else {
            break;
        }
    }
    &path[..end]
}

fn match_known_prefix<'a>(path: &'a str, base: &str) -> Option<&'a str> {
    let base_trimmed = trim_trailing_seps(base.trim());
    if base_trimmed.is_empty() {
        return None;
    }
    let path_norm = trim_trailing_seps(path.trim());
    if path_norm.is_empty() {
        return None;
    }
    let ci = is_windows_abs(base_trimmed) || is_windows_abs(path_norm);
    let pb = path_norm.as_bytes();
    let bb = base_trimmed.as_bytes();
    if pb.len() < bb.len() {
        return None;
    }
    for (&pc, &bc) in pb.iter().zip(bb.iter()) {
        let sep_match = (pc == b'/' || pc == b'\\') && (bc == b'/' || bc == b'\\');
        let char_match = if ci {
            pc.eq_ignore_ascii_case(&bc)
        } else {
            pc == bc
        };
        if !sep_match && !char_match {
            return None;
        }
    }
    let rest = &path_norm[bb.len()..];
    if rest.is_empty() {
        Some("")
    } else if rest.starts_with('/') || rest.starts_with('\\') {
        Some(&rest[1..])
    } else {
        None
    }
}

/// Rewrite known local user paths inside `in:` / `dir:` filters into portable
/// `$DOCUMENTS`, `$DOWNLOADS`, `$DESKTOP`, or `$HOME` placeholders on export.
pub fn make_filters_portable(filters: &str, dirs: &KnownDirs) -> String {
    let mut candidates: Vec<(&str, &str)> = Vec::new();
    if let Some(d) = dirs.documents.as_deref() {
        candidates.push(("$DOCUMENTS", d));
    }
    if let Some(d) = dirs.downloads.as_deref() {
        candidates.push(("$DOWNLOADS", d));
    }
    if let Some(d) = dirs.desktop.as_deref() {
        candidates.push(("$DESKTOP", d));
    }
    if let Some(d) = dirs.home.as_deref() {
        candidates.push(("$HOME", d));
    }
    // Prefer deepest matching prefix (e.g. `$DOCUMENTS` over `$HOME`).
    candidates.sort_by(|a, b| {
        trim_trailing_seps(b.1)
            .len()
            .cmp(&trim_trailing_seps(a.1).len())
    });

    let mut out = String::new();
    for (idx, tok) in split_filter_tokens(filters).into_iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if let Some((prefix, val_raw)) = strip_dir_filter_prefix(tok) {
            let (raw_path, quote) = unquote_filter_val(val_raw);
            let mut replaced = None;
            for &(var, base) in &candidates {
                if let Some(rest) = match_known_prefix(raw_path, base) {
                    if rest.is_empty() {
                        replaced = Some(var.to_string());
                    } else {
                        let portable_rest = rest.replace('\\', "/");
                        replaced = Some(format!("{var}/{portable_rest}"));
                    }
                    break;
                }
            }
            if let Some(portable_val) = replaced {
                out.push_str(&format_dir_token(prefix, &portable_val, quote));
                continue;
            }
        }
        out.push_str(tok);
    }
    out
}

fn join_base_and_rest(base: &str, rest: &str) -> String {
    let clean_base = trim_trailing_seps(base.trim());
    let sep = if clean_base.contains('\\') || is_windows_abs(clean_base) {
        '\\'
    } else {
        '/'
    };
    if rest.is_empty() {
        clean_base.to_string()
    } else {
        let fixed_rest: String = rest
            .chars()
            .map(|c| if c == '/' || c == '\\' { sep } else { c })
            .collect();
        if clean_base.ends_with('/') || clean_base.ends_with('\\') {
            format!("{clean_base}{fixed_rest}")
        } else {
            format!("{clean_base}{sep}{fixed_rest}")
        }
    }
}

fn has_glob_chars(path: &str) -> bool {
    path.contains('*') || path.contains('?') || path.contains('[')
}

fn is_concrete_abs_dir(path: &str) -> bool {
    (path.starts_with('/') || is_windows_abs(path)) && !has_glob_chars(path)
}

/// Expand portable `$DOCUMENTS`, `$DOWNLOADS`, `$DESKTOP`, `$HOME` placeholders
/// inside `in:` / `dir:` filters into local paths and collect directory paths to validate.
pub fn expand_portable_filters(filters: &str, dirs: &KnownDirs) -> ExpandedFilters {
    let vars: [(&str, Option<&str>); 4] = [
        ("$DOCUMENTS", dirs.documents.as_deref()),
        ("$DOWNLOADS", dirs.downloads.as_deref()),
        ("$DESKTOP", dirs.desktop.as_deref()),
        ("$HOME", dirs.home.as_deref()),
    ];

    let mut out = String::new();
    let mut concrete_dirs = Vec::new();
    let mut unresolved = Vec::new();

    for (idx, tok) in split_filter_tokens(filters).into_iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        if let Some((prefix, val_raw)) = strip_dir_filter_prefix(tok) {
            let (raw_path, quote) = unquote_filter_val(val_raw);
            let mut handled = false;
            for &(var, base_opt) in &vars {
                let tail_opt = if raw_path.eq_ignore_ascii_case(var) {
                    Some("")
                } else {
                    raw_path
                        .get(..var.len())
                        .filter(|p| p.eq_ignore_ascii_case(var))
                        .and_then(|_| {
                            let rest = &raw_path[var.len()..];
                            if rest.starts_with('/') || rest.starts_with('\\') {
                                Some(&rest[1..])
                            } else {
                                None
                            }
                        })
                };
                if let Some(rest) = tail_opt {
                    handled = true;
                    if let Some(base) = base_opt.map(trim_trailing_seps).filter(|s| !s.is_empty()) {
                        let expanded = join_base_and_rest(base, rest);
                        if !has_glob_chars(&expanded) && !concrete_dirs.contains(&expanded) {
                            concrete_dirs.push(expanded.clone());
                        }
                        out.push_str(&format_dir_token(prefix, &expanded, quote));
                    } else {
                        if !unresolved
                            .iter()
                            .any(|u: &String| u.eq_ignore_ascii_case(var))
                        {
                            unresolved.push(var.to_string());
                        }
                        out.push_str(tok);
                    }
                    break;
                }
            }
            if handled {
                continue;
            }
            if (raw_path == "~" || raw_path.starts_with("~/") || raw_path.starts_with("~\\"))
                && let Some(home) = dirs.home.as_deref().filter(|s| !s.trim().is_empty())
            {
                let rest = if raw_path == "~" { "" } else { &raw_path[2..] };
                let resolved = join_base_and_rest(home, rest);
                if !has_glob_chars(&resolved) && !concrete_dirs.contains(&resolved) {
                    concrete_dirs.push(resolved);
                }
            } else if is_concrete_abs_dir(raw_path) && !concrete_dirs.iter().any(|d| d == raw_path)
            {
                concrete_dirs.push(raw_path.to_string());
            }
        }
        out.push_str(tok);
    }

    ExpandedFilters {
        filters: out,
        dirs: concrete_dirs,
        unresolved_vars: unresolved,
    }
}

fn percent_encode_component(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::new();
    for &b in raw.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_component(raw: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(String::from("truncated percent-escape in rgxy:// URI"));
            }
            let hi = hex_val(bytes[i + 1])
                .ok_or_else(|| String::from("invalid hex escape in rgxy:// URI"))?;
            let lo = hex_val(bytes[i + 2])
                .ok_or_else(|| String::from("invalid hex escape in rgxy:// URI"))?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| String::from("invalid UTF-8 in rgxy:// URI"))
}

/// Encode a single tab and optional metadata into a shareable `rgxy://tabfilter?...` URI.
pub fn encode_uri(tab: &Tab, meta: &TabMeta) -> String {
    let mut params: Vec<(&str, String)> = Vec::new();
    params.push(("v", String::from("1")));
    let label = sanitize_field(&tab.label);
    if !label.is_empty() {
        params.push(("label", label));
    }
    let filters = sanitize_field(&tab.filters);
    if !filters.is_empty() {
        params.push(("filters", filters));
    }
    if !tab.lang_order.is_auto() {
        params.push(("langs", tab.lang_order.format_csv()));
    }
    if let Some(sort) = tab.sort {
        params.push(("sort", sort.name().to_string()));
    }
    if let Some(mode) = effective_mode(tab.mode) {
        params.push(("mode", mode.name().to_string()));
    }
    if tab.pinned {
        params.push(("pinned", String::from("on")));
    }
    if let Some(rgb) = tab.accent {
        params.push(("accent", rgb.hex()));
    }
    let desc = sanitize_field(&meta.description);
    if !desc.is_empty() {
        params.push(("description", desc));
    }
    let author = sanitize_field(&meta.author);
    if !author.is_empty() {
        params.push(("author", author));
    }
    if !meta.tags.is_empty() {
        params.push(("tags", meta.tags_csv()));
    }

    let mut out = String::from("rgxy://tabfilter?");
    for (i, (k, v)) in params.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(&percent_encode_component(v));
    }
    out
}

/// Decode an `rgxy://tabfilter?...` URI into a [`ParsedTabEntry`].
pub fn decode_uri(raw: &str) -> Result<ParsedTabEntry, String> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.len() > MAX_FILE_BYTES {
        return Err(format!(
            "rgxy:// URI exceeds {} KiB limit",
            MAX_FILE_BYTES / 1024
        ));
    }
    if !is_rgxy_uri(trimmed) {
        return Err(String::from("expected rgxy:// URI scheme"));
    }
    let rest = &trimmed[RGXY_URI_PREFIX.len()..];
    let (host, query) = rest.split_once('?').unwrap_or((rest, ""));
    let host_clean = host.trim_end_matches('/');
    if !host_clean.eq_ignore_ascii_case("tabfilter") && !host_clean.eq_ignore_ascii_case("tab") {
        return Err(format!("unsupported rgxy:// host `{host_clean}`"));
    }
    if query.is_empty() {
        return Err(String::from("rgxy:// URI has no tab parameters"));
    }

    let mut builder = EntryBuilder::default();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k_raw, v_raw)) = pair.split_once('=') else {
            return Err(String::from("malformed query parameter in rgxy:// URI"));
        };
        let key = percent_decode_component(k_raw)?;
        let val = percent_decode_component(v_raw)?;
        if key == "v" {
            if val != "1" && val != "2" {
                builder
                    .warnings
                    .push(format!("unsupported rgxy:// URI version '{val}'"));
            }
            continue;
        }
        builder.apply_kv(key.trim(), val.trim());
    }
    builder.finish()
}

/// Parse clipboard text that holds either an `rgxy://tabfilter?...` link or TSV `.tabfilter`/`.tabpack` text.
pub fn parse_clipboard_payload(raw: &str) -> Result<ClipboardTabPayload, String> {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw).trim();
    if stripped.is_empty() {
        return Err(String::from("clipboard is empty"));
    }
    if is_rgxy_uri(stripped) {
        return decode_uri(stripped).map(ClipboardTabPayload::Uri);
    }
    parse_many(stripped).map(ClipboardTabPayload::Pack)
}

/// Describe concrete field differences between an existing tab and an incoming preset.
pub fn describe_conflict_diff(existing: &Tab, incoming: &Tab, lang: Lang) -> String {
    let pt = matches!(lang, Lang::Portuguese);
    let none = if pt { "nenhum" } else { "none" };
    let mut parts: Vec<String> = Vec::new();

    if existing.label.trim() != incoming.label.trim() {
        let key = if pt { "nome" } else { "label" };
        parts.push(format!(
            "{key}: \"{}\" -> \"{}\"",
            existing.label.trim(),
            incoming.label.trim()
        ));
    }
    let ef = normalize_filters(&existing.filters);
    let nf = normalize_filters(&incoming.filters);
    if ef != nf {
        let key = if pt { "filtros" } else { "filters" };
        let e_disp = if ef.is_empty() { none } else { &ef };
        let n_disp = if nf.is_empty() { none } else { &nf };
        parts.push(format!("{key}: `{e_disp}` -> `{n_disp}`"));
    }
    let em = effective_mode(existing.mode).unwrap_or(SearchMode::Names);
    let nm = effective_mode(incoming.mode).unwrap_or(SearchMode::Names);
    if em != nm {
        let key = if pt { "modo" } else { "mode" };
        parts.push(format!("{key}: {} -> {}", em.name(), nm.name()));
    }
    if existing.sort != incoming.sort {
        let key = if pt { "ordem" } else { "sort" };
        let inherit = if pt { "padrão" } else { "default" };
        let es = existing.sort.map_or(inherit, Sort::name);
        let ns = incoming.sort.map_or(inherit, Sort::name);
        parts.push(format!("{key}: {es} -> {ns}"));
    }
    if existing.lang_order != incoming.lang_order {
        let key = if pt { "idiomas" } else { "langs" };
        let auto = "auto";
        let el = if existing.lang_order.is_auto() {
            String::from(auto)
        } else {
            existing.lang_order.format_csv()
        };
        let nl = if incoming.lang_order.is_auto() {
            String::from(auto)
        } else {
            incoming.lang_order.format_csv()
        };
        parts.push(format!("{key}: {el} -> {nl}"));
    }
    if existing.pinned != incoming.pinned {
        let key = if pt { "fixada" } else { "pinned" };
        let yn = |b| if b { "on" } else { "off" };
        parts.push(format!(
            "{key}: {} -> {}",
            yn(existing.pinned),
            yn(incoming.pinned)
        ));
    }
    if existing.accent != incoming.accent {
        let key = if pt { "cor" } else { "accent" };
        let ea = existing
            .accent
            .map_or_else(|| String::from("auto"), |c| c.hex());
        let na = incoming
            .accent
            .map_or_else(|| String::from("auto"), |c| c.hex());
        parts.push(format!("{key}: {ea} -> {na}"));
    }

    if parts.is_empty() {
        if pt {
            String::from("configuração idêntica")
        } else {
            String::from("identical configuration")
        }
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_every_tab_field() {
        let tab = Tab::with("PDFs & Docs", "ext:pdf,docx mtime:<30d")
            .with_lang_order(LangOrder::parse("pt-br, en"))
            .with_sort(Some(Sort::Modified))
            .with_mode(Some(SearchMode::Hybrid))
            .with_pinned(true)
            .with_accent(Some(Rgb {
                r: 0x4f,
                g: 0xa3,
                b: 0xff,
            }));

        let rendered = render(&tab);
        assert!(rendered.starts_with(HEADER));
        assert!(rendered.ends_with('\n'));
        let parsed = parse(&rendered).expect("valid tabfilter");
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.tab, tab);
    }

    #[test]
    fn default_fields_are_omitted_and_roundtrip_cleanly() {
        let tab = Tab::with("Code", "type:code");
        let rendered = render(&tab);
        assert!(!rendered.contains("langs\t"));
        assert!(!rendered.contains("sort\t"));
        assert!(!rendered.contains("mode\t"));
        assert!(!rendered.contains("pinned\t"));
        assert!(!rendered.contains("accent\t"));

        let parsed = parse(&rendered).expect("valid minimal tabfilter");
        assert_eq!(parsed.tab, tab);
    }

    #[test]
    fn rejects_empty_foreign_header_and_malformed_lines() {
        assert!(parse("").is_err());
        assert!(parse("just some text\n").is_err());
        assert!(parse("# rgy tabfilter v99\nlabel\tFuture\n").is_err());
        assert!(parse("# rgy tabfilter v1\n# only comments\n").is_err());
        assert!(parse("# rgy tabfilter v1\nlabel without tab\n").is_err());
        assert!(parse("# rgy tabfilter v1\nlabel\t\nfilters\t\n").is_err());
    }

    #[test]
    fn sanitizes_control_characters_and_supports_bom_and_crlf() {
        let raw = "\u{feff}# rgy tabfilter v1\r\nlabel\tWork\x1b[2J Docs\r\nfilters\text:pdf\r\n";
        let parsed = parse(raw).expect("parse with BOM and CRLF");
        assert!(!parsed.tab.label.contains('\x1b'));
        assert_eq!(parsed.tab.label, "Work [2J Docs");
        assert_eq!(parsed.tab.filters, "ext:pdf");
    }

    #[test]
    fn unknown_keys_produce_warning_without_failing() {
        let raw = "# rgy tabfilter v1\nlabel\tLogs\nfilters\text:log\nfuture_key\t42\n";
        let parsed = parse(raw).expect("forward-compatible parse");
        assert_eq!(parsed.tab.label, "Logs");
        assert_eq!(parsed.warnings.len(), 1);
        assert!(parsed.warnings[0].contains("future_key"));
    }

    #[test]
    fn fallback_label_fills_empty_label() {
        let raw = "# rgy tabfilter v1\nfilters\text:rs\n";
        let parsed = parse_with_fallback_label(raw, "rust-code").expect("parse");
        assert_eq!(parsed.tab.label, "rust-code");
        assert_eq!(parsed.tab.filters, "ext:rs");
    }

    #[test]
    fn detects_exact_same_filters_and_same_label_duplicates() {
        let existing = Tabs::of([
            Tab::of("All"),
            Tab::with("PDFs", "ext:pdf  mtime:<7d").with_mode(Some(SearchMode::Content)),
            Tab::with("Code", "type:code"),
        ]);

        // Exact match (case-insensitive label + whitespace-normalized filters).
        let exact = Tab::with("pdfs", "ext:pdf mtime:<7d").with_mode(Some(SearchMode::Content));
        let hit = find_duplicate(&existing, &exact).expect("exact duplicate");
        assert_eq!(hit.index, 1);
        assert_eq!(hit.kind, DuplicateKind::Exact);

        // Same filters under a different name.
        let same_f =
            Tab::with("Invoices", "ext:pdf mtime:<7d").with_mode(Some(SearchMode::Content));
        let hit = find_duplicate(&existing, &same_f).expect("same filters duplicate");
        assert_eq!(hit.index, 1);
        assert_eq!(hit.kind, DuplicateKind::SameFilters);

        // Same label with different filters.
        let same_l = Tab::with("CODE", "ext:rs");
        let hit = find_duplicate(&existing, &same_l).expect("same label duplicate");
        assert_eq!(hit.index, 2);
        assert_eq!(hit.kind, DuplicateKind::SameLabel);

        // Distinct tab -> None.
        let fresh = Tab::with("Images", "type:image");
        assert!(find_duplicate(&existing, &fresh).is_none());
    }

    #[test]
    fn unique_duplicate_label_increments_cleanly() {
        let existing = Tabs::of([Tab::of("All"), Tab::of("PDFs"), Tab::of("PDFs (2)")]);
        assert_eq!(unique_duplicate_label(&existing, "PDFs"), "PDFs (3)");
        assert_eq!(unique_duplicate_label(&existing, "pdfs (2)"), "pdfs (3)");
        assert_eq!(unique_duplicate_label(&existing, "Fresh"), "Fresh");
    }

    #[test]
    fn detects_tabfilter_extension_and_slugifies_names() {
        assert!(has_tabfilter_ext("work.tabfilter"));
        assert!(has_tabfilter_ext(r"C:\Users\dan\Downloads\PDFs.TABFILTER"));
        assert!(has_tabfilter_ext("\"/tmp/my preset.tabfilter\""));
        assert!(!has_tabfilter_ext(".tabfilter"));
        assert!(!has_tabfilter_ext("notes.txt"));
        assert_eq!(slugify_tab_name("PDFs & Docs (2026)"), "pdfs-docs-2026");
        assert_eq!(slugify_tab_name("   "), "tab");
        assert!(has_tabpack_ext("work.tabpack"));
        assert!(has_tabfilter_or_pack_ext("work.tabpack"));
        assert!(has_tabfilter_or_pack_ext("work.tabfilter"));
        assert!(!has_tabfilter_ext("work.tabpack"));
        assert!(is_rgxy_uri("rgxy://tabfilter?v=1&label=Test"));
        assert!(!is_rgxy_uri("https://example.com"));
    }

    #[test]
    fn v2_pack_and_metadata_roundtrip() {
        let e1 = ParsedTabEntry {
            tab: Tab::with("PDFs", "ext:pdf").with_pinned(true),
            meta: TabMeta {
                description: String::from("All PDF documents"),
                author: String::from("Ana"),
                tags: alloc::vec![String::from("docs"), String::from("reports")],
            },
            warnings: Vec::new(),
        };
        let e2 = ParsedTabEntry {
            tab: Tab::with("Rust", "ext:rs,toml").with_mode(Some(SearchMode::Content)),
            meta: TabMeta::default(),
            warnings: Vec::new(),
        };
        let pack_text = render_pack(&[e1.clone(), e2.clone()], Some("Workstation"));
        assert!(pack_text.starts_with(HEADER_V2));
        let parsed = parse_many(&pack_text).expect("valid v2 pack");
        assert_eq!(parsed.profile_name.as_deref(), Some("Workstation"));
        assert_eq!(parsed.tabs.len(), 2);
        assert_eq!(parsed.tabs[0].tab, e1.tab);
        assert_eq!(parsed.tabs[0].meta, e1.meta);
        assert_eq!(parsed.tabs[1].tab, e2.tab);
        assert!(parse(&pack_text).is_err());
    }

    #[test]
    fn single_tab_v1_preserves_optional_metadata() {
        let tab = Tab::with("Finance", "ext:xlsx,pdf");
        let meta = TabMeta {
            description: String::from("Quarterly spreadsheets"),
            author: String::from("Dan"),
            tags: alloc::vec![String::from("finance"), String::from("2026")],
        };
        let rendered = render_with_meta(&tab, &meta);
        let parsed = parse(&rendered).expect("valid v1 with meta");
        assert_eq!(parsed.tab, tab);
        assert_eq!(parsed.meta, meta);
        assert!(meta.matches_query(&tab.label, &tab.filters, "quarterly"));
        assert!(meta.matches_query(&tab.label, &tab.filters, "dan"));
        assert!(!meta.matches_query(&tab.label, &tab.filters, "music"));
    }

    #[test]
    fn uri_roundtrip_preserves_special_characters_and_rejects_malformed() {
        let tab = Tab::with("C++ Docs", "ext:cpp,hpp dir:\"My Projects\"")
            .with_mode(Some(SearchMode::Hybrid))
            .with_sort(Some(Sort::Modified))
            .with_pinned(true);
        let meta = TabMeta {
            description: String::from("Header & C++ files"),
            author: String::from("Ada"),
            tags: alloc::vec![String::from("code"), String::from("cpp")],
        };
        let uri = encode_uri(&tab, &meta);
        assert!(uri.starts_with("rgxy://tabfilter?"));
        let decoded = decode_uri(&uri).expect("decode valid rgxy uri");
        assert_eq!(decoded.tab, tab);
        assert_eq!(decoded.meta, meta);

        assert!(decode_uri("https://example.com").is_err());
        assert!(decode_uri("rgxy://evil?label=x").is_err());
        assert!(decode_uri("rgxy://tabfilter").is_err());
        assert!(decode_uri("rgxy://tabfilter?label=%ZZ").is_err());
    }

    #[test]
    fn portable_dir_export_and_import_rewrites_longest_prefix_first() {
        let linux_dirs = KnownDirs {
            home: Some(String::from("/home/dan")),
            documents: Some(String::from("/home/dan/Documents")),
            downloads: Some(String::from("/home/dan/Downloads")),
            desktop: Some(String::from("/home/dan/Desktop")),
        };
        let win_dirs = KnownDirs {
            home: Some(String::from(r"C:\Users\dan")),
            documents: Some(String::from(r"C:\Users\dan\Documents")),
            downloads: Some(String::from(r"C:\Users\dan\Downloads")),
            desktop: Some(String::from(r"C:\Users\dan\Desktop")),
        };

        let raw = r#"ext:pdf in:"C:\Users\dan\Documents\Tax 2026" -dir:C:\Users\dan\Downloads"#;
        let portable = make_filters_portable(raw, &win_dirs);
        assert_eq!(
            portable,
            r#"ext:pdf in:"$DOCUMENTS/Tax 2026" -dir:$DOWNLOADS"#
        );

        let expanded = expand_portable_filters(&portable, &linux_dirs);
        assert_eq!(
            expanded.filters,
            r#"ext:pdf in:"/home/dan/Documents/Tax 2026" -dir:/home/dan/Downloads"#
        );
        assert_eq!(
            expanded.dirs,
            alloc::vec![
                String::from("/home/dan/Documents/Tax 2026"),
                String::from("/home/dan/Downloads"),
            ]
        );
        assert!(expanded.unresolved_vars.is_empty());

        let missing = expand_portable_filters("in:$DESKTOP/Work", &KnownDirs::default());
        assert_eq!(
            missing.unresolved_vars,
            alloc::vec![String::from("$DESKTOP")]
        );

        // Relative paths and globs are preserved without emitting concrete disk-check targets,
        // while `~/...` resolves against home cleanly.
        let rel_and_tilde =
            expand_portable_filters("in:src dir:*/tests in:~/Notes in:/abs/check", &linux_dirs);
        assert_eq!(
            rel_and_tilde.filters,
            "in:src dir:*/tests in:~/Notes in:/abs/check"
        );
        assert_eq!(
            rel_and_tilde.dirs,
            alloc::vec![String::from("/home/dan/Notes"), String::from("/abs/check"),]
        );
    }

    #[test]
    fn conflict_diff_summarizes_only_changed_fields() {
        let existing = Tab::with("PDFs", "ext:pdf").with_sort(Some(Sort::Modified));
        let incoming = Tab::with("PDFs", "ext:pdf mtime:<7d")
            .with_sort(Some(Sort::Modified))
            .with_mode(Some(SearchMode::Content));
        let diff = describe_conflict_diff(&existing, &incoming, Lang::English);
        assert!(diff.contains("filters:"));
        assert!(diff.contains("mode: names -> grep"));
        assert!(!diff.contains("sort:"));
    }
}
