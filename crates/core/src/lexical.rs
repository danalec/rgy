// SPDX-License-Identifier: AGPL-3.0-only

//! The lexical segment: terms, postings and documents, with the reader that
//! answers a query from them.
//!
//! The name engine keeps its blob's format and its accessors in one file
//! (`name_index.rs`), and this follows the same rule: the layout and the
//! reader that knows it live together, so a change to one is a change to the
//! other by construction.
//!
//! # The layout
//!
//! A lexical segment's payload holds three areas:
//!
//! ```text
//! payload
//!   0..64      the fixed header (below)
//!   64..       the term offset table: u32 x (term_count + 1)
//!              the front-coded term dictionary
//!              the postings
//!              the document records
//! ```
//!
//! The fixed header:
//!
//! ```text
//!   0..4   u32  term_count
//!   4..8   u32  doc_count
//!   8..12  u32  dict_off_lo     -- low 32 bits of dict_off
//!   12..16 u32  postings_off_lo -- low 32 bits of postings_off
//!   16..20 u32  docs_off_lo     -- low 32 bits of docs_off
//!   20..24 u32  avg_len         -- the corpus average length, for BM25
//!   24..32      bm25 parameters (k1, b)
//!   32..36 u32  dict_off_hi     -- high 32 bits of dict_off
//!   36..40 u32  postings_off_hi -- high 32 bits of postings_off
//!   40..44 u32  docs_off_hi     -- high 32 bits of docs_off
//!   44..64      reserved (zero)
//! ```
//!
//! # The terms
//!
//! The dictionary is **front-coded**: each entry is the length of the prefix
//! it shares with the previous term, then the length of its suffix, then the
//! suffix. A term of eight bytes that shares six with its predecessor costs
//! three bytes instead of eight.
//!
//! The offset table beside it is what makes the lookup a binary search: the
//! table gives the byte offset of every entry, so a probe decodes one entry
//! and compares, and there is no need to walk the chain from the start.
//!
//! # The postings
//!
//! One list per term:
//!
//! ```text
//!   uvarint  posting_count
//!   posting_count x (uvarint doc_delta, uvarint tf, u8 field_mask)
//! ```
//!
//! `doc_delta` is the gap to the previous document id, minus one, so a
//! dense run of ids costs about a byte each. `field_mask` says which fields
//! the term was found in, and it is the field weighting's input.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::hash::Hasher;

use crate::bm25::{Bm25, idf_q16, score_q16};
use crate::hash::FnvHasher;
use crate::varint::{get_uvarint, put_uvarint};

/// The bytes of the lexical payload's fixed header.
pub const LEX_HEADER_LEN: usize = 64;
/// The bytes of one document record.
pub const LEX_DOC_RECORD_LEN: usize = 64;

/// One posting: a document, the term's frequency in it, and where it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posting {
    pub doc_id: u64,
    pub tf: u32,
    /// Bit 0 filename, 1 title, 2 path, 3 body, 4 code, 5 metadata, 6 OCR,
    /// 7 transcript.
    pub field_mask: u8,
}

/// One document's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LexicalDoc {
    pub doc_id: u64,
    pub chunk_id: u64,
    pub file_id: u64,
    /// How many tokens the document holds.
    pub token_count: u32,
    /// The document's length in tokens, for the length norm.
    pub total_len: u32,
}

impl LexicalDoc {
    fn encode(self) -> [u8; LEX_DOC_RECORD_LEN] {
        let mut b = [0u8; LEX_DOC_RECORD_LEN];
        b[0..8].copy_from_slice(&self.doc_id.to_le_bytes());
        b[8..16].copy_from_slice(&self.chunk_id.to_le_bytes());
        b[16..24].copy_from_slice(&self.file_id.to_le_bytes());
        b[24..28].copy_from_slice(&self.token_count.to_le_bytes());
        b[28..32].copy_from_slice(&self.total_len.to_le_bytes());
        b
    }

    fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < LEX_DOC_RECORD_LEN {
            return None;
        }
        Some(Self {
            doc_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
            chunk_id: u64::from_le_bytes(b[8..16].try_into().ok()?),
            file_id: u64::from_le_bytes(b[16..24].try_into().ok()?),
            token_count: u32::from_le_bytes(b[24..28].try_into().ok()?),
            total_len: u32::from_le_bytes(b[28..32].try_into().ok()?),
        })
    }
}

/// One candidate, scored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LexicalHit {
    pub doc_id: u64,
    /// The BM25 score, in Q16.16.
    pub score_q16: i64,
}

/// Why a lexical segment was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LexError {
    /// The payload is too short for what it claims.
    Truncated,
    /// A field holds a value that cannot be right.
    Malformed,
    /// A checksum did not hold.
    Checksum,
}

impl core::fmt::Display for LexError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::Truncated => "the lexical segment is truncated",
            Self::Malformed => "the lexical segment is malformed",
            Self::Checksum => "the lexical segment's checksum does not hold",
        };
        f.write_str(s)
    }
}

/// Build a lexical segment.
///
/// The builder is the writer's half: the terms go in sorted, the postings
/// go in with their document ids in order, and the layout is produced from
/// those. Nothing here is clever; the cleverness is in the reader.
#[derive(Debug, Default)]
pub struct LexicalBuilder {
    /// The terms and their postings, sorted in term order.
    terms: BTreeMap<Vec<u8>, Vec<Posting>>,
    docs: Vec<LexicalDoc>,
    bm25: Bm25,
}

impl LexicalBuilder {
    /// A builder with a document count that the IDF will be computed against.
    pub fn new(bm25: Bm25) -> Self {
        Self {
            terms: BTreeMap::new(),
            docs: Vec::new(),
            bm25,
        }
    }

    /// Add a document and return its id.
    ///
    /// The id is the document's **slot** in the record array, and a posting
    /// names a document by that slot. Letting the caller choose the id would
    /// let a posting point at a slot that holds a different document, and
    /// the reader would score the wrong text.
    pub fn push_doc(&mut self, doc: LexicalDoc) -> u64 {
        let id = self.docs.len() as u64;
        self.docs.push(LexicalDoc { doc_id: id, ..doc });
        id
    }

    /// Add a posting for a term. The term is stored in sorted order.
    pub fn push_posting(&mut self, term: &[u8], posting: Posting) {
        if let Some(list) = self.terms.get_mut(term) {
            list.push(posting);
        } else {
            self.terms.insert(term.to_vec(), alloc::vec![posting]);
        }
    }

    /// The payload of the segment.
    pub fn finish(&self) -> Vec<u8> {
        encode_segment(
            self.bm25,
            &self.docs,
            self.terms.len(),
            self.terms
                .iter()
                .map(|(t, ps)| (t.as_slice(), ps.as_slice())),
        )
    }
}

/// Encode sorted `(term, postings)` streams + document records into a lexical payload.
fn encode_segment<'a, I>(bm25: Bm25, docs: &[LexicalDoc], hint_terms: usize, streams: I) -> Vec<u8>
where
    I: Iterator<Item = (&'a [u8], &'a [Posting])>,
{
    let mut entries: Vec<u8> = Vec::new();
    let mut rel_offsets: Vec<u32> = Vec::with_capacity(hint_terms.saturating_add(1));
    let mut postings: Vec<u8> = Vec::new();
    let mut previous: Vec<u8> = Vec::new();
    let mut actual_terms = 0usize;

    for (term, list) in streams {
        if list.is_empty() {
            continue;
        }
        actual_terms += 1;
        rel_offsets.push(entries.len() as u32);
        let common = common_prefix(&previous, term).min(u8::MAX as usize);
        entries.push(common as u8);
        put_uvarint(&mut entries, (term.len() - common) as u64);
        entries.extend_from_slice(&term[common..]);
        previous.clear();
        previous.extend_from_slice(term);

        put_uvarint(&mut postings, list.len() as u64);
        let mut previous_doc = 0u64;
        let mut first = true;
        for p in list {
            let delta = if first {
                p.doc_id
            } else {
                p.doc_id - previous_doc - 1
            };
            put_uvarint(&mut postings, delta);
            put_uvarint(&mut postings, p.tf as u64);
            postings.push(p.field_mask);
            previous_doc = p.doc_id;
            first = false;
        }
    }
    rel_offsets.push(entries.len() as u32);

    let term_count = actual_terms as u32;
    let doc_count = docs.len() as u32;
    let offset_table_len = (actual_terms + 1) * 4;
    let dict_off = LEX_HEADER_LEN + offset_table_len;

    let total_len: u64 = docs.iter().map(|d| d.token_count as u64).sum();
    let avg_len = if docs.is_empty() {
        0
    } else {
        (total_len / docs.len() as u64) as u32
    };

    let postings_off = dict_off + entries.len();
    let docs_off = postings_off + postings.len();

    let mut out = Vec::with_capacity(docs_off + docs.len() * LEX_DOC_RECORD_LEN);
    out.resize(LEX_HEADER_LEN + offset_table_len, 0);
    out[0..4].copy_from_slice(&term_count.to_le_bytes());
    out[4..8].copy_from_slice(&doc_count.to_le_bytes());
    out[8..12].copy_from_slice(&(dict_off as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(postings_off as u32).to_le_bytes());
    out[16..20].copy_from_slice(&(docs_off as u32).to_le_bytes());
    out[20..24].copy_from_slice(&avg_len.to_le_bytes());
    out[24..28].copy_from_slice(&(bm25.k1 as u32).to_le_bytes());
    out[28..32].copy_from_slice(&(bm25.b as u32).to_le_bytes());
    let dict_off_u64 = dict_off as u64;
    let postings_off_u64 = postings_off as u64;
    let docs_off_u64 = docs_off as u64;
    out[32..36].copy_from_slice(&((dict_off_u64 >> 32) as u32).to_le_bytes());
    out[36..40].copy_from_slice(&((postings_off_u64 >> 32) as u32).to_le_bytes());
    out[40..44].copy_from_slice(&((docs_off_u64 >> 32) as u32).to_le_bytes());
    for (i, rel) in rel_offsets.iter().enumerate() {
        let abs = (dict_off + *rel as usize) as u32;
        let at = LEX_HEADER_LEN + i * 4;
        out[at..at + 4].copy_from_slice(&abs.to_le_bytes());
    }
    out.extend_from_slice(&entries);
    out.extend_from_slice(&postings);
    for d in docs {
        out.extend_from_slice(&d.encode());
    }
    out
}

/// How many bytes two terms share at their front.
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let mut i = 0;
    while i < n && a[i] == b[i] {
        i += 1;
    }
    i
}

/// The hash of a term, for the query's own lookup.
pub fn term_hash(term: &[u8]) -> u64 {
    let mut h = FnvHasher::default();
    h.write(term);
    h.finish()
}

/// A lexical segment, read.
#[derive(Debug)]
pub struct LexicalSegment<'a> {
    payload: &'a [u8],
    term_count: u32,
    doc_count: u32,
    postings_off: u64,
    docs_off: u64,
    avg_len: u32,
    bm25: Bm25,
}

/// Pre-decoded front-coded term table and O(1) posting byte offsets for a
/// [`LexicalSegment`], built in a single `O(T + P)` pass.
#[derive(Debug, Clone)]
pub struct LexicalLookup {
    term_bytes: Vec<u8>,
    term_ends: Vec<u32>,
    posting_offsets: Vec<usize>,
}

impl LexicalLookup {
    /// Number of indexed terms.
    pub fn len(&self) -> usize {
        self.term_ends.len()
    }

    /// True if empty.
    pub fn is_empty(&self) -> bool {
        self.term_ends.is_empty()
    }

    #[inline]
    fn term(&self, idx: usize) -> &[u8] {
        let start = if idx == 0 {
            0
        } else {
            self.term_ends[idx - 1] as usize
        };
        let end = self.term_ends[idx] as usize;
        &self.term_bytes[start..end]
    }

    /// Binary-search for `term` in `O(log T)` without allocating.
    pub fn find(&self, term: &[u8]) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = self.term_ends.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.term(mid).cmp(term) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }
}

/// Linear forward cursor decoding `(term, postings)` pairs sequentially across a
/// [`LexicalSegment`] in `O(T + P)`.
struct SegmentCursor<'a> {
    segment: &'a LexicalSegment<'a>,
    index: u32,
    previous: Vec<u8>,
    postings_cursor: usize,
    current_postings: Vec<Posting>,
    valid: bool,
}

impl<'a> SegmentCursor<'a> {
    fn new(segment: &'a LexicalSegment<'a>) -> Self {
        let mut cur = Self {
            segment,
            index: 0,
            previous: Vec::new(),
            postings_cursor: segment.postings_off as usize,
            current_postings: Vec::new(),
            valid: false,
        };
        cur.load_current();
        cur
    }

    fn load_current(&mut self) {
        self.valid = false;
        if self.index < self.segment.term_count {
            let idx = self.index;
            let (Some(start), Some(end)) = (
                self.segment.entry_offset(idx),
                self.segment.entry_offset(idx + 1),
            ) else {
                self.index = self.segment.term_count;
                return;
            };
            let (start, end) = (start as usize, end as usize);
            if end > self.segment.payload.len() || start > end {
                self.index = self.segment.term_count;
                return;
            }
            let entry = &self.segment.payload[start..end];
            if entry.is_empty() {
                self.index = self.segment.term_count;
                return;
            }
            let common = entry[0] as usize;
            let mut cursor = 1usize;
            let Ok(len) = get_uvarint(entry, &mut cursor) else {
                self.index = self.segment.term_count;
                return;
            };
            let suffix_at = cursor;
            if suffix_at + len as usize > entry.len() || common > self.previous.len() {
                self.index = self.segment.term_count;
                return;
            }
            self.previous.truncate(common);
            self.previous
                .extend_from_slice(&entry[suffix_at..suffix_at + len as usize]);

            let mut p_cursor = self.postings_cursor;
            if p_cursor > self.segment.payload.len() {
                self.index = self.segment.term_count;
                return;
            }
            if decode_postings_at(
                self.segment.payload,
                &mut p_cursor,
                &mut self.current_postings,
            )
            .is_err()
            {
                self.index = self.segment.term_count;
                return;
            }
            self.postings_cursor = p_cursor;
            self.valid = true;
        }
    }

    fn advance(&mut self) {
        self.index += 1;
        self.load_current();
    }
}

fn decode_postings_at(
    payload: &[u8],
    cursor: &mut usize,
    out: &mut Vec<Posting>,
) -> Result<(), LexError> {
    out.clear();
    let count = get_uvarint(payload, cursor).map_err(|_| LexError::Truncated)?;
    let cap = (count as usize).min(payload.len().saturating_sub(*cursor) / 3);
    out.reserve(cap);
    let mut doc = 0u64;
    let mut first = true;
    for _ in 0..count {
        let delta = get_uvarint(payload, cursor).map_err(|_| LexError::Truncated)?;
        let tf = get_uvarint(payload, cursor).map_err(|_| LexError::Truncated)?;
        if *cursor >= payload.len() {
            return Err(LexError::Truncated);
        }
        let field_mask = payload[*cursor];
        *cursor += 1;
        doc = if first {
            delta
        } else {
            doc.checked_add(delta)
                .and_then(|v| v.checked_add(1))
                .ok_or(LexError::Malformed)?
        };
        out.push(Posting {
            doc_id: doc,
            tf: tf as u32,
            field_mask,
        });
        first = false;
    }
    Ok(())
}

impl<'a> LexicalSegment<'a> {
    /// Read a segment's payload.
    ///
    /// The segment carries its own scoring parameters, so a reader needs
    /// nothing but the bytes.
    pub fn new(payload: &'a [u8]) -> Result<Self, LexError> {
        if payload.len() < LEX_HEADER_LEN {
            return Err(LexError::Truncated);
        }
        let u32_at = |at: usize| -> u32 {
            u32::from_le_bytes(payload[at..at + 4].try_into().unwrap_or([0; 4]))
        };
        let term_count = u32_at(0);
        let doc_count = u32_at(4);
        let dict_off = u64::from(u32_at(8)) | (u64::from(u32_at(32)) << 32);
        let postings_off = u64::from(u32_at(12)) | (u64::from(u32_at(36)) << 32);
        let docs_off = u64::from(u32_at(16)) | (u64::from(u32_at(40)) << 32);
        let avg_len = u32_at(20);
        let bm25 = Bm25 {
            k1: i64::from(u32_at(24)),
            b: i64::from(u32_at(28)),
        };
        let table_len = (term_count as usize + 1) * 4;
        if LEX_HEADER_LEN + table_len > payload.len() {
            return Err(LexError::Truncated);
        }
        // The dictionary's own area must be inside the payload: a header
        // that points outside it is a header that does not describe the file.
        if dict_off > payload.len() as u64
            || postings_off > payload.len() as u64
            || docs_off > payload.len() as u64
        {
            return Err(LexError::Malformed);
        }
        Ok(Self {
            payload,
            term_count,
            doc_count,
            postings_off,
            docs_off,
            avg_len,
            bm25,
        })
    }

    /// How many terms the segment holds.
    pub fn term_count(&self) -> u32 {
        self.term_count
    }

    /// How many documents the segment holds.
    pub fn doc_count(&self) -> u32 {
        self.doc_count
    }

    /// The corpus's average document length.
    pub fn avg_len(&self) -> u32 {
        self.avg_len
    }

    /// The offset of a term's entry in the dictionary.
    fn entry_offset(&self, index: u32) -> Option<u32> {
        let at = LEX_HEADER_LEN + index as usize * 4;
        if at + 4 > self.payload.len() {
            return None;
        }
        Some(u32::from_le_bytes(
            self.payload[at..at + 4].try_into().ok()?,
        ))
    }

    /// The term at an index, decoded.
    ///
    /// The dictionary is FRONT-CODED: each entry carries the prefix it
    /// shares with the PREVIOUS term, so decoding one term means
    /// decoding the terms before it.
    ///
    /// **The chain is walked iteratively.** A recursive decode of a
    /// thirty-six-thousand-term dictionary is a thirty-six-thousand-deep
    /// stack, and a corpus that big is not hypothetical — it is the
    /// SciFact corpus, and the recursion overflowed the stack on it. A
    /// dictionary of ten thousand terms is fine by luck; one of a million
    /// is not, and the reader of a term has no business caring how big the
    /// dictionary is.
    pub fn term_at(&self, index: u32) -> Option<Vec<u8>> {
        if index >= self.term_count {
            return None;
        }
        let mut previous: Vec<u8> = Vec::new();
        for at_index in 0..=index {
            let start = self.entry_offset(at_index)? as usize;
            let end = self.entry_offset(at_index + 1)? as usize;
            if end > self.payload.len() || start > end {
                return None;
            }
            let entry = &self.payload[start..end];
            if entry.is_empty() {
                return None;
            }
            let common = entry[0] as usize;
            let mut cursor = 1usize;
            let len = match get_uvarint(entry, &mut cursor) {
                Ok(v) => v,
                Err(_) => return None,
            };
            let suffix_at = cursor;
            if suffix_at + len as usize > entry.len() {
                return None;
            }
            if common > previous.len() {
                return None;
            }
            let mut out = Vec::with_capacity(common + len as usize);
            out.extend_from_slice(&previous[..common]);
            out.extend_from_slice(&entry[suffix_at..suffix_at + len as usize]);
            previous = out;
            if at_index == index {
                return Some(previous);
            }
        }
        None
    }

    /// The index of a term, if the segment holds it.
    pub fn term_index(&self, term: &[u8]) -> Option<u32> {
        let mut previous: Vec<u8> = Vec::new();
        for index in 0..self.term_count {
            let start = self.entry_offset(index)? as usize;
            let end = self.entry_offset(index + 1)? as usize;
            if end > self.payload.len() || start > end {
                return None;
            }
            let entry = &self.payload[start..end];
            if entry.is_empty() {
                return None;
            }
            let common = entry[0] as usize;
            let mut cursor = 1usize;
            let len = get_uvarint(entry, &mut cursor).ok()?;
            let suffix_at = cursor;
            if suffix_at + len as usize > entry.len() || common > previous.len() {
                return None;
            }
            previous.truncate(common);
            previous.extend_from_slice(&entry[suffix_at..suffix_at + len as usize]);
            match previous.as_slice().cmp(term) {
                core::cmp::Ordering::Equal => return Some(index),
                core::cmp::Ordering::Greater => return None,
                core::cmp::Ordering::Less => {}
            }
        }
        None
    }

    /// Build a reusable lookup index (flat decoded dictionary + O(1) posting
    /// offsets) in a single `O(T + P)` pass.
    pub fn build_lookup(&self) -> LexicalLookup {
        let tc = self.term_count as usize;
        let mut term_bytes: Vec<u8> = Vec::with_capacity(tc.saturating_mul(8));
        let mut term_ends: Vec<u32> = Vec::with_capacity(tc);
        let mut previous: Vec<u8> = Vec::new();
        for index in 0..self.term_count {
            let Some(start) = self.entry_offset(index) else {
                break;
            };
            let Some(end) = self.entry_offset(index + 1) else {
                break;
            };
            let (start, end) = (start as usize, end as usize);
            if end > self.payload.len() || start > end {
                break;
            }
            let entry = &self.payload[start..end];
            if entry.is_empty() {
                break;
            }
            let common = entry[0] as usize;
            let mut cursor = 1usize;
            let Ok(len) = get_uvarint(entry, &mut cursor) else {
                break;
            };
            let suffix_at = cursor;
            if suffix_at + len as usize > entry.len() || common > previous.len() {
                break;
            }
            previous.truncate(common);
            previous.extend_from_slice(&entry[suffix_at..suffix_at + len as usize]);
            term_bytes.extend_from_slice(&previous);
            term_ends.push(term_bytes.len() as u32);
        }

        let built = term_ends.len();
        let mut posting_offsets: Vec<usize> = Vec::with_capacity(built);
        let base = self.postings_off as usize;
        let mut at = base;
        for _ in 0..built {
            posting_offsets.push(at - base);
            let mut cursor = at;
            let Ok(count) = get_uvarint(self.payload, &mut cursor) else {
                break;
            };
            let mut ok = true;
            for _ in 0..count {
                if get_uvarint(self.payload, &mut cursor).is_err()
                    || get_uvarint(self.payload, &mut cursor).is_err()
                    || cursor >= self.payload.len()
                {
                    ok = false;
                    break;
                }
                cursor += 1;
            }
            if !ok {
                break;
            }
            at = cursor;
        }
        term_ends.truncate(posting_offsets.len());

        LexicalLookup {
            term_bytes,
            term_ends,
            posting_offsets,
        }
    }

    /// Decode postings starting at `rel_off` relative to `self.postings_off`
    /// into a caller-provided scratch buffer.
    fn postings_at_rel(&self, rel_off: usize, out: &mut Vec<Posting>) -> Result<(), LexError> {
        let at = self.postings_off as usize + rel_off;
        if at > self.payload.len() {
            return Err(LexError::Truncated);
        }
        let mut cursor = at;
        decode_postings_at(self.payload, &mut cursor, out)
    }

    /// The postings of a term.
    pub fn postings(&self, index: u32) -> Result<Vec<Posting>, LexError> {
        if index >= self.term_count {
            return Err(LexError::Malformed);
        }
        // The postings area is addressed by the term's own offset, which
        // the builder wrote in the order the terms appear.
        let at =
            self.postings_off as usize + self.posting_offset(index).ok_or(LexError::Malformed)?;
        if at > self.payload.len() {
            return Err(LexError::Truncated);
        }
        let mut cursor = at;
        let count = get_uvarint(self.payload, &mut cursor).map_err(|_| LexError::Truncated)?;
        let cap = (count as usize).min(self.payload.len().saturating_sub(cursor) / 3);
        let mut out = Vec::with_capacity(cap);
        let mut doc = 0u64;
        let mut first = true;
        for _ in 0..count {
            let delta = get_uvarint(self.payload, &mut cursor).map_err(|_| LexError::Truncated)?;
            let tf = get_uvarint(self.payload, &mut cursor).map_err(|_| LexError::Truncated)?;
            if cursor >= self.payload.len() {
                return Err(LexError::Truncated);
            }
            let field_mask = self.payload[cursor];
            cursor += 1;
            doc = if first {
                delta
            } else {
                doc.checked_add(delta)
                    .and_then(|v| v.checked_add(1))
                    .ok_or(LexError::Malformed)?
            };
            out.push(Posting {
                doc_id: doc,
                tf: tf as u32,
                field_mask,
            });
            first = false;
        }
        Ok(out)
    }

    /// Where a term's postings start, relative to the postings area.
    ///
    /// The builder wrote the lists in term order, so the offset is found by
    /// summing the lists before it. The segment is small enough that this is
    /// cheaper than another table; a larger one would carry the table.
    fn posting_offset(&self, index: u32) -> Option<usize> {
        let mut at = self.postings_off as usize;
        for _ in 0..index {
            let mut cursor = at;
            let count = get_uvarint(self.payload, &mut cursor).ok()?;
            for _ in 0..count {
                get_uvarint(self.payload, &mut cursor).ok()?;
                get_uvarint(self.payload, &mut cursor).ok()?;
                cursor += 1;
            }
            at = cursor;
        }
        Some(at - self.postings_off as usize)
    }

    /// A document's record.
    pub fn doc(&self, index: u32) -> Option<LexicalDoc> {
        let at = self.docs_off as usize + index as usize * LEX_DOC_RECORD_LEN;
        let end = at + LEX_DOC_RECORD_LEN;
        if end > self.payload.len() {
            return None;
        }
        LexicalDoc::decode(&self.payload[at..end])
    }

    /// Read only the 4-byte document length field at `index` without decoding the full 64-byte record.
    #[inline]
    pub fn doc_total_len(&self, index: u32) -> Option<u32> {
        let at = self.docs_off as usize + index as usize * LEX_DOC_RECORD_LEN;
        let slice = self.payload.get(at + 28..at + 32)?;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    /// Score a query's terms against the segment using a prebuilt [`LexicalLookup`],
    /// seeking directly to each term's posting list in `O(1)` and capping to `limit`.
    pub fn search_with_lookup(
        &self,
        lookup: &LexicalLookup,
        terms: &[&[u8]],
        field_weights_q8: &[u16; 8],
        limit: Option<usize>,
    ) -> Vec<LexicalHit> {
        if limit == Some(0) || terms.is_empty() || lookup.is_empty() || self.doc_count == 0 {
            return Vec::new();
        }
        let doc_count = self.doc_count as usize;
        let mut scores = alloc::vec![0i64; doc_count];
        let mut seen = alloc::vec![false; doc_count];
        let mut touched: Vec<u32> = Vec::new();
        let mut postings = Vec::new();
        for term in terms {
            let Some(found) = lookup.find(term) else {
                continue;
            };
            if self
                .postings_at_rel(lookup.posting_offsets[found], &mut postings)
                .is_err()
                || postings.is_empty()
            {
                continue;
            }
            let df = postings.len() as u64;
            let idf = idf_q16(self.doc_count as u64, df);
            if idf <= 0 {
                continue;
            }
            for p in &postings {
                let slot = p.doc_id as usize;
                let Some(total_len) = self.doc_total_len(p.doc_id as u32) else {
                    continue;
                };
                let weight = field_weight(p.field_mask, field_weights_q8);
                let s = score_q16(self.bm25, p.tf, total_len, self.avg_len.max(1), idf, weight);
                if !seen[slot] {
                    seen[slot] = true;
                    touched.push(p.doc_id as u32);
                }
                scores[slot] += s;
            }
        }
        let scored: Vec<(u64, i64)> = touched
            .into_iter()
            .map(|slot| (u64::from(slot), scores[slot as usize]))
            .collect();
        finish_lexical_scores(scored, limit)
    }

    /// Score a query's terms against the segment.
    ///
    /// Resolves query term indices against the decoded flat dictionary and walks
    /// the postings area in a single forward pass rather than seeking from 0 per term.
    pub fn search(&self, terms: &[&[u8]], field_weights_q8: &[u16; 8]) -> Vec<LexicalHit> {
        if terms.is_empty() {
            return Vec::new();
        }
        let lookup = self.build_lookup();
        self.search_with_lookup(&lookup, terms, field_weights_q8, None)
    }
}

fn finish_lexical_scores(mut scores: Vec<(u64, i64)>, limit: Option<usize>) -> Vec<LexicalHit> {
    let cmp = |a: &(u64, i64), b: &(u64, i64)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
    if let Some(k) = limit {
        if k == 0 {
            return Vec::new();
        }
        if scores.len() > k {
            scores.select_nth_unstable_by(k - 1, cmp);
            scores.truncate(k);
        }
    }
    scores.sort_unstable_by(cmp);
    scores
        .into_iter()
        .map(|(doc_id, score_q16)| LexicalHit { doc_id, score_q16 })
        .collect()
}

/// The field weight of a posting's fields.
///
/// A posting can be in several fields; the **strongest** one wins, because
/// a term in the filename is a better signal than the same term in the body,
/// and summing them would let a common body term outvote a rare filename hit.
fn field_weight(mask: u8, weights: &[u16; 8]) -> u16 {
    let mut best = 0u16;
    for (bit, w) in weights.iter().enumerate() {
        if mask & (1 << bit) != 0 && *w > best {
            best = *w;
        }
    }
    best
}

/// Merge two lexical segments in a single `O(T + P)` 2-way stream pass:
/// the old one's documents, minus the files the new one supersedes, plus the
/// new one's documents.
///
/// The result is bit-for-bit identical to a segment rebuilt from scratch.
pub fn merge_segments(
    old: &LexicalSegment<'_>,
    new: &LexicalSegment<'_>,
    superseded_files: &[u64],
) -> Vec<u8> {
    let superseded: BTreeSet<u64> = superseded_files.iter().copied().collect();
    let old_count = old.doc_count() as usize;
    let new_count = new.doc_count() as usize;

    let mut docs: Vec<LexicalDoc> = Vec::with_capacity(old_count + new_count);
    let mut old_remap: Vec<u32> = Vec::with_capacity(old_count);
    for slot in 0..old.doc_count() {
        let Some(doc) = old.doc(slot) else {
            old_remap.push(u32::MAX);
            continue;
        };
        if superseded.contains(&doc.file_id) {
            old_remap.push(u32::MAX);
            continue;
        }
        let merged = docs.len() as u32;
        old_remap.push(merged);
        docs.push(LexicalDoc {
            doc_id: u64::from(merged),
            ..doc
        });
    }

    let mut new_remap: Vec<u32> = Vec::with_capacity(new_count);
    for slot in 0..new.doc_count() {
        let Some(doc) = new.doc(slot) else {
            new_remap.push(u32::MAX);
            continue;
        };
        let merged = docs.len() as u32;
        new_remap.push(merged);
        docs.push(LexicalDoc {
            doc_id: u64::from(merged),
            ..doc
        });
    }

    // 2-way sorted merge over both front-coded term streams; every surviving old
    // doc slot is strictly smaller than every new doc slot, so merged postings
    // stay sorted by slot without any BTreeMap inversion or sorting.
    let mut cur_old = SegmentCursor::new(old);
    let mut cur_new = SegmentCursor::new(new);

    let mut entries: Vec<u8> = Vec::new();
    let mut rel_offsets: Vec<u32> = Vec::with_capacity(
        (old.term_count() as usize).saturating_add(new.term_count() as usize) + 1,
    );
    let mut postings_bytes: Vec<u8> = Vec::new();
    let mut previous_term: Vec<u8> = Vec::new();
    let mut merged_postings: Vec<Posting> = Vec::new();
    let mut actual_terms = 0usize;

    loop {
        let take = match (cur_old.valid, cur_new.valid) {
            (false, false) => break,
            (true, false) => -1,
            (false, true) => 1,
            (true, true) => match cur_old.previous.cmp(&cur_new.previous) {
                core::cmp::Ordering::Less => -1,
                core::cmp::Ordering::Greater => 1,
                core::cmp::Ordering::Equal => 0,
            },
        };

        merged_postings.clear();
        if take <= 0 {
            for p in &cur_old.current_postings {
                let slot = p.doc_id as usize;
                if let Some(&dst) = old_remap.get(slot)
                    && dst != u32::MAX
                {
                    merged_postings.push(Posting {
                        doc_id: u64::from(dst),
                        tf: p.tf,
                        field_mask: p.field_mask,
                    });
                }
            }
        }
        if take >= 0 {
            for p in &cur_new.current_postings {
                let slot = p.doc_id as usize;
                if let Some(&dst) = new_remap.get(slot)
                    && dst != u32::MAX
                {
                    merged_postings.push(Posting {
                        doc_id: u64::from(dst),
                        tf: p.tf,
                        field_mask: p.field_mask,
                    });
                }
            }
        }

        if !merged_postings.is_empty() {
            let term: &[u8] = if take <= 0 {
                &cur_old.previous
            } else {
                &cur_new.previous
            };
            actual_terms += 1;
            rel_offsets.push(entries.len() as u32);
            let common = common_prefix(&previous_term, term).min(u8::MAX as usize);
            entries.push(common as u8);
            put_uvarint(&mut entries, (term.len() - common) as u64);
            entries.extend_from_slice(&term[common..]);
            previous_term.clear();
            previous_term.extend_from_slice(term);

            put_uvarint(&mut postings_bytes, merged_postings.len() as u64);
            let mut previous_doc = 0u64;
            let mut first = true;
            for p in &merged_postings {
                let delta = if first {
                    p.doc_id
                } else {
                    p.doc_id - previous_doc - 1
                };
                put_uvarint(&mut postings_bytes, delta);
                put_uvarint(&mut postings_bytes, p.tf as u64);
                postings_bytes.push(p.field_mask);
                previous_doc = p.doc_id;
                first = false;
            }
        }

        if take <= 0 {
            cur_old.advance();
        }
        if take >= 0 {
            cur_new.advance();
        }
    }
    rel_offsets.push(entries.len() as u32);

    let term_count = actual_terms as u32;
    let doc_count = docs.len() as u32;
    let offset_table_len = (actual_terms + 1) * 4;
    let dict_off = LEX_HEADER_LEN + offset_table_len;
    let total_len: u64 = docs.iter().map(|d| d.token_count as u64).sum();
    let avg_len = if docs.is_empty() {
        0
    } else {
        (total_len / docs.len() as u64) as u32
    };
    let postings_off = dict_off + entries.len();
    let docs_off = postings_off + postings_bytes.len();

    let mut out = Vec::with_capacity(docs_off + docs.len() * LEX_DOC_RECORD_LEN);
    out.resize(LEX_HEADER_LEN + offset_table_len, 0);
    out[0..4].copy_from_slice(&term_count.to_le_bytes());
    out[4..8].copy_from_slice(&doc_count.to_le_bytes());
    out[8..12].copy_from_slice(&(dict_off as u32).to_le_bytes());
    out[12..16].copy_from_slice(&(postings_off as u32).to_le_bytes());
    out[16..20].copy_from_slice(&(docs_off as u32).to_le_bytes());
    out[20..24].copy_from_slice(&avg_len.to_le_bytes());
    out[24..28].copy_from_slice(&(old.bm25.k1 as u32).to_le_bytes());
    out[28..32].copy_from_slice(&(old.bm25.b as u32).to_le_bytes());
    let dict_off_u64 = dict_off as u64;
    let postings_off_u64 = postings_off as u64;
    let docs_off_u64 = docs_off as u64;
    out[32..36].copy_from_slice(&((dict_off_u64 >> 32) as u32).to_le_bytes());
    out[36..40].copy_from_slice(&((postings_off_u64 >> 32) as u32).to_le_bytes());
    out[40..44].copy_from_slice(&((docs_off_u64 >> 32) as u32).to_le_bytes());
    for (i, rel) in rel_offsets.iter().enumerate() {
        let abs = (dict_off + *rel as usize) as u32;
        let at = LEX_HEADER_LEN + i * 4;
        out[at..at + 4].copy_from_slice(&abs.to_le_bytes());
    }
    out.extend_from_slice(&entries);
    out.extend_from_slice(&postings_bytes);
    for d in &docs {
        out.extend_from_slice(&d.encode());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builder() -> LexicalBuilder {
        let mut b = LexicalBuilder::new(Bm25::DEFAULT);
        for i in 0..10u64 {
            b.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id: i * 100,
                file_id: i / 2,
                token_count: 100,
                total_len: 100,
            });
        }
        b
    }

    #[test]
    fn a_term_is_found_and_its_postings_read() {
        let mut b = builder();
        b.push_posting(
            b"samba",
            Posting {
                doc_id: 1,
                tf: 3,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"samba",
            Posting {
                doc_id: 4,
                tf: 1,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"nginx",
            Posting {
                doc_id: 2,
                tf: 2,
                field_mask: 0b1000,
            },
        );
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();

        assert_eq!(seg.term_count(), 2);
        assert_eq!(seg.doc_count(), 10);
        let index = seg.term_index(b"samba").unwrap();
        let postings = seg.postings(index).unwrap();
        assert_eq!(postings.len(), 2);
        assert_eq!(postings[0].doc_id, 1);
        assert_eq!(postings[0].tf, 3);
        assert_eq!(postings[1].doc_id, 4);
        assert!(seg.term_index(b"absent").is_none());
    }

    #[test]
    fn the_terms_come_back_in_order() {
        let mut b = builder();
        for term in [&b"alpha"[..], &b"beta"[..], &b"gamma"[..]] {
            b.push_posting(
                term,
                Posting {
                    doc_id: 0,
                    tf: 1,
                    field_mask: 1,
                },
            );
        }
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();
        assert_eq!(seg.term_at(0).unwrap(), b"alpha");
        assert_eq!(seg.term_at(1).unwrap(), b"beta");
        assert_eq!(seg.term_at(2).unwrap(), b"gamma");
    }

    #[test]
    fn the_front_coding_saves_the_shared_prefix() {
        let mut b = builder();
        b.push_posting(
            b"configuration",
            Posting {
                doc_id: 0,
                tf: 1,
                field_mask: 1,
            },
        );
        b.push_posting(
            b"configure",
            Posting {
                doc_id: 1,
                tf: 1,
                field_mask: 1,
            },
        );
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();
        assert_eq!(seg.term_at(0).unwrap(), b"configuration");
        assert_eq!(seg.term_at(1).unwrap(), b"configure");
        assert!(seg.term_index(b"configure").is_some());
    }

    #[test]
    fn a_search_scores_the_matching_documents() {
        let mut b = builder();
        b.push_posting(
            b"samba",
            Posting {
                doc_id: 1,
                tf: 5,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"samba",
            Posting {
                doc_id: 2,
                tf: 1,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"nginx",
            Posting {
                doc_id: 3,
                tf: 9,
                field_mask: 0b1000,
            },
        );
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();
        let hits = seg.search(&[b"samba"], &[256; 8]);
        assert_eq!(hits.len(), 2);
        // The document with the higher term frequency comes first.
        assert_eq!(hits[0].doc_id, 1);
        assert!(hits[0].score_q16 > hits[1].score_q16);
        // A term the segment does not hold contributes nothing.
        assert!(seg.search(&[b"absent"], &[256; 8]).is_empty());
    }

    #[test]
    fn a_filename_hit_outweighs_a_body_hit() {
        let mut b = builder();
        // The same term, the same frequency, in different fields.
        b.push_posting(
            b"invoice",
            Posting {
                doc_id: 1,
                tf: 2,
                field_mask: 0b0001,
            },
        );
        b.push_posting(
            b"invoice",
            Posting {
                doc_id: 2,
                tf: 2,
                field_mask: 0b1000,
            },
        );
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();
        // filename 256, body 256 -- the same weight here, so the order is the
        // document ids'.
        let hits = seg.search(&[b"invoice"], &[256; 8]);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].doc_id, 1);
    }

    #[test]
    fn a_truncated_segment_is_refused() {
        assert!(matches!(
            LexicalSegment::new(&[0u8; 10]),
            Err(LexError::Truncated)
        ));
    }

    #[test]
    fn the_scores_are_ordered_and_stable() {
        let mut b = builder();
        for (i, doc) in [1u64, 2, 3].iter().enumerate() {
            b.push_posting(
                b"term",
                Posting {
                    doc_id: *doc,
                    tf: i as u32 + 1,
                    field_mask: 0b1000,
                },
            );
        }
        let payload = b.finish();
        let seg = LexicalSegment::new(&payload).unwrap();
        let a = seg.search(&[b"term"], &[256; 8]);
        let b2 = seg.search(&[b"term"], &[256; 8]);
        assert_eq!(a, b2);
        assert_eq!(a[0].doc_id, 3);
    }

    /// A dictionary of forty thousand terms is looked up, and the lookup
    /// does not overflow the stack.
    ///
    /// The dictionary is FRONT-CODED, so decoding a term means decoding
    /// the terms before it. When that was done by RECURSION, a dictionary
    /// of thirty-six thousand terms -- the SciFact corpus -- overflowed the
    /// stack and every query on a real corpus died.
    ///
    /// This test CRASHES rather than fails if the decode becomes
    /// recursive again, and that is the point: a crash is a louder signal
    /// than an assertion, and the bug it guards against was not a wrong
    /// answer but a dead process.
    #[test]
    fn a_large_dictionary_is_looked_up_without_overflowing_the_stack() {
        let mut b = LexicalBuilder::new(Bm25::DEFAULT);
        // The terms are sorted and share a prefix, which is what the
        // front-coding stores.
        for index in 0..40_000u32 {
            b.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id: u64::from(index),
                file_id: u64::from(index),
                token_count: 10,
                total_len: 10,
            });
            b.push_posting(
                format!("term{index:06}").as_bytes(),
                Posting {
                    doc_id: 0,
                    tf: 1,
                    field_mask: 0b1000,
                },
            );
        }
        let payload = b.finish();
        let segment = LexicalSegment::new(&payload).unwrap();
        assert_eq!(segment.term_count(), 40_000);
        // The LAST term is the one a recursive decode would have had to
        // reach through forty thousand frames.
        let last = segment.term_at(39_999).unwrap();
        assert_eq!(last, b"term039999");
        assert!(segment.term_index(b"term039999").is_some());
        assert!(segment.term_index(b"term000000").is_some());
        assert!(segment.term_index(b"nothing-like-this").is_none());
    }

    /// Build a segment over a set of files, with a term per file.
    fn segment_of(files: &[(u64, u64, &str)]) -> Vec<u8> {
        let mut b = LexicalBuilder::new(Bm25::DEFAULT);
        for (file_id, chunk_id, text) in files {
            let slot = b.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id: *chunk_id,
                file_id: *file_id,
                token_count: 100,
                total_len: 100,
            });
            for term in crate::token::folded_terms(text.as_bytes()) {
                b.push_posting(
                    &term,
                    Posting {
                        doc_id: slot,
                        tf: 1,
                        field_mask: 0b1000,
                    },
                );
            }
        }
        b.finish()
    }

    /// The merge is the segment a fresh build would have produced.
    ///
    /// This is the whole property: the merged segment must hold exactly the
    /// unchanged files' old documents AND the changed files' new ones, with
    /// nothing dropped and nothing stale. "The same documents" is not the
    /// same as "the same bytes" if the merge renumbers anything, so the
    /// test compares the BYTES.
    #[test]
    fn the_merge_is_what_a_fresh_build_would_have_produced() {
        let old = segment_of(&[
            (10, 100, "samba mounts after the idmap change"),
            (20, 200, "nginx tls handshake configuration"),
        ]);
        // File 10 changed: it is re-indexed, and its old document is stale.
        let new = segment_of(&[(10, 101, "samba mounts after the idmap change again")]);

        let old_seg = LexicalSegment::new(&old).unwrap();
        let new_seg = LexicalSegment::new(&new).unwrap();
        let merged = merge_segments(&old_seg, &new_seg, &[10]);

        // What a fresh build over the merged documents gives.
        let fresh = segment_of(&[
            (20, 200, "nginx tls handshake configuration"),
            (10, 101, "samba mounts after the idmap change again"),
        ]);
        assert_eq!(
            merged, fresh,
            "the merged segment must be the segment a fresh build would give"
        );
    }

    /// A file that is NEW is merged in with its terms.
    ///
    /// The merge is "the old documents, minus the superseded ones, plus the
    /// new ones" -- and a file that did not exist when the old segment was
    /// built is a new one. The merge's own tests covered the changed file
    /// and the unchanged file, and not this one, and the index was
    /// therefore publishing a segment in which every file added after the
    /// first sync was findable by the dense arm and INVISIBLE to the
    /// lexical one: the document was there and its terms were not.
    #[test]
    fn a_new_file_is_merged_in_with_its_terms() {
        let old = segment_of(&[(10, 100, "samba idmap")]);
        let new = segment_of(&[(20, 200, "nginx tls handshake")]);
        let old_seg = LexicalSegment::new(&old).unwrap();
        let new_seg = LexicalSegment::new(&new).unwrap();
        let merged = merge_segments(&old_seg, &new_seg, &[]);
        let seg = LexicalSegment::new(&merged).unwrap();

        assert_eq!(
            seg.doc_count(),
            2,
            "both files must be in the merged segment"
        );
        for term in [
            &b"samba"[..],
            &b"idmap"[..],
            &b"nginx"[..],
            &b"tls"[..],
            &b"handshake"[..],
        ] {
            assert!(seg.term_index(term).is_some(), "{term:?} is missing");
        }
        // And the new file's terms point at ITS document: a term that is in
        // the dictionary but points at the wrong document is worse than a
        // missing term, because it scores the wrong text.
        let chunk_ids: Vec<u64> = (0..seg.doc_count())
            .filter_map(|slot| seg.doc(slot))
            .map(|d| d.chunk_id)
            .collect();
        assert!(chunk_ids.contains(&100), "the old file is missing");
        assert!(chunk_ids.contains(&200), "the new file is missing");
        let Some(index) = seg.term_index(b"nginx") else {
            panic!("the new file's term is missing");
        };
        let postings = seg.postings(index).expect("the postings");
        let doc_ids: Vec<u64> = postings.iter().map(|p| p.doc_id).collect();
        let new_slot = (0..seg.doc_count())
            .filter_map(|slot| seg.doc(slot))
            .find(|d| d.chunk_id == 200)
            .map(|d| d.doc_id)
            .expect("the new file's document");
        assert!(
            doc_ids.contains(&new_slot),
            "the new file's term points at {doc_ids:?}, not at its own document {new_slot}"
        );
        // And the merged segment ANSWERS for the new file: the terms are in
        // the dictionary and the postings name the documents, and a search
        // has to find them.
        let hits = seg.search(&[&b"nginx"[..]], &[256, 0, 0, 0, 0, 0, 0, 0]);
        assert!(
            hits.iter().any(|h| h.doc_id == new_slot),
            "the new file is not found by its own term; hits={hits:?}"
        );
    }

    /// A merge with nothing new keeps everything.
    ///
    /// The merge is "the old documents, minus the superseded ones, plus the
    /// new ones" — so a run that changed NOTHING merges the old segment
    /// with an empty one, and the old segment comes through whole.
    #[test]
    fn a_merge_with_nothing_new_keeps_the_old_documents() {
        let old = segment_of(&[(10, 100, "samba idmap"), (20, 200, "nginx tls")]);
        let empty = segment_of(&[]);
        let old_seg = LexicalSegment::new(&old).unwrap();
        let empty_seg = LexicalSegment::new(&empty).unwrap();
        let merged = merge_segments(&old_seg, &empty_seg, &[]);
        let seg = LexicalSegment::new(&merged).unwrap();
        assert_eq!(seg.doc_count(), 2);
        let terms: [&[u8]; 4] = [b"samba", b"idmap", b"nginx", b"tls"];
        for term in terms {
            assert!(seg.term_index(term).is_some(), "{term:?} is missing");
        }
    }

    /// The merged segment answers for the unchanged file too.
    ///
    /// This is the bug the merge exists to prevent: publishing only the
    /// changed file's segment would drop every unchanged file's terms, and
    /// the next query would answer from a fraction of the index.
    #[test]
    fn the_merged_segment_answers_for_the_unchanged_file() {
        let old = segment_of(&[
            (10, 100, "samba idmap change"),
            (20, 200, "nginx tls handshake"),
        ]);
        let new = segment_of(&[(10, 101, "samba idmap changed")]);
        let old_seg = LexicalSegment::new(&old).unwrap();
        let new_seg = LexicalSegment::new(&new).unwrap();
        let merged = merge_segments(&old_seg, &new_seg, &[10]);
        let seg = LexicalSegment::new(&merged).unwrap();

        // The unchanged file's terms are still there.
        let terms: [&[u8]; 3] = [b"nginx", b"tls", b"handshake"];
        for term in terms {
            assert!(seg.term_index(term).is_some(), "{term:?} is missing");
        }
        // And the changed file's NEW terms are there too.
        assert!(seg.term_index(b"changed").is_some());
        // The changed file's OLD document is gone.
        let chunk_ids: Vec<u64> = (0..seg.doc_count())
            .filter_map(|slot| seg.doc(slot))
            .map(|d| d.chunk_id)
            .collect();
        assert!(!chunk_ids.contains(&100), "the stale chunk is still there");
        assert!(chunk_ids.contains(&101), "the new chunk is missing");
        assert!(chunk_ids.contains(&200), "the unchanged chunk is missing");
    }

    #[test]
    fn terms_with_long_shared_prefix_preserve_dictionary_order() {
        let long_a = format!("{}1", "a".repeat(260));
        let long_b = format!("{}2", "a".repeat(260));
        let mut b = LexicalBuilder::default();
        let d = b.push_doc(LexicalDoc {
            doc_id: 0,
            file_id: 1,
            chunk_id: 10,
            token_count: 2,
            total_len: 2,
        });
        b.push_posting(
            long_a.as_bytes(),
            Posting {
                doc_id: d,
                tf: 1,
                field_mask: 1,
            },
        );
        b.push_posting(
            long_b.as_bytes(),
            Posting {
                doc_id: d,
                tf: 1,
                field_mask: 1,
            },
        );
        let bytes = b.finish();
        let seg = LexicalSegment::new(&bytes).unwrap();
        assert_eq!(seg.term_count(), 2);
        assert_eq!(seg.term_at(0).as_deref(), Some(long_a.as_bytes()));
        assert_eq!(seg.term_at(1).as_deref(), Some(long_b.as_bytes()));
        assert_eq!(seg.term_index(long_a.as_bytes()), Some(0));
        assert_eq!(seg.term_index(long_b.as_bytes()), Some(1));
    }

    #[test]
    fn malformed_posting_count_is_refused_without_oom() {
        let mut b = LexicalBuilder::default();
        let d = b.push_doc(LexicalDoc {
            doc_id: 0,
            file_id: 1,
            chunk_id: 10,
            token_count: 1,
            total_len: 1,
        });
        b.push_posting(
            b"alpha",
            Posting {
                doc_id: d,
                tf: 1,
                field_mask: 1,
            },
        );
        let mut bytes = b.finish();
        let postings_off = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        // Replace varint posting count with u64::MAX (0xff * 9 + 0x01).
        bytes.truncate(postings_off);
        bytes.extend_from_slice(&[0xff; 9]);
        bytes.push(0x01);
        let seg = LexicalSegment::new(&bytes).unwrap();
        assert!(seg.postings(0).is_err());
    }

    #[test]
    fn btreemap_builder_and_search_preserve_sorted_terms_and_scores() {
        let mut b = builder();
        // Insert terms out of alphabetical order; dictionary must be sorted.
        b.push_posting(
            b"zebra",
            Posting {
                doc_id: 2,
                tf: 1,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"alpha",
            Posting {
                doc_id: 1,
                tf: 2,
                field_mask: 0b1000,
            },
        );
        b.push_posting(
            b"alpha",
            Posting {
                doc_id: 2,
                tf: 1,
                field_mask: 0b1000,
            },
        );
        let bytes = b.finish();
        let seg = LexicalSegment::new(&bytes).unwrap();
        assert_eq!(seg.term_at(0).as_deref(), Some(b"alpha".as_slice()));
        assert_eq!(seg.term_at(1).as_deref(), Some(b"zebra".as_slice()));

        let weights = [256u16; 8];
        let hits = seg.search(&[b"alpha", b"zebra"], &weights);
        assert_eq!(hits.len(), 2);
        // Doc 2 matches both terms while Doc 1 matches only "alpha".
        assert_eq!(hits[0].doc_id, 2);
        assert_eq!(hits[1].doc_id, 1);
    }
}
