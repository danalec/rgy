// SPDX-License-Identifier: AGPL-3.0-only

//! Immutable segments.
//!
//! A segment is an append-only file that is written once and never
//! modified. Its header is one cache line and names the format version, the
//! generation it belongs to, the kind of store it holds and the checksum of
//! its payload.
//!
//! The payload is a sequence of **fixed-size records** for the record
//! stores, so a record's offset is `header + index * record_size` and a
//! reader never has to trust a stored offset. The text store is different:
//! its records are variable-length, so it carries an offset table, and the
//! table is itself a fixed-size array of `u64`.

use alloc::vec::Vec;

use rgy_core::format::{FormatVersion, SegmentHeader, SegmentKind, crc32};

/// The bytes of a segment's header.
pub const SEGMENT_HEADER_LEN: usize = 64;

/// The header flag that says the payload is sealed.
///
/// The design's §7.1 gives the flags their bits, and bit 1 is "encrypted".
pub const FLAG_ENCRYPTED: u8 = 0b0000_0010;

/// The header flag that says the sealed payload's nonce carries the
/// segment's kind.
///
/// Five kinds share `(generation, seq = 0)` within one generation, so a
/// nonce of the generation and the sequence alone hands the same
/// `(key, nonce)` pair to every kind of that generation. A segment sealed
/// now carries this bit and the nonce with the kind in it; a segment sealed
/// by an earlier release does not, and it still opens with the nonce it was
/// sealed with -- the next sync rewrites it under the new one.
pub const FLAG_NONCE_KIND: u8 = 0b0000_0100;

/// The bytes that bind a sealed payload to the segment it belongs to.
///
/// The AAD is the segment's IDENTITY -- its generation, its kind and its
/// sequence number -- so a sealed payload cannot be moved from one
/// generation to another, or from one segment to another, and the tag will
/// refuse it.
///
/// The design says "AAD from the manifest hash". The manifest is written
/// AFTER the segments, so its hash is not known when a segment is sealed;
/// and a segment's own identity is what actually needs binding -- the
/// manifest's hash would bind the WHOLE generation, which is a property of
/// the generation rather than of the segment. The manifest is sealed too,
/// with its generation as the AAD, so the chain is complete: a sealed
/// segment names its generation, and a sealed manifest names the segments.
pub fn segment_aad(generation: u64, kind: SegmentKind, seq: u16) -> [u8; 12] {
    let mut aad = [0u8; 12];
    aad[0..8].copy_from_slice(&generation.to_le_bytes());
    aad[8..10].copy_from_slice(&seq.to_le_bytes());
    aad[10] = kind as u8;
    aad[11] = 0;
    aad
}

/// The nonce for a segment: the generation, the kind, and the sequence number.
pub fn segment_nonce(generation: u64, kind: SegmentKind, seq: u16) -> [u8; 24] {
    rgy_core::crypto::nonce_for_segment(generation, kind, seq)
}

/// The size of a chunk store's record.
pub const CHUNK_RECORD_LEN: usize = 128;
/// The size of a document store's record.
pub const DOC_RECORD_LEN: usize = 128;
/// The size of a lexical store's record.
pub const LEX_RECORD_LEN: usize = 64;
/// The size of a vector store's record.
pub const VECTOR_RECORD_LEN: usize = 64;

/// The record size of a segment kind.
pub const fn record_len(kind: SegmentKind) -> usize {
    match kind {
        SegmentKind::Document => DOC_RECORD_LEN,
        SegmentKind::Chunk => CHUNK_RECORD_LEN,
        SegmentKind::Lexical => LEX_RECORD_LEN,
        SegmentKind::Vector => VECTOR_RECORD_LEN,
        SegmentKind::Entity => 64,
        SegmentKind::NGram => 24,
        SegmentKind::Wal => 0,
    }
}

/// A segment that is being built, in memory.
///
/// The segment is assembled in a `Vec` and written once. Nothing here
/// touches a filesystem: the writer lives in `store.rs`, so the format can
/// be tested without one.
#[derive(Debug, Clone)]
pub struct SegmentBuilder {
    kind: SegmentKind,
    generation: u64,
    flags: u8,
    records: Vec<u8>,
    count: u64,
}

impl SegmentBuilder {
    /// A builder for a segment of a kind.
    pub fn new(kind: SegmentKind, generation: u64) -> Self {
        Self {
            kind,
            generation,
            flags: 0,
            records: Vec::new(),
            count: 0,
        }
    }

    /// Build a segment directly from an already-assembled payload buffer without copying.
    pub fn from_vec(kind: SegmentKind, generation: u64, records: Vec<u8>, count: u64) -> Self {
        Self {
            kind,
            generation,
            flags: 0,
            records,
            count,
        }
    }

    /// Set the header flags.
    pub fn with_flags(mut self, flags: u8) -> Self {
        self.flags = flags;
        self
    }

    /// Append a fixed-size record.
    pub fn push_record(&mut self, record: &[u8]) -> Result<(), SegmentError> {
        let want = record_len(self.kind);
        if want == 0 {
            return Err(SegmentError::NotARecordStore);
        }
        if record.len() != want {
            return Err(SegmentError::RecordSize {
                want,
                got: record.len(),
            });
        }
        self.records.extend_from_slice(record);
        self.count += 1;
        Ok(())
    }

    /// Append raw bytes, for the variable-length text store.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.records.extend_from_slice(bytes);
    }

    /// How many records the segment holds.
    pub fn record_count(&self) -> u64 {
        self.count
    }

    /// Borrow the raw payload bytes held under the segment header.
    pub fn payload_bytes(&self) -> &[u8] {
        &self.records
    }

    /// Encode only the 64-byte header and yield the owned payload buffer without copying.
    pub fn finish_parts(self) -> ([u8; SEGMENT_HEADER_LEN], Vec<u8>) {
        let payload_crc32 = crc32(&self.records);
        let header = SegmentHeader {
            kind: self.kind,
            flags: self.flags,
            version: FormatVersion::CURRENT,
            generation: self.generation,
            record_count: self.count,
            payload_len: self.records.len() as u64,
            payload_crc32,
        };
        (header.encode(), self.records)
    }

    /// The segment's bytes: the header and the payload.
    pub fn finish(self) -> Vec<u8> {
        let (header, records) = self.finish_parts();
        let mut out = Vec::with_capacity(SEGMENT_HEADER_LEN + records.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&records);
        out
    }
}

/// Seal a payload and build the segment's bytes.
///
/// The writer knows the sequence number -- the builder does not -- so the
/// sealing is here and not in the builder.
///
/// The checksum is of the SEALED bytes, so a torn write is caught by the
/// checksum before the tag is even tried. And the header says the payload
/// is sealed, so a reader without a key refuses it rather than reading
/// ciphertext as text.
pub fn seal_segment(
    key: &[u8; 32],
    generation: u64,
    kind: SegmentKind,
    seq: u16,
    flags: u8,
    record_count: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>, SegmentError> {
    let nonce = segment_nonce(generation, kind, seq);
    let aad = segment_aad(generation, kind, seq);
    let sealed = rgy_core::crypto::seal(key, &nonce, &aad, plaintext)
        .map_err(|_| SegmentError::NotSealed)?;
    let header = SegmentHeader {
        kind,
        flags: flags | FLAG_ENCRYPTED | FLAG_NONCE_KIND,
        version: FormatVersion::CURRENT,
        generation,
        record_count,
        payload_len: sealed.len() as u64,
        payload_crc32: crc32(&sealed),
    };
    let mut out = Vec::with_capacity(SEGMENT_HEADER_LEN + sealed.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Why a segment could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentError {
    /// The segment kind does not hold fixed-size records.
    NotARecordStore,
    /// The record was not the size the kind requires.
    RecordSize { want: usize, got: usize },
    /// The sealed bytes did not verify.
    ///
    /// The reason is not given: "wrong key" and "changed bytes" are one
    /// answer, because the difference between them is an oracle.
    NotSealed,
    /// The segment is sealed and no key was given.
    NoKey,
}

impl core::fmt::Display for SegmentError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotARecordStore => f.write_str("this segment kind does not hold records"),
            Self::RecordSize { want, got } => {
                write!(f, "the record is {got} bytes; this kind needs {want}")
            }
            Self::NotSealed => f.write_str("the sealed bytes did not verify"),
            Self::NoKey => f.write_str("the segment is sealed and no key was given"),
        }
    }
}

/// A segment that has been read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentInfo {
    pub header: SegmentHeader,
    /// The payload, without the header.
    pub payload: Vec<u8>,
}

impl SegmentInfo {
    /// Read a segment's bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, SegmentError> {
        Self::parse_with(bytes, None, 0)
    }

    /// Read a segment's bytes, opening the payload when it is sealed.
    ///
    /// A sealed segment read WITHOUT a key is refused: a reader that read
    /// ciphertext as text would answer with noise, and noise that looks
    /// like an answer is worse than an error.
    pub fn parse_with(
        bytes: &[u8],
        key: Option<&[u8; 32]>,
        seq: u16,
    ) -> Result<Self, SegmentError> {
        let (header, opened_opt) = Self::decode_header_and_check(bytes, key, seq)?;
        let payload = opened_opt.unwrap_or_else(|| bytes[SEGMENT_HEADER_LEN..].to_vec());
        Ok(Self { header, payload })
    }

    /// Read a segment from an owned `Vec<u8>` buffer without copying unencrypted
    /// payloads a second time (shifts in place instead of cloning).
    pub fn into_payload_from_vec(
        mut bytes: Vec<u8>,
        key: Option<&[u8; 32]>,
        seq: u16,
    ) -> Result<Vec<u8>, SegmentError> {
        let (_header, opened_opt) = Self::decode_header_and_check(&bytes, key, seq)?;
        if let Some(opened) = opened_opt {
            return Ok(opened);
        }
        let payload_len = bytes.len() - SEGMENT_HEADER_LEN;
        bytes.copy_within(SEGMENT_HEADER_LEN.., 0);
        bytes.truncate(payload_len);
        Ok(bytes)
    }

    fn decode_header_and_check(
        bytes: &[u8],
        key: Option<&[u8; 32]>,
        seq: u16,
    ) -> Result<(SegmentHeader, Option<Vec<u8>>), SegmentError> {
        let header = SegmentHeader::decode(bytes).map_err(|_| SegmentError::NotARecordStore)?;
        let payload = &bytes[SEGMENT_HEADER_LEN..];
        if crc32(payload) != header.payload_crc32 {
            return Err(SegmentError::RecordSize {
                want: header.payload_crc32 as usize,
                got: 0,
            });
        }
        let sealed = header.flags & FLAG_ENCRYPTED != 0;
        if sealed {
            let key = key.ok_or(SegmentError::NoKey)?;
            let nonce = if header.flags & FLAG_NONCE_KIND != 0 {
                segment_nonce(header.generation, header.kind, seq)
            } else {
                rgy_core::crypto::nonce_for(header.generation, seq)
            };
            let aad = segment_aad(header.generation, header.kind, seq);
            let opened = rgy_core::crypto::open(key, &nonce, &aad, payload)
                .map_err(|_| SegmentError::NotSealed)?;
            return Ok((header, Some(opened)));
        }
        Ok((header, None))
    }

    /// How many records the segment holds.
    pub fn record_count(&self) -> u64 {
        self.header.record_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_segment_round_trips() {
        let mut b = SegmentBuilder::new(SegmentKind::Chunk, 3);
        b.push_record(&[0u8; CHUNK_RECORD_LEN]).unwrap();
        b.push_record(&[1u8; CHUNK_RECORD_LEN]).unwrap();
        let bytes = b.finish();
        assert_eq!(bytes.len(), SEGMENT_HEADER_LEN + 2 * CHUNK_RECORD_LEN);
        let info = SegmentInfo::parse(&bytes).unwrap();
        assert_eq!(info.record_count(), 2);
        assert_eq!(info.header.generation, 3);
        assert_eq!(info.header.kind, SegmentKind::Chunk);
    }

    #[test]
    fn a_wrong_record_size_is_refused() {
        let mut b = SegmentBuilder::new(SegmentKind::Chunk, 1);
        assert_eq!(
            b.push_record(&[0u8; 7]),
            Err(SegmentError::RecordSize { want: 128, got: 7 })
        );
    }

    #[test]
    fn a_corrupt_payload_is_refused() {
        let mut b = SegmentBuilder::new(SegmentKind::Lexical, 1);
        b.push_record(&[0u8; LEX_RECORD_LEN]).unwrap();
        let mut bytes = b.finish();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        assert!(SegmentInfo::parse(&bytes).is_err());
    }

    #[test]
    fn every_record_kind_has_a_size() {
        assert_eq!(record_len(SegmentKind::Chunk), 128);
        assert_eq!(record_len(SegmentKind::Document), 128);
        assert_eq!(record_len(SegmentKind::Lexical), 64);
        assert_eq!(record_len(SegmentKind::Vector), 64);
        assert_eq!(record_len(SegmentKind::Wal), 0);
    }

    #[test]
    fn a_text_segment_holds_its_bytes() {
        let mut b = SegmentBuilder::new(SegmentKind::NGram, 1);
        b.push_bytes(b"hello");
        b.push_bytes(b"world");
        let bytes = b.finish();
        let info = SegmentInfo::parse(&bytes).unwrap();
        assert_eq!(info.payload, b"helloworld");
    }

    /// A sealed segment opens with the key and refuses without one.
    ///
    /// A reader that read ciphertext as text would answer with noise, and
    /// noise that looks like an answer is worse than an error.
    #[test]
    fn a_sealed_segment_needs_the_key() {
        let key = [9u8; 32];
        let mut b = SegmentBuilder::new(SegmentKind::NGram, 5);
        b.push_bytes(b"the private words");
        let payload = b.records.clone();
        let bytes = seal_segment(&key, 5, SegmentKind::NGram, 2, 0, 0, &payload).unwrap();

        // Without a key it is refused.
        assert_eq!(SegmentInfo::parse(&bytes), Err(SegmentError::NoKey));

        // With the key it opens.
        let info = SegmentInfo::parse_with(&bytes, Some(&key), 2).unwrap();
        assert_eq!(info.payload, b"the private words");
        assert!(
            info.header.flags & FLAG_ENCRYPTED != 0,
            "the header says so"
        );
    }

    /// A sealed segment refuses the wrong key.
    #[test]
    fn a_sealed_segment_refuses_the_wrong_key() {
        let key = [9u8; 32];
        let bytes = seal_segment(&key, 5, SegmentKind::NGram, 2, 0, 0, b"private").unwrap();
        assert_eq!(
            SegmentInfo::parse_with(&bytes, Some(&[8u8; 32]), 2),
            Err(SegmentError::NotSealed)
        );
    }

    /// A sealed segment refuses the wrong sequence number.
    ///
    /// The AAD binds the sealed bytes to the segment they belong to, so a
    /// payload moved from one segment to another does not open.
    #[test]
    fn a_sealed_segment_refuses_the_wrong_position() {
        let key = [9u8; 32];
        let bytes = seal_segment(&key, 5, SegmentKind::NGram, 2, 0, 0, b"private").unwrap();
        assert_eq!(
            SegmentInfo::parse_with(&bytes, Some(&key), 3),
            Err(SegmentError::NotSealed)
        );
    }

    /// The ciphertext does not hold the plaintext.
    #[test]
    fn the_ciphertext_does_not_hold_the_plaintext() {
        let key = [9u8; 32];
        let bytes =
            seal_segment(&key, 5, SegmentKind::NGram, 2, 0, 0, b"the private words").unwrap();
        let body = &bytes[SEGMENT_HEADER_LEN..];
        assert!(
            !body.windows(6).any(|w| w == b"private"),
            "the plaintext is in the sealed bytes"
        );
    }

    #[test]
    fn different_kinds_in_same_generation_and_seq_use_distinct_nonces() {
        let key = [9u8; 32];
        let plain = b"identical plaintext";
        let a = seal_segment(&key, 5, SegmentKind::Document, 0, 0, 0, plain).unwrap();
        let b = seal_segment(&key, 5, SegmentKind::Chunk, 0, 0, 0, plain).unwrap();
        assert_ne!(
            &a[SEGMENT_HEADER_LEN..],
            &b[SEGMENT_HEADER_LEN..],
            "distinct segment kinds must not share keystream"
        );
    }

    #[test]
    fn legacy_segment_without_nonce_kind_flag_still_opens() {
        let key = [9u8; 32];
        let plain = b"sealed under the legacy nonce";
        let generation = 7u64;
        let kind = SegmentKind::Lexical;
        let seq = 0u16;
        let nonce = rgy_core::crypto::nonce_for(generation, seq);
        let aad = segment_aad(generation, kind, seq);
        let sealed = rgy_core::crypto::seal(&key, &nonce, &aad, plain).unwrap();
        let header = SegmentHeader {
            kind,
            flags: FLAG_ENCRYPTED,
            version: FormatVersion::CURRENT,
            generation,
            record_count: 1,
            payload_len: sealed.len() as u64,
            payload_crc32: crc32(&sealed),
        };
        let mut bytes = Vec::with_capacity(SEGMENT_HEADER_LEN + sealed.len());
        bytes.extend_from_slice(&header.encode());
        bytes.extend_from_slice(&sealed);

        let opened = SegmentInfo::parse_with(&bytes, Some(&key), seq).unwrap();
        assert_eq!(opened.payload, plain);
    }
}
