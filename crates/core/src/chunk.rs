// SPDX-License-Identifier: Apache-2.0

//! Content-aware chunking with full provenance.
//!
//! Chunking is more important than the choice of embedding model: a model
//! cannot recover the heading a paragraph sat under, the page it was printed
//! on, the sheet it belonged to, or the byte range it came from. This module
//! makes those facts part of the chunk, so a result can point at
//! `samba.md § Idmap configuration, bytes 4096..5583` rather than at a
//! paragraph of anonymous text.
//!
//! # The shape of a chunk
//!
//! ```text
//! file: src/auth/idmap_ad.rs
//! section: Idmap configuration
//! project: homelab
//! modified: 2026-09-14
//! language: rust
//! idmap config must map POSIX IDs to AD SIDs ...
//! ```
//!
//! The prefix is **synthetic context**: it tells a reader what the chunk is
//! about when the chunk itself does not say. It is stored with the text but
//! **excluded from BM25 postings and from the length norm**
//! (`Chunk::prefix_len`), because a project name repeated in every chunk
//! would otherwise dominate the inverse document frequency and swamp the
//! body signal.
//!
//! # The invariants
//!
//! 1. The byte spans of the chunks cover the source in order, except for
//!    the declared overlap.
//! 2. Every `start_byte`/`end_byte` maps back to the original bytes.
//! 3. A chunk holds between `min_tokens` and `max_tokens`, unless it is
//!    marked [`Chunk::partial`] because the content did not allow more.
//! 4. The prefix is byte-stable for the same context and section.
//!
//! # What lives here and what does not
//!
//! The packer is core: it is pure arithmetic over blocks and bytes. The
//! producers for the formats whose structure is plain text — Markdown,
//! prose, code — are core too, because a heading and a paragraph are visible
//! in the bytes. The producers for the formats whose structure only the
//! adapters know — PDF pages, mail threads, spreadsheet regions, office
//! tables — are **not** here: `rgx-adapters-*` already parse all of them,
//! and they emit `Block`s with the provenance the packer consumes.

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::arena::{AllocError, Scratch};
use crate::token;
use crate::traits::SpanKind;

/// Why a chunking run failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkError {
    /// The text arena ran out of room.
    ArenaFull,
    /// The configuration is not usable.
    BadConfig(&'static str),
    /// A byte offset did not fit the record.
    Overflow,
}

impl core::fmt::Display for ChunkError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ArenaFull => f.write_str("chunk text arena is full"),
            Self::BadConfig(why) => write!(f, "bad chunker config: {why}"),
            Self::Overflow => f.write_str("chunk offset overflow"),
        }
    }
}

impl From<AllocError> for ChunkError {
    fn from(_: AllocError) -> Self {
        Self::ArenaFull
    }
}

/// The content kinds the chunker packs differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Code,
    Pdf,
    Markdown,
    PlainText,
    Email,
    Spreadsheet,
    Office,
    Media,
}

impl ContentKind {
    /// The token window this kind aims for: `(min, max)`.
    ///
    /// The spread is deliberate. Code is packed tightly because a function
    /// body is the unit a reader thinks in; prose is packed loosely because
    /// a paragraph that has to be broken mid-sentence loses its meaning.
    pub const fn token_range(self) -> (u16, u16) {
        match self {
            Self::Code => (800, 1200),
            Self::Pdf => (700, 1100),
            Self::Markdown => (500, 900),
            Self::PlainText => (500, 1500),
            Self::Email => (600, 1000),
            Self::Spreadsheet => (500, 800),
            Self::Office => (700, 1200),
            Self::Media => (500, 1500),
        }
    }
}

/// How the chunker is configured for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkerConfig {
    pub kind: ContentKind,
    /// Minimum tokens per chunk, unless the chunk is marked partial.
    pub min_tokens: u16,
    /// Maximum tokens per chunk.
    pub max_tokens: u16,
    /// Overlap in Q0.8: 51 is 20%, 64 is 25%.
    pub overlap_q8: u8,
}

impl ChunkerConfig {
    /// The default for a kind, with the design's ~22% overlap.
    pub fn for_kind(kind: ContentKind) -> Self {
        let (min_tokens, max_tokens) = kind.token_range();
        Self {
            kind,
            min_tokens,
            max_tokens,
            overlap_q8: 56,
        }
    }

    /// Model-aligned chunk configuration so chunks do not overflow `model_max_tokens`.
    pub fn for_model(kind: ContentKind, model_max_tokens: u16) -> Self {
        let (_, kind_max) = kind.token_range();
        let effective_max =
            ((u32::from(model_max_tokens) * 4) / 5).clamp(64, u32::from(kind_max)) as u16;
        let effective_min = (effective_max / 2).max(32).min(effective_max);
        Self {
            kind,
            min_tokens: effective_min,
            max_tokens: effective_max,
            overlap_q8: 56,
        }
    }

    /// Overlap in tokens, for a chunk of `tokens` tokens.
    pub fn overlap_tokens(&self, tokens: u16) -> u16 {
        ((u32::from(tokens) * u32::from(self.overlap_q8)) / 256) as u16
    }

    /// Whether the configuration is usable.
    pub fn validate(self) -> Result<(), ChunkError> {
        if self.min_tokens == 0 {
            return Err(ChunkError::BadConfig("min_tokens is zero"));
        }
        if self.min_tokens > self.max_tokens {
            return Err(ChunkError::BadConfig("min_tokens exceeds max_tokens"));
        }
        if !(51..=64).contains(&self.overlap_q8) {
            return Err(ChunkError::BadConfig("overlap must be 20%..=25%"));
        }
        Ok(())
    }
}

impl Default for ChunkerConfig {
    fn default() -> Self {
        Self::for_kind(ContentKind::PlainText)
    }
}

/// One unit of extracted content the chunker can pack.
///
/// A block is the smallest thing the chunker will not split without reason:
/// a Markdown section, a function, a paragraph, a page, a sheet region.
#[derive(Debug, Clone, Copy)]
pub struct Block<'a> {
    /// The text of this block.
    pub text: &'a [u8],
    /// Byte offset of `text` in the **original file**. Provenance.
    pub source_start: u64,
    /// Index into the [`Sections`] table this block was produced with.
    pub section_id: u32,
    /// Whether a chunk may end here.
    pub hard: bool,
    pub page: u32,
    pub sheet: u16,
    pub attachment_id: u32,
    pub kind: SpanKind,
}

impl<'a> Block<'a> {
    /// A plain block with no provenance beyond the byte offset.
    pub fn plain(text: &'a [u8], source_start: u64) -> Self {
        Self {
            text,
            source_start,
            section_id: 0,
            hard: false,
            page: 0,
            sheet: 0,
            attachment_id: 0,
            kind: SpanKind::Body,
        }
    }
}

/// A heading path, interned so a chunk can name it by index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: u32,
    pub path: Vec<u8>,
}

/// The heading paths of one file.
///
/// A block names its section by **index**, not by a borrowed path: the
/// producer rewrites the path as it walks the heading hierarchy, and a
/// borrowed path into a buffer that is still being written is a borrow the
/// compiler is right to refuse. The table is owned by the caller and lives
/// as long as the blocks that name into it.
#[derive(Debug, Clone, Default)]
pub struct Sections {
    paths: Vec<Vec<u8>>,
}

impl Sections {
    /// An empty table. Section 0 is always the empty path.
    pub fn new() -> Self {
        Self {
            paths: vec![Vec::new()],
        }
    }

    /// Add a path if it is new, and return its id.
    pub fn intern(&mut self, path: &[u8]) -> u32 {
        if path.is_empty() {
            return 0;
        }
        if let Some(found) = self.paths.iter().position(|p| p.as_slice() == path) {
            return found as u32;
        }
        self.paths.push(path.to_vec());
        (self.paths.len() - 1) as u32
    }

    /// The path an id names.
    pub fn path(&self, id: u32) -> &[u8] {
        self.paths
            .get(id as usize)
            .map(|p| p.as_slice())
            .unwrap_or(&[])
    }

    /// How many paths the table holds, including the empty one.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.len() <= 1
    }

    /// The table as the chunk records name it.
    pub fn to_records(&self) -> Vec<Section> {
        self.paths
            .iter()
            .enumerate()
            .map(|(i, p)| Section {
                id: i as u32,
                path: p.clone(),
            })
            .collect()
    }
}

/// One chunk, ready for the chunk store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Position in the file, from zero.
    pub ordinal: u32,
    /// The source byte range this chunk covers.
    pub start_byte: u64,
    pub end_byte: u64,
    /// Offset of the chunk's stored region in the text arena. The region is
    /// `prefix_len + text_len` bytes: the synthetic prefix, then the body.
    pub text_offset: u32,
    /// Bytes of body text, excluding the prefix.
    pub text_len: u32,
    /// Bytes of synthetic context at the front of the stored region.
    pub prefix_len: u32,
    pub token_count: u16,
    pub page: u32,
    pub sheet: u16,
    pub attachment_id: u32,
    /// Index into [`ChunkSet::sections`].
    pub section_id: u32,
    pub kind: SpanKind,
    /// Fewer tokens than `min_tokens`, because the content did not allow more.
    pub partial: bool,
}

/// Everything one chunking run produced.
#[derive(Debug, Clone, Default)]
pub struct ChunkSet {
    pub chunks: Vec<Chunk>,
    pub sections: Vec<Section>,
    /// Bytes written into the text arena.
    pub text_len: u32,
}

/// The synthetic context prepended to every chunk.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChunkContext<'a> {
    /// The path, as bytes. A path is bytes; it is not assumed to be UTF-8.
    pub file: &'a [u8],
    /// The project the file belongs to, if any.
    pub project: &'a [u8],
    /// Modification time in unix seconds; zero means unknown.
    pub modified_unix: u64,
    /// The language tag, e.g. `rust`.
    pub language: &'a [u8],
}

/// Render the synthetic context prefix into `out`.
///
/// The order is fixed: `file`, `section`, `project`, `modified`,
/// `language`. A field that is empty is omitted rather than written blank,
/// so two chunks from the same file differ only where their context does.
pub fn write_prefix(out: &mut Vec<u8>, ctx: &ChunkContext<'_>, section_path: &[u8]) {
    if !ctx.file.is_empty() {
        out.extend_from_slice(b"file: ");
        out.extend_from_slice(ctx.file);
        out.push(b'\n');
    }
    if !section_path.is_empty() {
        out.extend_from_slice(b"section: ");
        out.extend_from_slice(section_path);
        out.push(b'\n');
    }
    if !ctx.project.is_empty() {
        out.extend_from_slice(b"project: ");
        out.extend_from_slice(ctx.project);
        out.push(b'\n');
    }
    if ctx.modified_unix != 0 {
        let days = (ctx.modified_unix / 86_400) as i64;
        let (y, m, d) = crate::time::civil_from_days(days);
        out.extend_from_slice(format!("modified: {y:04}-{m:02}-{d:02}\n").as_bytes());
    }
    if !ctx.language.is_empty() {
        out.extend_from_slice(b"language: ");
        out.extend_from_slice(ctx.language);
        out.push(b'\n');
    }
}

/// A piece of a chunk's body: where it sits in the body, how long it is,
/// how many tokens it holds, and where it came from in the source.
#[derive(Debug, Clone, Copy)]
struct Part {
    /// Byte offset within the body.
    at: u32,
    len: u32,
    tokens: u16,
    /// Byte offset in the original file of this part's first byte.
    source_start: u64,
}

/// The part of a chunk the packer is currently building.
struct Open {
    /// Offset of the stored region (prefix first) in the arena.
    text_offset: u32,
    /// Bytes of prefix already written.
    prefix_len: u32,
    /// Bytes of body written so far.
    len: u32,
    tokens: u16,
    source_start: u64,
    source_end: u64,
    page: u32,
    sheet: u16,
    attachment_id: u32,
    section_id: u32,
    kind: SpanKind,
    parts: Vec<Part>,
}

impl Open {
    fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Intern a heading path, returning its id.
#[allow(dead_code)]
fn intern(sections: &mut Vec<Section>, path: &[u8]) -> u32 {
    if path.is_empty() {
        return 0;
    }
    if let Some(found) = sections.iter().find(|s| s.path == path) {
        return found.id;
    }
    let id = sections.len() as u32;
    sections.push(Section {
        id,
        path: path.to_vec(),
    });
    id
}

/// Pack blocks into chunks.
///
/// The blocks are read in order; the chunks cover them in order. The returned
/// [`ChunkSet`] names the text arena offsets, so the caller owns the arena.
pub fn chunk(
    blocks: &[Block<'_>],
    sections: &Sections,
    ctx: &ChunkContext<'_>,
    cfg: &ChunkerConfig,
    scratch: &mut Scratch<'_>,
) -> Result<ChunkSet, ChunkError> {
    cfg.validate()?;
    let mut set = ChunkSet {
        chunks: Vec::new(),
        sections: sections.to_records(),
        text_len: 0,
    };

    let mut open = Open {
        text_offset: 0,
        prefix_len: 0,
        len: 0,
        tokens: 0,
        source_start: 0,
        source_end: 0,
        page: 0,
        sheet: 0,
        attachment_id: 0,
        section_id: 0,
        kind: SpanKind::Body,
        parts: Vec::new(),
    };
    // The overlap carried into the next chunk, and where it came from.
    let mut pending: Option<(Vec<u8>, u64)> = None;

    for block in blocks.iter() {
        let mut rest = *block;
        while !rest.text.is_empty() {
            // A hard boundary ends the chunk once it has enough tokens.
            if rest.hard && !open.is_empty() && open.tokens >= cfg.min_tokens {
                pending = Some(flush(&mut open, &mut set, cfg, scratch)?);
            }
            // The overlap carried from the last chunk is applied **before**
            // the budget is computed: a chunk that starts with an overlap
            // has less room for new content, and the budget is what keeps
            // the whole chunk inside `max_tokens`.
            if open.is_empty()
                && let Some((bytes, source)) = pending.take()
                && !bytes.is_empty()
            {
                start_chunk(
                    &mut open,
                    ctx,
                    scratch,
                    block.section_id,
                    sections.path(block.section_id),
                    rest.page,
                    rest.sheet,
                    rest.attachment_id,
                    rest.kind,
                )?;
                append_body(
                    &mut open,
                    scratch,
                    &bytes,
                    token::count_tokens(&bytes) as u16,
                    source,
                    source + bytes.len() as u64,
                )?;
            }
            if open.is_empty() {
                start_chunk(
                    &mut open,
                    ctx,
                    scratch,
                    block.section_id,
                    sections.path(block.section_id),
                    rest.page,
                    rest.sheet,
                    rest.attachment_id,
                    rest.kind,
                )?;
            }

            let budget = cfg.max_tokens.saturating_sub(open.tokens);
            if budget == 0 {
                // The chunk is full. The overlap it hands to the next one
                // is computed by the flush, not dropped here.
                pending = Some(flush(&mut open, &mut set, cfg, scratch)?);
                continue;
            }

            let cut = cut_point(rest.text, budget);
            let piece_text = &rest.text[..cut];
            let piece_tokens = token::count_tokens(piece_text) as u16;
            let source_start = rest.source_start;
            let source_end = source_start + piece_text.len() as u64;
            append_body(
                &mut open,
                scratch,
                piece_text,
                piece_tokens,
                source_start,
                source_end,
            )?;

            // The remainder of the block is not a boundary: only the first
            // piece of a block may end a chunk.
            rest.text = &rest.text[cut..];
            rest.source_start = source_end;
            rest.hard = false;
        }
    }
    if !open.is_empty() {
        flush(&mut open, &mut set, cfg, scratch)?;
    }
    set.text_len = scratch.used() as u32;
    Ok(set)
}

/// Begin a chunk: write its prefix and record where the body will go.
#[allow(clippy::too_many_arguments)]
fn start_chunk(
    open: &mut Open,
    ctx: &ChunkContext<'_>,
    scratch: &mut Scratch<'_>,
    section_id: u32,
    section_path: &[u8],
    page: u32,
    sheet: u16,
    attachment_id: u32,
    kind: SpanKind,
) -> Result<(), ChunkError> {
    let mut prefix = Vec::new();
    write_prefix(&mut prefix, ctx, section_path);

    let at = scratch.used() as u32;
    scratch.copy_in(&prefix, 1)?;
    *open = Open {
        text_offset: at,
        prefix_len: prefix.len() as u32,
        len: 0,
        tokens: 0,
        source_start: 0,
        source_end: 0,
        page,
        sheet,
        attachment_id,
        section_id,
        kind,
        parts: Vec::new(),
    };
    Ok(())
}

/// Append body bytes to the open chunk.
fn append_body(
    open: &mut Open,
    scratch: &mut Scratch<'_>,
    bytes: &[u8],
    tokens: u16,
    source_start: u64,
    source_end: u64,
) -> Result<(), ChunkError> {
    let at = open.len;
    scratch.copy_in(bytes, 1)?;
    open.parts.push(Part {
        at,
        len: bytes.len() as u32,
        tokens,
        source_start,
    });
    open.len += bytes.len() as u32;
    open.tokens += tokens;
    if open.parts.len() == 1 {
        open.source_start = source_start;
    }
    open.source_end = source_end;
    Ok(())
}

/// Write the finished chunk and prepare the overlap for the next one.
fn flush(
    open: &mut Open,
    set: &mut ChunkSet,
    cfg: &ChunkerConfig,
    scratch: &mut Scratch<'_>,
) -> Result<(Vec<u8>, u64), ChunkError> {
    let chunk = Chunk {
        ordinal: set.chunks.len() as u32,
        start_byte: open.source_start,
        end_byte: open.source_end,
        text_offset: open.text_offset,
        text_len: open.len,
        prefix_len: open.prefix_len,
        token_count: open.tokens,
        page: open.page,
        sheet: open.sheet,
        attachment_id: open.attachment_id,
        section_id: open.section_id,
        kind: open.kind,
        partial: open.tokens < cfg.min_tokens,
    };
    set.chunks.push(chunk);

    // The parts cover the body exactly: no gap, no overlap.
    debug_assert_eq!(open.parts.last().map(|p| p.at + p.len), Some(open.len));
    // And their token counts add up to the chunk's.
    debug_assert_eq!(
        open.parts.iter().map(|p| p.tokens).sum::<u16>(),
        open.tokens
    );

    // The overlap: the last `want` tokens of the body. It is cut at a
    // **token** boundary, not at a block boundary, so a chunk that ends
    // inside a long paragraph still overlaps by a sensible amount.
    //
    // It is capped so that a chunk carrying one always has room for at
    // least `min_tokens` of new content: an overlap that fills the chunk by
    // itself would make the packer spin.
    let want = cfg
        .overlap_tokens(open.tokens)
        .min(cfg.max_tokens.saturating_sub(cfg.min_tokens));
    let body_at = (open.text_offset + open.prefix_len) as usize;
    let body_len = open.len as usize;
    let (bytes, cut_at) = if want == 0 || body_len == 0 {
        (Vec::new(), 0u32)
    } else {
        let body = scratch
            .slice(body_at, body_len)
            .ok_or(ChunkError::Overflow)?;
        let spans = token::tokenize(body);
        if spans.len() <= want as usize {
            (body.to_vec(), 0u32)
        } else {
            let at = spans[spans.len() - want as usize].start as usize;
            (body[at..].to_vec(), at as u32)
        }
    };
    // Map the cut back to the source file.
    let source = open
        .parts
        .iter()
        .find(|p| p.at <= cut_at && cut_at < p.at + p.len)
        .map(|p| p.source_start + u64::from(cut_at - p.at))
        .unwrap_or(open.source_start);

    *open = Open {
        text_offset: scratch.used() as u32,
        prefix_len: 0,
        len: 0,
        tokens: 0,
        source_start: 0,
        source_end: 0,
        page: 0,
        sheet: 0,
        attachment_id: 0,
        section_id: 0,
        kind: SpanKind::Body,
        parts: Vec::new(),
    };
    Ok((bytes, source))
}

/// The largest prefix of `text` that holds at most `max_tokens` tokens and
/// ends at a line boundary if one is close enough, never inside a character.
///
/// A single token longer than the budget is emitted whole: splitting a
/// token would break the identifier it names, and an identifier is the
/// thing a technical query is looking for.
fn cut_point(text: &[u8], max_tokens: u16) -> usize {
    let spans = token::tokenize(text);
    if spans.is_empty() {
        return text.len();
    }
    let limit = (max_tokens as usize).min(spans.len());
    let mut end = spans[limit - 1].end as usize;
    // Prefer a newline at or before that point, but not so far back that
    // the piece would be empty.
    let floor = end.saturating_sub(64);
    if let Some(nl) = text[..end].iter().rposition(|&b| b == b'\n')
        && nl + 1 >= floor
        && nl + 1 > 0
    {
        end = nl + 1;
    }
    // Never cut inside a UTF-8 character.
    while end > 0 && end < text.len() && (text[end] & 0xc0) == 0x80 {
        end -= 1;
    }
    end.max(1)
}

// ---- block producers ------------------------------------------------------

/// The heading level of an ATX heading line, if the line is one.
fn atx_level(line: &[u8]) -> Option<u8> {
    let mut level = 0u8;
    while level < 6 && (level as usize) < line.len() && line[level as usize] == b'#' {
        level += 1;
    }
    if level == 0 {
        return None;
    }
    // A heading needs a space after the hashes; `#hashtag` is not one.
    if line.len() == level as usize || line[level as usize] != b' ' {
        return None;
    }
    Some(level)
}

/// The `(start, end)` byte ranges of the lines in `text`, without the line
/// terminators.
fn line_ranges(text: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < text.len() {
        if text[i] == b'\n' {
            let mut end = i;
            if end > start && text[end - 1] == b'\r' {
                end -= 1;
            }
            out.push((start, end));
            start = i + 1;
        }
        i += 1;
    }
    if start < text.len() {
        out.push((start, text.len()));
    }
    out
}

/// Split Markdown into blocks at headings, keeping the heading hierarchy.
///
/// Each block is one heading and the text under it, and the block's
/// `section_id` names the hierarchy it sits under (`Guide > Samba > Mounting`)
/// in the caller's [`Sections`] table. The heading text is part of the block,
/// so a chunk carries its own title.
pub fn markdown_blocks<'a>(
    text: &'a [u8],
    source_start: u64,
    sections: &mut Sections,
) -> Vec<Block<'a>> {
    let mut out: Vec<Block<'a>> = Vec::new();
    // The heading stack: `(level, title)`.
    let mut stack: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut path: Vec<u8> = Vec::new();
    let mut section_start = 0usize;

    for &(ls, le) in line_ranges(text).iter() {
        let line = &text[ls..le];
        let Some(level) = atx_level(line) else {
            continue;
        };
        // Close the previous section.
        if section_start < ls {
            let body = &text[section_start..ls];
            if !body.iter().all(|b| b.is_ascii_whitespace()) {
                let section_id = sections.intern(&path);
                out.push(Block {
                    text: body,
                    source_start: source_start + section_start as u64,
                    section_id,
                    hard: true,
                    page: 0,
                    sheet: 0,
                    attachment_id: 0,
                    kind: SpanKind::Heading,
                });
            }
        }
        // Update the hierarchy.
        while stack.last().is_some_and(|(l, _)| *l >= level) {
            stack.pop();
        }
        let title = &text[ls + level as usize + 1..le];
        stack.push((level, title.to_vec()));
        path.clear();
        for (_, t) in &stack {
            if !path.is_empty() {
                path.extend_from_slice(b" > ");
            }
            path.extend_from_slice(t);
        }
        section_start = ls;
    }
    if section_start < text.len() {
        let body = &text[section_start..];
        if !body.iter().all(|b| b.is_ascii_whitespace()) {
            let section_id = sections.intern(&path);
            out.push(Block {
                text: body,
                source_start: source_start + section_start as u64,
                section_id,
                hard: true,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                kind: SpanKind::Heading,
            });
        }
    }
    out
}

/// Split prose into blocks at blank lines.
pub fn text_blocks<'a>(text: &'a [u8], source_start: u64) -> Vec<Block<'a>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for &(ls, le) in line_ranges(text).iter() {
        if !text[ls..le].iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        // A blank line ends the paragraph.
        if start < ls {
            out.push(Block {
                text: &text[start..ls],
                source_start: source_start + start as u64,
                section_id: 0,
                hard: true,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                kind: SpanKind::Body,
            });
        }
        start = le + 1;
    }
    if start < text.len() {
        let tail = &text[start..];
        if !tail.iter().all(|b| b.is_ascii_whitespace()) {
            out.push(Block {
                text: tail,
                source_start: source_start + start as u64,
                section_id: 0,
                hard: true,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                kind: SpanKind::Body,
            });
        }
    }
    out
}

/// The keywords that start a definition in the languages the tree reads.
const DEFINITION_KEYWORDS: &[&[u8]] = &[
    b"fn",
    b"func",
    b"function",
    b"class",
    b"struct",
    b"enum",
    b"trait",
    b"impl",
    b"interface",
    b"module",
    b"package",
    b"namespace",
    b"type",
    b"def",
    b"object",
    b"pub",
    b"public",
    b"private",
    b"protected",
    b"static",
    b"async",
    b"export",
    b"sub",
    b"proc",
    b"method",
    b"constructor",
];

/// Whether a line starts a definition, by keyword or by a brace at column 0.
fn starts_definition(line: &[u8], next: Option<&[u8]>) -> bool {
    // A definition starts at column 0. An indented line is a continuation.
    if line.is_empty() || line[0] == b' ' || line[0] == b'\t' {
        return false;
    }
    let word_end = line
        .iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .unwrap_or(line.len());
    let word = &line[..word_end];
    if DEFINITION_KEYWORDS.contains(&word) {
        return true;
    }
    // A column-0 line followed by a line that opens a block.
    if let Some(n) = next {
        let trimmed: Vec<u8> = n
            .iter()
            .copied()
            .skip_while(|b| b.is_ascii_whitespace())
            .collect();
        if trimmed.first() == Some(&b'{') {
            return true;
        }
    }
    false
}

/// Split code into blocks at definition boundaries.
///
/// The rule is deliberately language-agnostic: a column-0 line that begins
/// with a definition keyword, or that opens a block on the next line. The
/// adapters know the real grammar; this is the fallback that works on the
/// bytes alone.
pub fn code_blocks<'a>(text: &'a [u8], source_start: u64) -> Vec<Block<'a>> {
    let lines = line_ranges(text);
    let mut out = Vec::new();
    let mut start = 0usize;
    for i in 0..lines.len() {
        let (ls, le) = lines[i];
        if ls == start {
            continue;
        }
        let line = &text[ls..le];
        let next = lines.get(i + 1).map(|&(ns, ne)| &text[ns..ne]);
        if starts_definition(line, next) && start < ls {
            out.push(Block {
                text: &text[start..ls],
                source_start: source_start + start as u64,
                section_id: 0,
                hard: true,
                page: 0,
                sheet: 0,
                attachment_id: 0,
                kind: SpanKind::Code,
            });
            start = ls;
        }
    }
    if start < text.len() {
        out.push(Block {
            text: &text[start..],
            source_start: source_start + start as u64,
            section_id: 0,
            hard: true,
            page: 0,
            sheet: 0,
            attachment_id: 0,
            kind: SpanKind::Code,
        });
    }
    out
}

fn align_utf8_floor(bytes: &[u8], mut idx: usize) -> usize {
    idx = idx.min(bytes.len());
    while idx > 0 && idx < bytes.len() && (bytes[idx] & 0xC0) == 0x80 {
        idx -= 1;
    }
    idx
}

fn align_utf8_ceil(bytes: &[u8], mut idx: usize) -> usize {
    idx = idx.min(bytes.len());
    while idx < bytes.len() && (bytes[idx] & 0xC0) == 0x80 {
        idx += 1;
    }
    idx
}

/// Parent-Child sub-window splitter for embedding models whose token window is smaller
/// than the storage chunk (`max_tokens`). Returns `(start_byte, end_byte)` UTF-8 spans
/// covering the full `parent_text` with overlap so tail content is never lost to truncation.
pub fn split_for_embedding(
    parent_text: &[u8],
    max_tokens: u16,
    overlap_q8: u8,
) -> Vec<(usize, usize)> {
    let limit = usize::from(max_tokens.max(1));
    if parent_text.is_empty() {
        return Vec::new();
    }
    let spans = token::tokenize(parent_text);
    if spans.len() <= limit {
        return vec![(0, parent_text.len())];
    }

    let overlap_toks = ((limit * usize::from(overlap_q8)) / 256).min(limit / 2);
    let mut windows = Vec::new();
    let mut start_tok = 0usize;

    while start_tok < spans.len() {
        let hard_end_tok = (start_tok + limit).min(spans.len());
        let mut end_tok = hard_end_tok;

        // Prefer natural paragraph/sentence breaks inside the trailing 25% of the window.
        if hard_end_tok < spans.len() {
            let search_floor = start_tok + (limit * 3) / 4;
            for candidate_tok in (search_floor.max(start_tok + 1)..=hard_end_tok).rev() {
                if candidate_tok >= spans.len() {
                    break;
                }
                let gap_start = spans[candidate_tok - 1].end as usize;
                let gap_end = spans[candidate_tok].start as usize;
                if gap_end <= parent_text.len() && gap_start < gap_end {
                    let gap = &parent_text[gap_start..gap_end];
                    if gap.windows(2).any(|w| w == b"\n\n")
                        || gap.contains(&b'\n')
                        || gap.contains(&b'.')
                        || gap.contains(&b'!')
                        || gap.contains(&b'?')
                    {
                        end_tok = candidate_tok;
                        break;
                    }
                }
            }
        }

        let start_byte = if start_tok == 0 {
            0
        } else {
            align_utf8_floor(parent_text, spans[start_tok].start as usize)
        };
        let end_byte = if end_tok == spans.len() {
            parent_text.len()
        } else {
            align_utf8_ceil(parent_text, spans[end_tok - 1].end as usize)
        };
        if start_byte < end_byte {
            windows.push((start_byte, end_byte));
        }

        if end_tok == spans.len() {
            break;
        }
        let next_start = end_tok.saturating_sub(overlap_toks).max(start_tok + 1);
        start_tok = next_start;
    }

    if windows.is_empty() {
        vec![(0, parent_text.len())]
    } else {
        windows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec;

    fn ctx_empty() -> ChunkContext<'static> {
        ChunkContext::default()
    }

    /// Run a chunking pass into `buf` and hand back the result.
    fn run(
        blocks: &[Block<'_>],
        sections: &Sections,
        ctx: &ChunkContext<'_>,
        cfg: &ChunkerConfig,
        buf: &mut [u8],
    ) -> ChunkSet {
        let mut scratch = Scratch::new(buf);
        chunk(blocks, sections, ctx, cfg, &mut scratch).unwrap()
    }

    #[test]
    fn a_small_document_produces_one_chunk_with_its_prefix() {
        let text = b"alpha beta gamma delta epsilon zeta eta theta iota kappa";
        let blocks = text_blocks(text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 4096];
        let ctx = ChunkContext {
            file: b"/home/user/notes/samba.md",
            project: b"homelab",
            modified_unix: 1_789_344_000,
            language: b"markdown",
        };
        let cfg = ChunkerConfig::for_kind(ContentKind::PlainText);
        let set = run(&blocks, &sections, &ctx, &cfg, &mut buf);
        assert_eq!(set.chunks.len(), 1);
        let c = set.chunks[0];
        assert!(c.prefix_len > 0);
        assert!(c.text_len > 0);
        assert_eq!(c.start_byte, 0);
        assert_eq!(c.end_byte, text.len() as u64);
        let stored =
            &buf[c.text_offset as usize..(c.text_offset + c.prefix_len + c.text_len) as usize];
        assert!(stored.starts_with(b"file: /home/user/notes/samba.md\n"));
        assert!(String::from_utf8_lossy(stored).contains("modified: 2026-09-14"));
        assert!(stored.ends_with(text));
    }

    #[test]
    fn the_prefix_is_excluded_from_the_body_length() {
        let text = b"alpha beta gamma";
        let blocks = text_blocks(text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 4096];
        let ctx = ChunkContext {
            file: b"/a/b.md",
            ..Default::default()
        };
        let set = run(
            &blocks,
            &sections,
            &ctx,
            &ChunkerConfig::default(),
            &mut buf,
        );
        let c = set.chunks[0];
        assert_eq!(c.text_len as usize, text.len());
        assert!(c.prefix_len > 0);
    }

    #[test]
    fn the_prefix_is_byte_stable() {
        let ctx = ChunkContext {
            file: b"/a/b.md",
            project: b"p",
            modified_unix: 1_789_344_000,
            language: b"markdown",
        };
        let mut a = Vec::new();
        let mut b = Vec::new();
        write_prefix(&mut a, &ctx, b"Section");
        write_prefix(&mut b, &ctx, b"Section");
        assert_eq!(a, b);
    }

    #[test]
    fn the_date_is_rendered_as_a_civil_date() {
        // 2026-09-14T00:00:00Z is 1789084800 seconds since the epoch.
        let ctx = ChunkContext {
            file: b"x",
            modified_unix: 1_789_344_000,
            ..Default::default()
        };
        let mut out = Vec::new();
        write_prefix(&mut out, &ctx, b"");
        assert!(String::from_utf8_lossy(&out).contains("modified: 2026-09-14"));
    }

    #[test]
    fn chunks_run_forward_and_end_at_the_end_of_the_source() {
        let text = b"one two three four five six seven eight nine ten eleven twelve";
        let blocks = text_blocks(text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 8192];
        let cfg = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 2,
            max_tokens: 4,
            overlap_q8: 51,
        };
        let set = run(&blocks, &sections, &ctx_empty(), &cfg, &mut buf);
        assert!(set.chunks.len() > 1);
        for w in set.chunks.windows(2) {
            assert!(w[1].start_byte >= w[0].start_byte);
            assert!(w[1].end_byte >= w[0].end_byte);
        }
        let last = set.chunks.last().unwrap();
        assert_eq!(last.end_byte, text.len() as u64);
    }

    #[test]
    fn an_oversized_block_is_split_and_nothing_is_lost() {
        let text: Vec<u8> = (0..400u32)
            .flat_map(|i| format!("line{i} of the sample text\n").into_bytes())
            .collect();
        let blocks = text_blocks(&text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 1 << 16];
        let cfg = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 20,
            max_tokens: 40,
            overlap_q8: 51,
        };
        let set = run(&blocks, &sections, &ctx_empty(), &cfg, &mut buf);
        assert!(set.chunks.len() > 1);
        let last = set.chunks.last().unwrap();
        assert_eq!(last.end_byte, text.len() as u64);
    }

    #[test]
    fn a_chunk_never_exceeds_the_maximum() {
        let text = b"alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu";
        let blocks = text_blocks(text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 8192];
        let cfg = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 2,
            max_tokens: 5,
            overlap_q8: 51,
        };
        let set = run(&blocks, &sections, &ctx_empty(), &cfg, &mut buf);
        for c in &set.chunks {
            assert!(c.token_count <= cfg.max_tokens, "{c:?}");
        }
    }

    #[test]
    fn the_overlap_repeats_bytes_between_neighbours() {
        let text = b"one two three four five six seven eight nine ten eleven twelve thirteen";
        let blocks = text_blocks(text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 8192];
        let cfg = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 2,
            max_tokens: 4,
            overlap_q8: 64,
        };
        let set = run(&blocks, &sections, &ctx_empty(), &cfg, &mut buf);
        assert!(set.chunks.len() > 1);
        // The second chunk starts before the first one ends: that is the
        // overlap, and it is the only reason a chunk may start earlier.
        let first = set.chunks[0];
        let second = set.chunks[1];
        assert!(second.start_byte < first.end_byte);
    }

    #[test]
    fn markdown_blocks_keep_the_heading_hierarchy() {
        let text = b"# Guide\nintro\n## Samba\nmounting notes\n## Windows\nshares";
        let mut sections = Sections::new();
        let blocks = markdown_blocks(text, 0, &mut sections);
        assert!(!blocks.is_empty());
        let samba = blocks
            .iter()
            .find(|b| b.text.windows(5).any(|w| w == b"Samba"))
            .unwrap();
        let path = String::from_utf8_lossy(sections.path(samba.section_id));
        assert!(path.contains("Guide"), "{path}");
        assert!(path.contains("Samba"), "{path}");
    }

    #[test]
    fn a_hash_without_a_space_is_not_a_heading() {
        let text = b"#nothashheading\nplain text";
        let mut sections = Sections::new();
        let blocks = markdown_blocks(text, 0, &mut sections);
        assert_eq!(blocks.len(), 1);
    }

    #[test]
    fn code_blocks_split_at_definitions() {
        let text = b"use std::io;\n\nfn first() {\n    body\n}\n\nfn second() {\n    body\n}\n";
        let blocks = code_blocks(text, 0);
        assert!(blocks.len() >= 2);
        assert!(blocks[0].text.windows(3).any(|w| w == b"use"));
    }

    #[test]
    fn a_bad_configuration_is_refused() {
        let bad_overlap = ChunkerConfig {
            overlap_q8: 200,
            ..Default::default()
        };
        assert!(bad_overlap.validate().is_err());
        let bad_min = ChunkerConfig {
            min_tokens: 0,
            ..Default::default()
        };
        assert!(bad_min.validate().is_err());
        let bad_range = ChunkerConfig {
            min_tokens: 900,
            max_tokens: 100,
            ..Default::default()
        };
        assert!(bad_range.validate().is_err());
    }

    #[test]
    fn an_empty_document_produces_no_chunks() {
        let blocks = text_blocks(b"   \n  \n", 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 256];
        let set = run(
            &blocks,
            &sections,
            &ctx_empty(),
            &ChunkerConfig::default(),
            &mut buf,
        );
        assert!(set.chunks.is_empty());
    }

    #[test]
    fn sections_are_interned() {
        let text = b"# A\nx\n# B\ny\n# A\nz\n";
        let mut sections = Sections::new();
        let blocks = markdown_blocks(text, 0, &mut sections);
        let mut buf = vec![0u8; 4096];
        let set = run(
            &blocks,
            &sections,
            &ctx_empty(),
            &ChunkerConfig::default(),
            &mut buf,
        );
        let a_count = set.sections.iter().filter(|s| s.path == b"A").count();
        assert_eq!(a_count, 1, "{:?}", set.sections);
    }

    #[test]
    fn every_chunk_maps_back_to_its_source_bytes() {
        let text: Vec<u8> = (0..200u32)
            .flat_map(|i| format!("paragraph {i} with a few words in it\n").into_bytes())
            .collect();
        let blocks = text_blocks(&text, 0);
        let sections = Sections::new();
        let mut buf = vec![0u8; 1 << 16];
        let cfg = ChunkerConfig {
            kind: ContentKind::PlainText,
            min_tokens: 8,
            max_tokens: 20,
            overlap_q8: 51,
        };
        let set = run(&blocks, &sections, &ctx_empty(), &cfg, &mut buf);
        for c in &set.chunks {
            assert!(c.end_byte <= text.len() as u64);
            assert!(c.start_byte <= c.end_byte);
        }
    }

    #[test]
    fn model_aligned_config_respects_small_and_large_windows() {
        let mini = ChunkerConfig::for_model(ContentKind::PlainText, 256);
        assert!(mini.validate().is_ok());
        assert_eq!(mini.max_tokens, 204);
        assert_eq!(mini.min_tokens, 102);

        let e5 = ChunkerConfig::for_model(ContentKind::PlainText, 512);
        assert!(e5.validate().is_ok());
        assert_eq!(e5.max_tokens, 409);

        let long_ctx = ChunkerConfig::for_model(ContentKind::PlainText, 8192);
        assert!(long_ctx.validate().is_ok());
        assert_eq!(long_ctx.max_tokens, ContentKind::PlainText.token_range().1);
    }

    #[test]
    fn split_for_embedding_covers_tail_tokens_and_preserves_utf8() {
        let short = b"texto curto em portugues";
        assert_eq!(split_for_embedding(short, 64, 56), vec![(0, short.len())]);

        let mut pt_doc = Vec::new();
        for i in 0..24u32 {
            pt_doc.extend_from_slice(
                format!("Paragrafo {i}: replicacao distribuida com criptografia e autenticacao local.\n\n")
                    .as_bytes(),
            );
        }
        // Append accented Portuguese sentence right at the tail.
        pt_doc.extend_from_slice("Conclusao final: restauracao garantida em producao.".as_bytes());
        let spans = split_for_embedding(&pt_doc, 48, 56);
        assert!(spans.len() >= 3);
        assert_eq!(spans.first().unwrap().0, 0);
        assert_eq!(spans.last().unwrap().1, pt_doc.len());
        for (idx, &(s, e)) in spans.iter().enumerate() {
            assert!(s < e);
            let slice = &pt_doc[s..e];
            assert!(core::str::from_utf8(slice).is_ok());
            assert!(token::count_tokens(slice) <= 48);
            if idx > 0 {
                assert!(s > spans[idx - 1].0);
            }
        }
    }
}
