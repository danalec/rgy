// SPDX-License-Identifier: AGPL-3.0-only

//! Versioned on-disk format definitions.
//!
//! **This module extends the current implemented design; it does not replace
//! it.** The three formats already in the tree are named here as constants and
//! validated by [`validate_name_blob`], so a generation manifest can reference
//! an existing index without rewriting a byte of it:
//!
//! | existing format | magic | where the contract lives |
//! |---|---|---|
//! | v2 name index blob | `FSIDX015` | `crates/name-core/src/name_index.rs` |
//! | pack / manifest | `RGXTVP01` / `RGXTVM01` | `crates/rgx-core/src/tv/format.rs` |
//! | token index | `RGXIDX\0` | `crates/rgx-core/src/index_io.rs` |
//!
//! The new `.rgyseg` segments are additive immutable files referenced only by
//! a generation manifest. A v1 index still opens in v2; a reader refuses an
//! unknown **major** version *with its version named*, exactly as the pack
//! store refuses a v2 catalog today.
//!
//! All multi-byte fields are little-endian and read field-by-field with
//! `from_le_bytes`; nothing is transmuted, so the same bytes decode the same
//! way on every host and target.

use alloc::vec::Vec;

use crate::{CoreError, Result};

// ---- formats already in the tree -----------------------------------------

/// The v2 name index blob magic. Only `FSIDX015` is accepted.
pub const NAME_BLOB_MAGIC: &[u8; 8] = b"FSIDX015";
/// The name blob's fixed header size.
pub const NAME_HEADER_LEN: usize = 4096;
/// Seven little-endian `u64` counts live at `8 + 8*k` in that header.
pub const NAME_HEADER_FIELDS: usize = 7;
/// The name blob has 22 sections, each on a 64-byte boundary.
pub const NAME_SECTION_COUNT: usize = 22;
/// Section alignment inside the name blob.
pub const NAME_SECTION_ALIGN: usize = 64;

/// Vendored pack-file magic.
pub const PACK_MAGIC: &[u8; 8] = b"RGXTVP01";
/// Vendored manifest magic.
pub const MANIFEST_MAGIC: &[u8; 8] = b"RGXTVM01";
/// Vendored manifest version, whose `extract_fp` discipline this design copies.
pub const MANIFEST_VERSION: u32 = 5;
/// Vendored pack header size (magic + 6 fields).
pub const PACK_HEADER_LEN: usize = 32;
/// Vendored token-index magic.
pub const TOKEN_INDEX_MAGIC: &[u8; 7] = b"RGXIDX\0";

// ---- new additive segment formats ----------------------------------------

/// Magic of an immutable `.rgyseg` segment file.
pub const SEGMENT_MAGIC: &[u8; 8] = b"RGYSEG01";
/// One cache line: the segment header is exactly 64 bytes.
pub const SEGMENT_HEADER_LEN: usize = 64;
/// Magic of the generation manifest head.
pub const MANIFEST_HEAD_MAGIC: &[u8; 8] = b"RGYMAN01";
/// The manifest head is also one cache line.
pub const MANIFEST_HEAD_LEN: usize = 64;
/// The 128-byte chunk record, as the chunk segment stores it.
///
/// The chunk is the primary retrieval unit, so its record carries everything
/// a result needs to point at it: the chunk's id, the file it belongs to, the
/// hash of its text, the source byte range it covers, and where its body sits
/// in the chunk store's text arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkRecord128 {
    pub chunk_id: u64,
    pub file_id: u64,
    pub text_hash: [u8; 32],
    pub start_byte: u64,
    pub end_byte: u64,
    pub ordinal: u32,
    /// The chunk's body inside the chunk store's text arena.
    pub text_offset: u64,
    pub text_len: u32,
    /// The record's flags; see [`FLAG_RENDERED`].
    pub flags: u32,
    /// Detected language id (`LangId::as_u16`); `0` = unknown/legacy.
    pub lang: u16,
    /// Detection confidence in Q0.8 (`0..=255`).
    pub lang_conf_q8: u8,
    /// Language detection flags (`LANG_FLAG_*`).
    pub lang_flags: u8,
}

impl ChunkRecord128 {
    /// The bytes of the record.
    pub const LEN: usize = 128;

    /// Encode the record.
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..8].copy_from_slice(&self.chunk_id.to_le_bytes());
        b[8..16].copy_from_slice(&self.file_id.to_le_bytes());
        b[16..48].copy_from_slice(&self.text_hash);
        b[48..56].copy_from_slice(&self.start_byte.to_le_bytes());
        b[56..64].copy_from_slice(&self.end_byte.to_le_bytes());
        b[64..68].copy_from_slice(&self.ordinal.to_le_bytes());
        b[68..72].copy_from_slice(&(self.text_offset as u32).to_le_bytes());
        b[72..76].copy_from_slice(&self.text_len.to_le_bytes());
        b[76..80].copy_from_slice(&self.flags.to_le_bytes());
        b[80..82].copy_from_slice(&self.lang.to_le_bytes());
        b[82] = self.lang_conf_q8;
        b[83] = self.lang_flags;
        b[84..88].copy_from_slice(&((self.text_offset >> 32) as u32).to_le_bytes());
        b
    }

    /// Decode a record.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::LEN {
            return None;
        }
        let text_offset_lo = u32::from_le_bytes(b[68..72].try_into().ok()?);
        let text_offset_hi = u32::from_le_bytes(b[84..88].try_into().ok()?);
        Some(Self {
            chunk_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
            file_id: u64::from_le_bytes(b[8..16].try_into().ok()?),
            text_hash: b[16..48].try_into().ok()?,
            start_byte: u64::from_le_bytes(b[48..56].try_into().ok()?),
            end_byte: u64::from_le_bytes(b[56..64].try_into().ok()?),
            ordinal: u32::from_le_bytes(b[64..68].try_into().ok()?),
            text_offset: u64::from(text_offset_lo) | (u64::from(text_offset_hi) << 32),
            text_len: u32::from_le_bytes(b[72..76].try_into().ok()?),
            flags: u32::from_le_bytes(b[76..80].try_into().ok()?),
            lang: u16::from_le_bytes(b[80..82].try_into().ok()?),
            lang_conf_q8: b[82],
            lang_flags: b[83],
        })
    }
}

/// The flag a chunk record carries when its byte range is NOT in the file.
///
/// A chunk of a RENDERED document -- a PDF's text layer, an archive's member
/// -- has a byte range that addresses the rendered text, and that offset
/// means nothing in the file. `rgy open` reads the flag and opens the file
/// at its start rather than at a place the word is not.
pub const FLAG_RENDERED: u32 = 1;

/// The kinds of entity the index records.
///
/// The list is the design's, and it is CLOSED: an unknown kind is refused
/// rather than stored, because a record whose kind a reader does not know
/// is a record nobody can interpret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EntityKind {
    Path = 0,
    Symbol = 1,
    Uuid = 2,
    Hash = 3,
    ErrorCode = 4,
    Cve = 5,
    Email = 6,
    Url = 7,
    Person = 8,
    Project = 9,
    Tag = 10,
}

impl EntityKind {
    /// The kind of a code, when the code is one.
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Path,
            1 => Self::Symbol,
            2 => Self::Uuid,
            3 => Self::Hash,
            4 => Self::ErrorCode,
            5 => Self::Cve,
            6 => Self::Email,
            7 => Self::Url,
            8 => Self::Person,
            9 => Self::Project,
            10 => Self::Tag,
            _ => return None,
        })
    }

    /// The kind's code.
    pub fn code(self) -> u8 {
        self as u8
    }
}

/// One entity record: 64 bytes, the design's layout.
///
/// The entity's VALUE does not live in the record: the record carries an
/// offset and a length into the values area, so a value that appears in
/// a thousand records is stored once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityRecord {
    /// The hash of the entity's kind and normalised value.
    pub entity_id: u64,
    pub file_id: u64,
    pub chunk_id: u64,
    pub kind: u8,
    pub flags: u8,
    /// The value's length in the values area.
    pub value_len: u16,
    /// The value's offset in the values area.
    pub value_offset: u32,
    /// Where the entity sits in its chunk's text.
    pub start_byte: u64,
    pub end_byte: u64,
    /// How many times the entity was seen in the chunk.
    pub count: u32,
    /// The confidence, in Q0.8.
    pub confidence_q8: u16,
    pub extractor_version: u16,
    /// The record's checksum.
    pub crc32c: u32,
    pub reserved: u32,
}

impl EntityRecord {
    /// The bytes of the record.
    pub const LEN: usize = 64;

    /// Encode the record.
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..8].copy_from_slice(&self.entity_id.to_le_bytes());
        b[8..16].copy_from_slice(&self.file_id.to_le_bytes());
        b[16..24].copy_from_slice(&self.chunk_id.to_le_bytes());
        b[24] = self.kind;
        b[25] = self.flags;
        b[26..28].copy_from_slice(&self.value_len.to_le_bytes());
        b[28..32].copy_from_slice(&self.value_offset.to_le_bytes());
        b[32..40].copy_from_slice(&self.start_byte.to_le_bytes());
        b[40..48].copy_from_slice(&self.end_byte.to_le_bytes());
        b[48..52].copy_from_slice(&self.count.to_le_bytes());
        b[52..54].copy_from_slice(&self.confidence_q8.to_le_bytes());
        b[54..56].copy_from_slice(&self.extractor_version.to_le_bytes());
        b[56..60].copy_from_slice(&self.crc32c.to_le_bytes());
        b[60..64].copy_from_slice(&self.reserved.to_le_bytes());
        b
    }

    /// Decode a record.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::LEN {
            return None;
        }
        Some(Self {
            entity_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
            file_id: u64::from_le_bytes(b[8..16].try_into().ok()?),
            chunk_id: u64::from_le_bytes(b[16..24].try_into().ok()?),
            kind: b[24],
            flags: b[25],
            value_len: u16::from_le_bytes(b[26..28].try_into().ok()?),
            value_offset: u32::from_le_bytes(b[28..32].try_into().ok()?),
            start_byte: u64::from_le_bytes(b[32..40].try_into().ok()?),
            end_byte: u64::from_le_bytes(b[40..48].try_into().ok()?),
            count: u32::from_le_bytes(b[48..52].try_into().ok()?),
            confidence_q8: u16::from_le_bytes(b[52..54].try_into().ok()?),
            extractor_version: u16::from_le_bytes(b[54..56].try_into().ok()?),
            crc32c: u32::from_le_bytes(b[56..60].try_into().ok()?),
            reserved: u32::from_le_bytes(b[60..64].try_into().ok()?),
        })
    }
}

/// The entity segment's values area.
///
/// The values are the entities' texts, back to back, and the records point
/// into them. A value that appears in a thousand records is stored once.
pub fn encode_entity_values(values: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        out.extend_from_slice(value);
    }
    out
}

/// The value at an offset, from the values area.
pub fn entity_value_at(values: &[u8], offset: u32, len: u16) -> Option<&[u8]> {
    let start = offset as usize;
    let end = start.checked_add(len as usize)?;
    values.get(start..end)
}

/// One file's knowledge: the symbols it DEFINES and the modules it IMPORTS.
///
/// The two are kept apart because they answer different questions: "who
/// defines this" and "who uses this" are not the same question, and a
/// record that mixed them could answer neither.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileKnowledge {
    pub file_id: u64,
    /// The symbols the file defines, folded.
    pub defines: Vec<Vec<u8>>,
    /// The modules the file imports, folded.
    pub imports: Vec<Vec<u8>>,
}

/// Encode the file knowledge, one file after another.
///
/// The layout is a length-prefixed sequence: a file id, then the count of
/// each list, then the values, each length-prefixed. It is explicit
/// rather than clever, because the file is read and written by two
/// processes that have to agree.
pub fn encode_file_knowledge(files: &[FileKnowledge]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for file in files {
        out.extend_from_slice(&file.file_id.to_le_bytes());
        out.extend_from_slice(&(file.defines.len() as u32).to_le_bytes());
        for value in &file.defines {
            out.extend_from_slice(&(value.len() as u16).to_le_bytes());
            out.extend_from_slice(value);
        }
        out.extend_from_slice(&(file.imports.len() as u32).to_le_bytes());
        for value in &file.imports {
            out.extend_from_slice(&(value.len() as u16).to_le_bytes());
            out.extend_from_slice(value);
        }
    }
    out
}

/// Decode the file knowledge.
pub fn decode_file_knowledge(bytes: &[u8]) -> Option<Vec<FileKnowledge>> {
    let mut at = 0usize;
    let count = read_u32(bytes, &mut at)? as usize;
    if count > (bytes.len() - at) / 16 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let file_id = read_u64(bytes, &mut at)?;
        let defines = read_values(bytes, &mut at)?;
        let imports = read_values(bytes, &mut at)?;
        out.push(FileKnowledge {
            file_id,
            defines,
            imports,
        });
    }
    Some(out)
}

/// A length-prefixed list of values.
fn read_values(bytes: &[u8], at: &mut usize) -> Option<Vec<Vec<u8>>> {
    let count = read_u32(bytes, at)? as usize;
    if count > (bytes.len() - *at) / 2 {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let len = read_u16(bytes, at)? as usize;
        let end = at.checked_add(len)?;
        out.push(bytes.get(*at..end)?.to_vec());
        *at = end;
    }
    Some(out)
}

/// A `u32` at the cursor.
fn read_u32(bytes: &[u8], at: &mut usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    let value = u32::from_le_bytes(bytes.get(*at..end)?.try_into().ok()?);
    *at = end;
    Some(value)
}

/// A `u16` at the cursor.
fn read_u16(bytes: &[u8], at: &mut usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    let value = u16::from_le_bytes(bytes.get(*at..end)?.try_into().ok()?);
    *at = end;
    Some(value)
}

/// A `u64` at the cursor.
fn read_u64(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    let value = u64::from_le_bytes(bytes.get(*at..end)?.try_into().ok()?);
    *at = end;
    Some(value)
}

/// The entity segment's payload: the records, the values, the knowledge.
///
/// The three parts have different shapes -- fixed records, a byte area and
/// a length-prefixed list -- so the payload carries a small header saying
/// where each one ends. A reader that had to guess would read a value as a
/// record, and the answer would be a plausible wrong one.
pub fn encode_entity_segment(
    records: &[EntityRecord],
    values: &[u8],
    knowledge: &[FileKnowledge],
) -> Vec<u8> {
    let knowledge_bytes = encode_file_knowledge(knowledge);
    let mut out = Vec::with_capacity(
        12 + records.len() * EntityRecord::LEN + values.len() + knowledge_bytes.len(),
    );
    out.extend_from_slice(&(records.len() as u32).to_le_bytes());
    out.extend_from_slice(&(values.len() as u32).to_le_bytes());
    out.extend_from_slice(&(knowledge_bytes.len() as u32).to_le_bytes());
    for record in records {
        out.extend_from_slice(&record.encode());
    }
    out.extend_from_slice(values);
    out.extend_from_slice(&knowledge_bytes);
    out
}

/// The three parts of an entity segment.
pub fn decode_entity_segment(
    bytes: &[u8],
) -> Option<(Vec<EntityRecord>, Vec<u8>, Vec<FileKnowledge>)> {
    let record_count = read_u32(bytes, &mut 0)? as usize;
    let values_len = read_u32(bytes, &mut 4)? as usize;
    let knowledge_len = read_u32(bytes, &mut 8)? as usize;
    let header = 12usize;
    let records_end = header.checked_add(record_count.checked_mul(EntityRecord::LEN)?)?;
    let values_end = records_end.checked_add(values_len)?;
    let knowledge_end = values_end.checked_add(knowledge_len)?;
    if bytes.len() < knowledge_end {
        return None;
    }
    let mut records = Vec::with_capacity(record_count);
    // The chunk size is named, because a path to a constant is not allowed
    // in a turbofish.
    const RECORD: usize = EntityRecord::LEN;
    for record in bytes[header..records_end].as_chunks::<RECORD>().0 {
        if record.len() != EntityRecord::LEN {
            return None;
        }
        records.push(EntityRecord::decode(record)?);
    }
    let values = bytes[records_end..values_end].to_vec();
    let knowledge = decode_file_knowledge(&bytes[values_end..knowledge_end])?;
    Some((records, values, knowledge))
}

/// One file's index state: what the index holds about it.///
/// This is the state that makes an index INCREMENTAL. Without it every
/// sync starts from nothing and re-reads every file, which is the whole
/// cost the decision key was meant to avoid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileState {
    pub file_id: u64,
    pub content_hash: [u8; 32],
    pub metadata_signature: u64,
    pub extractor_version: u16,
    pub rules_hash: u64,
    pub chunk_count: u32,
}
impl FileState {
    /// The bytes of one record.
    pub const LEN: usize = 64;

    /// Encode the record.
    pub fn encode(self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..8].copy_from_slice(&self.file_id.to_le_bytes());
        b[8..40].copy_from_slice(&self.content_hash);
        b[40..48].copy_from_slice(&self.metadata_signature.to_le_bytes());
        b[48..50].copy_from_slice(&self.extractor_version.to_le_bytes());
        b[50..52].copy_from_slice(&[0u8; 2]);
        b[52..60].copy_from_slice(&self.rules_hash.to_le_bytes());
        b[60..64].copy_from_slice(&self.chunk_count.to_le_bytes());
        b
    }

    /// Decode a record.
    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() < Self::LEN {
            return None;
        }
        Some(Self {
            file_id: u64::from_le_bytes(b[0..8].try_into().ok()?),
            content_hash: b[8..40].try_into().ok()?,
            metadata_signature: u64::from_le_bytes(b[40..48].try_into().ok()?),
            extractor_version: u16::from_le_bytes(b[48..50].try_into().ok()?),
            rules_hash: u64::from_le_bytes(b[52..60].try_into().ok()?),
            chunk_count: u32::from_le_bytes(b[60..64].try_into().ok()?),
        })
    }
}

/// Encode the file states, one after another.
pub fn encode_file_states(states: &[FileState]) -> Vec<u8> {
    let mut out = Vec::with_capacity(states.len() * FileState::LEN);
    for s in states {
        out.extend_from_slice(&s.encode());
    }
    out
}

/// Decode the file states.
pub fn decode_file_states(bytes: &[u8]) -> Option<Vec<FileState>> {
    if !bytes.len().is_multiple_of(FileState::LEN) {
        return None;
    }
    const RECORD: usize = FileState::LEN;
    let mut out = Vec::with_capacity(bytes.len() / RECORD);
    for record in bytes.as_chunks::<RECORD>().0 {
        // `as_chunks` yields the remainder too, and a remainder means the
        // length was not a whole number of records.
        if record.len() != FileState::LEN {
            return None;
        }
        out.push(FileState::decode(record)?);
    }
    Some(out)
}

/// One file's record: the identity and where the file lives.
///
/// The path is the last thing the reader needs and the first thing the
/// reader shows, so it lives here rather than being reconstructed from the
/// index. It is stored as bytes because a path is bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub file_id: u64,
    pub path: Vec<u8>,
}

/// Encode the file records, one after another.
pub fn encode_file_records(records: &[FileRecord]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in records {
        out.extend_from_slice(&r.file_id.to_le_bytes());
        out.extend_from_slice(&(r.path.len() as u32).to_le_bytes());
        out.extend_from_slice(&r.path);
    }
    out
}

/// Decode the file records.
pub fn decode_file_records(bytes: &[u8]) -> Option<Vec<FileRecord>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        if at + 12 > bytes.len() {
            return None;
        }
        let file_id = u64::from_le_bytes(bytes[at..at + 8].try_into().ok()?);
        let len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().ok()?) as usize;
        let body_at = at + 12;
        let end = body_at.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        out.push(FileRecord {
            file_id,
            path: bytes[body_at..end].to_vec(),
        });
        at = end;
    }
    Some(out)
}

/// A segment reference inside the manifest table.
pub const SEGMENT_REF_LEN: usize = 40;

/// Major version of the additive segment format. A bump is a hard stop.
pub const FORMAT_MAJOR: u16 = 2;
/// Minor version. Additive field additions bump this only.
pub const FORMAT_MINOR: u16 = 0;
/// Stored LE as `04 03 02 01`; a big-endian reader must reject the file.
pub const ENDIAN_MARKER: u32 = 0x0102_0304;

/// A `(major, minor)` format version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatVersion {
    pub major: u16,
    pub minor: u16,
}

impl FormatVersion {
    pub const CURRENT: Self = Self {
        major: FORMAT_MAJOR,
        minor: FORMAT_MINOR,
    };

    /// A reader accepts any minor of its own major: an additive field is
    /// trailing bytes this reader ignores. A different major is refused.
    pub fn readable(self) -> bool {
        self.major == FORMAT_MAJOR
    }
}

/// Which logical store a segment holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SegmentKind {
    Document = 1,
    Lexical = 2,
    Chunk = 3,
    Vector = 4,
    Entity = 5,
    NGram = 6,
    Wal = 7,
}

impl SegmentKind {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            1 => Ok(Self::Document),
            2 => Ok(Self::Lexical),
            3 => Ok(Self::Chunk),
            4 => Ok(Self::Vector),
            5 => Ok(Self::Entity),
            6 => Ok(Self::NGram),
            7 => Ok(Self::Wal),
            _ => Err(CoreError::Malformed("unknown segment kind")),
        }
    }
}

const CRC32_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xedb8_8320u32 & mask);
            bit += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
};

/// CRC32 (IEEE 802.3, reflected polynomial `0xEDB88320`) using `#![no_std]`
/// compile-time slice-by-8 lookup tables.
///
/// Header checksums cover 44-60 bytes and store block checksums cover 64 KiB
/// blocks in the `std` store crate; the 8 KiB `const` lookup tables live in
/// `.rodata` without mutable statics or `std`, keeping `rgy-core` `#![no_std]`.
#[inline]
pub fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    let (chunks, rest) = bytes.as_chunks::<8>();
    for &c in chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = CRC32_TABLES[7][(lo & 0xff) as usize]
            ^ CRC32_TABLES[6][((lo >> 8) & 0xff) as usize]
            ^ CRC32_TABLES[5][((lo >> 16) & 0xff) as usize]
            ^ CRC32_TABLES[4][((lo >> 24) & 0xff) as usize]
            ^ CRC32_TABLES[3][(hi & 0xff) as usize]
            ^ CRC32_TABLES[2][((hi >> 8) & 0xff) as usize]
            ^ CRC32_TABLES[1][((hi >> 16) & 0xff) as usize]
            ^ CRC32_TABLES[0][((hi >> 24) & 0xff) as usize];
    }
    for &b in rest {
        crc = CRC32_TABLES[0][((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc
}

/// CRC32 over an entire slice.
pub fn crc32(bytes: &[u8]) -> u32 {
    !crc32_update(0xffff_ffffu32, bytes)
}

/// CRC32 over two disjoint slices as if concatenated, without copying.
pub fn crc32_pair(head: &[u8], tail: &[u8]) -> u32 {
    !crc32_update(crc32_update(0xffff_ffffu32, head), tail)
}

/// The 64-byte header at the front of one `.rgyseg` file.
///
/// Layout (all LE):
///
/// ```text
/// 0x00..0x08  magic[8]        RGYSEG01
/// 0x08        kind:u8
/// 0x09        flags:u8        bit0 compressed, bit1 encrypted, bit2 has_vector
/// 0x0A..0x0C  major:u16
/// 0x0C..0x0E  minor:u16
/// 0x0E..0x10  reserved:u16   must be zero
/// 0x10..0x18  generation:u64
/// 0x18..0x20  record_count:u64
/// 0x20..0x28  payload_len:u64
/// 0x28..0x2C  payload_crc32:u32
/// 0x2C..0x30  header_crc32:u32  over bytes 0x00..0x2C
/// 0x30..0x40  reserved[16]   must be zero
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentHeader {
    pub kind: SegmentKind,
    pub flags: u8,
    pub version: FormatVersion,
    pub generation: u64,
    pub record_count: u64,
    pub payload_len: u64,
    pub payload_crc32: u32,
}

impl SegmentHeader {
    pub fn encode(self) -> [u8; SEGMENT_HEADER_LEN] {
        let mut b = [0u8; SEGMENT_HEADER_LEN];
        b[0..8].copy_from_slice(SEGMENT_MAGIC);
        b[8] = self.kind as u8;
        b[9] = self.flags;
        b[10..12].copy_from_slice(&self.version.major.to_le_bytes());
        b[12..14].copy_from_slice(&self.version.minor.to_le_bytes());
        b[16..24].copy_from_slice(&self.generation.to_le_bytes());
        b[24..32].copy_from_slice(&self.record_count.to_le_bytes());
        b[32..40].copy_from_slice(&self.payload_len.to_le_bytes());
        b[40..44].copy_from_slice(&self.payload_crc32.to_le_bytes());
        let h = crc32(&b[..44]);
        b[44..48].copy_from_slice(&h.to_le_bytes());
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < SEGMENT_HEADER_LEN {
            return Err(CoreError::Truncated);
        }
        if &bytes[0..8] != SEGMENT_MAGIC {
            return Err(CoreError::BadMagic);
        }
        let want = u32::from_le_bytes(bytes[44..48].try_into().unwrap());
        if want != crc32(&bytes[..44]) {
            return Err(CoreError::ChecksumMismatch);
        }
        let version = FormatVersion {
            major: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
            minor: u16::from_le_bytes(bytes[12..14].try_into().unwrap()),
        };
        if !version.readable() {
            return Err(CoreError::UnsupportedVersion {
                found: u32::from(version.major) << 16 | u32::from(version.minor),
                supported: u32::from(FORMAT_MAJOR) << 16 | u32::from(FORMAT_MINOR),
            });
        }
        if bytes[14..16].iter().any(|&b| b != 0) || bytes[48..64].iter().any(|&b| b != 0) {
            return Err(CoreError::Malformed("non-zero reserved bytes"));
        }
        Ok(Self {
            kind: SegmentKind::from_u8(bytes[8])?,
            flags: bytes[9],
            version,
            generation: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            record_count: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            payload_len: u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
            payload_crc32: u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
        })
    }
}

/// One row of the manifest's segment table (40 bytes).
///
/// ```text
/// 0x00 kind:u8  0x01 reserved:u8  0x02..0x04 seq:u16
/// 0x04..0x08 crc32:u32          0x08..0x10 generation:u64
/// 0x10..0x18 offset:u64         0x18..0x20 length:u64
/// 0x20..0x28 record_count:u64
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentRef {
    pub kind: SegmentKind,
    pub seq: u16,
    pub crc32: u32,
    pub generation: u64,
    pub offset: u64,
    pub length: u64,
    pub record_count: u64,
}

impl SegmentRef {
    pub fn encode(self) -> [u8; SEGMENT_REF_LEN] {
        let mut b = [0u8; SEGMENT_REF_LEN];
        b[0] = self.kind as u8;
        b[2..4].copy_from_slice(&self.seq.to_le_bytes());
        b[4..8].copy_from_slice(&self.crc32.to_le_bytes());
        b[8..16].copy_from_slice(&self.generation.to_le_bytes());
        b[16..24].copy_from_slice(&self.offset.to_le_bytes());
        b[24..32].copy_from_slice(&self.length.to_le_bytes());
        b[32..40].copy_from_slice(&self.record_count.to_le_bytes());
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < SEGMENT_REF_LEN {
            return Err(CoreError::Truncated);
        }
        if bytes[1] != 0 {
            return Err(CoreError::Malformed("non-zero reserved byte"));
        }
        Ok(Self {
            kind: SegmentKind::from_u8(bytes[0])?,
            seq: u16::from_le_bytes(bytes[2..4].try_into().unwrap()),
            crc32: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            generation: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            offset: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            length: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            record_count: u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
        })
    }
}

/// Decode the `count` segment references following a manifest head.
pub fn segment_table(bytes: &[u8], count: usize) -> Result<Vec<SegmentRef>> {
    let need = count
        .checked_mul(SEGMENT_REF_LEN)
        .ok_or(CoreError::Overflow)?;
    if bytes.len() < need {
        return Err(CoreError::Truncated);
    }
    let mut out = Vec::with_capacity(count);
    for row in bytes[..need].as_chunks::<SEGMENT_REF_LEN>().0 {
        out.push(SegmentRef::decode(row)?);
    }
    Ok(out)
}

/// The 64-byte generation manifest head.
///
/// ```text
/// 0x00..0x08 magic[8]  RGYMAN01
/// 0x08..0x0A major:u16  0x0A..0x0C minor:u16
/// 0x0C..0x10 endian_marker:u32 = 0x01020304
/// 0x10..0x18 generation:u64     0x18..0x20 wal_seq:u64
/// 0x20..0x28 segment_count:u64  0x28..0x30 embedded_chunks:u64
/// 0x30..0x38 eligible_chunks:u64 0x38..0x3C last_full_scan:u32
/// 0x3C..0x40 head_crc32:u32 over bytes 0x00..0x3C
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ManifestHead {
    pub version: FormatVersion,
    pub generation: u64,
    pub wal_seq: u64,
    pub segment_count: u64,
    pub embedded_chunks: u64,
    pub eligible_chunks: u64,
    pub last_full_scan: u32,
}

impl ManifestHead {
    pub fn encode(self) -> [u8; MANIFEST_HEAD_LEN] {
        let mut b = [0u8; MANIFEST_HEAD_LEN];
        b[0..8].copy_from_slice(MANIFEST_HEAD_MAGIC);
        b[8..10].copy_from_slice(&self.version.major.to_le_bytes());
        b[10..12].copy_from_slice(&self.version.minor.to_le_bytes());
        b[12..16].copy_from_slice(&ENDIAN_MARKER.to_le_bytes());
        b[16..24].copy_from_slice(&self.generation.to_le_bytes());
        b[24..32].copy_from_slice(&self.wal_seq.to_le_bytes());
        b[32..40].copy_from_slice(&self.segment_count.to_le_bytes());
        b[40..48].copy_from_slice(&self.embedded_chunks.to_le_bytes());
        b[48..56].copy_from_slice(&self.eligible_chunks.to_le_bytes());
        b[56..60].copy_from_slice(&self.last_full_scan.to_le_bytes());
        let h = crc32(&b[..60]);
        b[60..64].copy_from_slice(&h.to_le_bytes());
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < MANIFEST_HEAD_LEN {
            return Err(CoreError::Truncated);
        }
        if &bytes[0..8] != MANIFEST_HEAD_MAGIC {
            return Err(CoreError::BadMagic);
        }
        let want = u32::from_le_bytes(bytes[60..64].try_into().unwrap());
        if want != crc32(&bytes[..60]) {
            return Err(CoreError::ChecksumMismatch);
        }
        if u32::from_le_bytes(bytes[12..16].try_into().unwrap()) != ENDIAN_MARKER {
            return Err(CoreError::Malformed("endian marker"));
        }
        let version = FormatVersion {
            major: u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            minor: u16::from_le_bytes(bytes[10..12].try_into().unwrap()),
        };
        if !version.readable() {
            return Err(CoreError::UnsupportedVersion {
                found: u32::from(version.major) << 16 | u32::from(version.minor),
                supported: u32::from(FORMAT_MAJOR) << 16 | u32::from(FORMAT_MINOR),
            });
        }
        Ok(Self {
            version,
            generation: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
            wal_seq: u64::from_le_bytes(bytes[24..32].try_into().unwrap()),
            segment_count: u64::from_le_bytes(bytes[32..40].try_into().unwrap()),
            embedded_chunks: u64::from_le_bytes(bytes[40..48].try_into().unwrap()),
            eligible_chunks: u64::from_le_bytes(bytes[48..56].try_into().unwrap()),
            last_full_scan: u32::from_le_bytes(bytes[56..60].try_into().unwrap()),
        })
    }

    /// Semantic coverage in per-mille, recomputed rather than trusted.
    pub fn coverage_permille(self) -> u16 {
        if self.eligible_chunks == 0 {
            return 0;
        }
        // Round half up, so 122914/124913 reads as 98.4% rather than 98.3%.
        let n = self.embedded_chunks.min(self.eligible_chunks) * 1000;
        ((n + self.eligible_chunks / 2) / self.eligible_chunks) as u16
    }
}

/// Validate the header of an **existing** `FSIDX015` name blob.
///
/// This is the coexistence link: the new manifest may reference a name blob,
/// but it must first prove the blob really is one. The 22 sections themselves
/// stay owned by `rgy-name-core` and are never re-parsed here.
pub fn validate_name_blob(bytes: &[u8]) -> Result<()> {
    if bytes.len() < NAME_HEADER_LEN {
        return Err(CoreError::Truncated);
    }
    if &bytes[0..8] != NAME_BLOB_MAGIC {
        return Err(CoreError::BadMagic);
    }
    Ok(())
}

/// Read one of the seven LE `u64` counts from an existing name blob header.
pub fn name_header_field(bytes: &[u8], index: usize) -> Result<u64> {
    validate_name_blob(bytes)?;
    if index >= NAME_HEADER_FIELDS {
        return Err(CoreError::Malformed("name header field index"));
    }
    let at = 8 + index * 8;
    Ok(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_known_vector() {
        // CRC32 of "123456789" is 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    fn sample_header() -> SegmentHeader {
        SegmentHeader {
            kind: SegmentKind::Lexical,
            flags: 0b100,
            version: FormatVersion::CURRENT,
            generation: 42,
            record_count: 1_234,
            payload_len: 65_536,
            payload_crc32: 0xdead_beef,
        }
    }

    #[test]
    fn segment_header_round_trip() {
        let bytes = sample_header().encode();
        assert_eq!(bytes.len(), 64);
        assert_eq!(&bytes[0..8], SEGMENT_MAGIC);
        assert_eq!(SegmentHeader::decode(&bytes).unwrap(), sample_header());
    }

    #[test]
    fn a_torn_header_is_refused() {
        let mut bytes = sample_header().encode();
        bytes[20] ^= 0x01; // generation, inside the checksummed region
        assert_eq!(
            SegmentHeader::decode(&bytes),
            Err(CoreError::ChecksumMismatch)
        );
        let short = &bytes[..63];
        assert_eq!(SegmentHeader::decode(short), Err(CoreError::Truncated));
    }

    #[test]
    fn a_newer_major_is_refused_with_its_version_named() {
        let mut bytes = sample_header().encode();
        bytes[10..12].copy_from_slice(&9u16.to_le_bytes());
        let h = crc32(&bytes[..44]);
        bytes[44..48].copy_from_slice(&h.to_le_bytes());
        let err = SegmentHeader::decode(&bytes).unwrap_err();
        assert!(matches!(err, CoreError::UnsupportedVersion { found, .. } if found >> 16 == 9));
    }

    #[test]
    fn an_additive_minor_still_reads() {
        let mut h = sample_header();
        h.version.minor = 7;
        let bytes = h.encode();
        assert_eq!(SegmentHeader::decode(&bytes).unwrap().version.minor, 7);
    }

    #[test]
    fn manifest_head_round_trip_and_coverage() {
        let head = ManifestHead {
            version: FormatVersion::CURRENT,
            generation: 123,
            wal_seq: 9_001,
            segment_count: 4,
            embedded_chunks: 122_914,
            eligible_chunks: 124_913,
            last_full_scan: 1_762_000_000,
        };
        let bytes = head.encode();
        assert_eq!(bytes.len(), 64);
        assert_eq!(ManifestHead::decode(&bytes).unwrap(), head);
        // 122914/124913 = 98.4%
        assert_eq!(head.coverage_permille(), 984);
    }

    #[test]
    fn segment_table_round_trip() {
        let refs = [
            SegmentRef {
                kind: SegmentKind::Chunk,
                seq: 0,
                crc32: 0x1111_2222,
                generation: 7,
                offset: 64,
                length: 4096,
                record_count: 32,
            },
            SegmentRef {
                kind: SegmentKind::Vector,
                seq: 1,
                crc32: 0x3333_4444,
                generation: 7,
                offset: 4160,
                length: 8192,
                record_count: 32,
            },
        ];
        let mut bytes = Vec::new();
        for r in refs {
            bytes.extend_from_slice(&r.encode());
        }
        assert_eq!(segment_table(&bytes, 2).unwrap().as_slice(), &refs);
        assert_eq!(segment_table(&bytes[..5], 2), Err(CoreError::Truncated));
    }

    #[test]
    fn the_existing_name_blob_is_recognised() {
        let mut blob = [0u8; NAME_HEADER_LEN];
        blob[0..8].copy_from_slice(NAME_BLOB_MAGIC);
        blob[8..16].copy_from_slice(&5_000_000u64.to_le_bytes());
        assert_eq!(validate_name_blob(&blob), Ok(()));
        assert_eq!(name_header_field(&blob, 0), Ok(5_000_000));
        assert_eq!(
            name_header_field(&blob, 7),
            Err(CoreError::Malformed("name header field index"))
        );
        blob[0] = b'X';
        assert_eq!(validate_name_blob(&blob), Err(CoreError::BadMagic));
    }

    /// The entity segment round-trips.
    ///
    /// The three parts have different shapes, so the codec has to say where
    /// each one ends -- and a codec that says it wrong reads a value as a
    /// record and answers with a plausible wrong thing.
    #[test]
    fn the_entity_segment_round_trips() {
        let records = vec![
            EntityRecord {
                entity_id: 7,
                file_id: 9,
                chunk_id: 11,
                kind: EntityKind::Symbol.code(),
                flags: 0,
                value_len: 5,
                value_offset: 0,
                start_byte: 10,
                end_byte: 15,
                count: 1,
                confidence_q8: 128,
                extractor_version: 1,
                crc32c: 0,
                reserved: 0,
            },
            EntityRecord {
                entity_id: 8,
                file_id: 9,
                chunk_id: 12,
                kind: EntityKind::Path.code(),
                flags: 0,
                value_len: 4,
                value_offset: 5,
                start_byte: 0,
                end_byte: 4,
                count: 2,
                confidence_q8: 128,
                extractor_version: 1,
                crc32c: 0,
                reserved: 0,
            },
        ];
        let values = b"alphaone/x".to_vec();
        let knowledge = vec![FileKnowledge {
            file_id: 9,
            defines: vec![b"alpha".to_vec()],
            imports: vec![b"one".to_vec(), b"x".to_vec()],
        }];

        let bytes = encode_entity_segment(&records, &values, &knowledge);
        let (read_records, read_values, read_knowledge) =
            decode_entity_segment(&bytes).expect("the segment decodes");

        assert_eq!(read_records, records);
        assert_eq!(read_values, values);
        assert_eq!(read_knowledge, knowledge);
        assert_eq!(
            entity_value_at(&read_values, 0, 5),
            Some(b"alpha".as_slice()),
            "the value is where the record says it is"
        );
        assert_eq!(
            entity_value_at(&read_values, 5, 4),
            Some(b"one/".as_slice()),
            "the second value is where its record says it is"
        );
    }

    /// A truncated entity segment is refused, not misread.
    #[test]
    fn a_truncated_entity_segment_is_refused() {
        let bytes = encode_entity_segment(
            &[EntityRecord {
                entity_id: 1,
                file_id: 1,
                chunk_id: 1,
                kind: 0,
                flags: 0,
                value_len: 0,
                value_offset: 0,
                start_byte: 0,
                end_byte: 0,
                count: 1,
                confidence_q8: 0,
                extractor_version: 1,
                crc32c: 0,
                reserved: 0,
            }],
            &[],
            &[],
        );
        assert!(decode_entity_segment(&bytes[..bytes.len() - 4]).is_none());
        assert!(decode_entity_segment(&bytes).is_some());
    }

    #[test]
    fn absurd_knowledge_count_is_refused_without_oom() {
        assert!(decode_file_knowledge(&[0xff, 0xff, 0xff, 0xff]).is_none());
    }

    #[test]
    fn chunk_record_roundtrips_u64_text_offset_and_legacy_zero_hi() {
        let wide_offset = (1u64 << 33) + 12_345;
        let record = ChunkRecord128 {
            chunk_id: 42,
            file_id: 99,
            text_hash: [7u8; 32],
            start_byte: 100,
            end_byte: 250,
            ordinal: 3,
            text_offset: wide_offset,
            text_len: 150,
            flags: FLAG_RENDERED,
            lang: 2,
            lang_conf_q8: 200,
            lang_flags: 1,
        };
        let encoded = record.encode();
        let decoded = ChunkRecord128::decode(&encoded).expect("chunk decodes");
        assert_eq!(decoded, record);

        // Zeroing the high 32 bits recovers the legacy u32 low offset cleanly.
        let mut legacy = encoded;
        legacy[84..88].fill(0);
        let decoded_legacy = ChunkRecord128::decode(&legacy).expect("legacy decodes");
        assert_eq!(decoded_legacy.text_offset, 12_345);
    }

    #[test]
    fn slice_by_8_crc32_matches_bitwise_reference() {
        fn bitwise_ref(bytes: &[u8]) -> u32 {
            let mut crc = 0xffff_ffffu32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
                }
            }
            !crc
        }

        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        let mut buf = Vec::with_capacity(1024);
        let mut state = 0x1234_5678_9abc_def0u64;
        for _ in 0..1024 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            buf.push((state >> 32) as u8);
        }

        for len in 0..=64 {
            assert_eq!(crc32(&buf[..len]), bitwise_ref(&buf[..len]), "len={len}");
        }
        assert_eq!(crc32(&buf), bitwise_ref(&buf));
    }
}
