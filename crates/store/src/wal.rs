// SPDX-License-Identifier: Apache-2.0

//! The write-ahead log.
//!
//! The log is the only part of the index that is **mutated in place**, and
//! it is the part that has to survive a power cut. Every record is
//! self-describing and checksummed, so a torn tail is detected and
//! truncated rather than read as data.
//!
//! The record format is deliberately small:
//!
//! ```text
//! +---------------+---------------+---------------+---------+
//! | len: u32      | crc32c: u32   | seq: u64      | kind:u8|  <- header
//! +---------------+---------------+---------------+---------+
//! | payload: len bytes                                    |
//! +--------------------------------------------------------+
//! ```
//!
//! `len` counts the payload only, so a reader walks the log without
//! knowing what any record means, and `crc32c` covers the kind byte and the
//! payload. The header is 17 bytes and is not padded: the log is written
//! once, in order, and is read once.

use alloc::vec::Vec;

use rgy_core::format::crc32;

/// The magic at the front of a log file.
pub const WAL_MAGIC: &[u8; 8] = b"RGYWAL01";
/// The bytes of a record header: len, crc32c, seq, kind.
pub const WAL_HEADER_LEN: usize = 4 + 4 + 8 + 1;

/// What a log record says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WalKind {
    /// A piece of work is about to start.
    Started = 1,
    /// A piece of work finished.
    Committed = 2,
    /// The lexical records of a document are durable.
    LexCommitted = 3,
    /// A chunk needs a vector.
    EmbedIntent = 4,
    /// A chunk is gone.
    Tombstone = 5,
    /// The generation is published.
    Generation = 6,
    /// The reader is being told to start over.
    Rescan = 7,
}

impl WalKind {
    /// The kind a byte names.
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Started),
            2 => Some(Self::Committed),
            3 => Some(Self::LexCommitted),
            4 => Some(Self::EmbedIntent),
            5 => Some(Self::Tombstone),
            6 => Some(Self::Generation),
            7 => Some(Self::Rescan),
            _ => None,
        }
    }
}

/// One record in the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub seq: u64,
    pub kind: WalKind,
    pub payload: Vec<u8>,
}

/// A reader over a log's bytes.
///
/// The reader stops at the first record whose checksum or length does not
/// hold: that is the torn tail, and everything after it is unreachable.
#[derive(Debug, Clone)]
pub struct WalReader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> WalReader<'a> {
    /// A reader over a log's bytes, past the magic.
    pub fn new(bytes: &'a [u8]) -> Option<Self> {
        if bytes.len() < WAL_MAGIC.len() || &bytes[..WAL_MAGIC.len()] != WAL_MAGIC.as_slice() {
            return None;
        }
        Some(Self {
            bytes: &bytes[WAL_MAGIC.len()..],
            at: 0,
        })
    }

    /// How many bytes of the log are readable.
    pub fn readable(&self) -> usize {
        self.at
    }

    /// Whether the log ended cleanly: the reader consumed every byte.
    pub fn is_complete(&self) -> bool {
        self.at == self.bytes.len()
    }

    /// The next record, or `None` at the end or at a torn record.
    pub fn next_record(&mut self) -> Option<WalRecord> {
        if self.at + WAL_HEADER_LEN > self.bytes.len() {
            return None;
        }
        let h = &self.bytes[self.at..self.at + WAL_HEADER_LEN];
        let len = u32::from_le_bytes(h[0..4].try_into().unwrap()) as usize;
        let crc = u32::from_le_bytes(h[4..8].try_into().unwrap());
        let seq = u64::from_le_bytes(h[8..16].try_into().unwrap());
        let kind = h[16];
        let body_at = self.at + WAL_HEADER_LEN;
        if body_at + len > self.bytes.len() {
            return None;
        }
        let body = &self.bytes[body_at..body_at + len];
        // The checksum covers the kind byte and the payload: the two things
        // the record says, as opposed to the framing.
        let mut covered = Vec::with_capacity(1 + len);
        covered.push(kind);
        covered.extend_from_slice(body);
        if crc32(&covered) != crc {
            return None;
        }
        let kind = WalKind::from_u8(kind)?;
        self.at = body_at + len;
        Some(WalRecord {
            seq,
            kind,
            payload: body.to_vec(),
        })
    }
}

/// Encode a record into a buffer, header and all.
pub fn encode_record(out: &mut Vec<u8>, seq: u64, kind: WalKind, payload: &[u8]) {
    let mut covered = Vec::with_capacity(1 + payload.len());
    covered.push(kind as u8);
    covered.extend_from_slice(payload);
    let crc = crc32(&covered);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.push(kind as u8);
    out.extend_from_slice(payload);
}

/// Encode a whole log: the magic and then the records.
pub fn encode_log(records: &[(u64, WalKind, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(WAL_MAGIC);
    for (seq, kind, payload) in records {
        encode_record(&mut out, *seq, *kind, payload);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn a_record_round_trips() {
        let mut buf = Vec::new();
        encode_record(&mut buf, 7, WalKind::LexCommitted, b"doc=1");
        let mut log = Vec::new();
        log.extend_from_slice(WAL_MAGIC);
        log.extend_from_slice(&buf);
        let mut reader = WalReader::new(&log).unwrap();
        let rec = reader.next_record().unwrap();
        assert_eq!(rec.seq, 7);
        assert_eq!(rec.kind, WalKind::LexCommitted);
        assert_eq!(rec.payload, b"doc=1");
        assert!(reader.next_record().is_none());
        assert!(reader.is_complete());
    }

    #[test]
    fn several_records_read_in_order() {
        let log = encode_log(&[
            (1, WalKind::Started, b"a".to_vec()),
            (2, WalKind::Committed, b"bb".to_vec()),
            (3, WalKind::EmbedIntent, b"ccc".to_vec()),
        ]);
        let mut reader = WalReader::new(&log).unwrap();
        let mut kinds = Vec::new();
        while let Some(rec) = reader.next_record() {
            kinds.push((rec.seq, rec.kind, rec.payload.len()));
        }
        assert_eq!(kinds.len(), 3);
        assert_eq!(kinds[0].0, 1);
        assert_eq!(kinds[2].2, 3);
        assert!(reader.is_complete());
    }

    #[test]
    fn a_torn_tail_stops_the_reader_instead_of_being_read() {
        let mut log = encode_log(&[
            (1, WalKind::Started, b"a".to_vec()),
            (2, WalKind::Committed, b"bb".to_vec()),
        ]);
        // Cut the last record in half.
        log.truncate(log.len() - 3);
        let mut reader = WalReader::new(&log).unwrap();
        assert_eq!(reader.next_record().unwrap().seq, 1);
        assert!(reader.next_record().is_none());
        assert!(!reader.is_complete());
    }

    #[test]
    fn a_corrupt_payload_stops_the_reader() {
        let mut log = encode_log(&[(1, WalKind::Started, b"payload".to_vec())]);
        // Flip a byte in the payload.
        let at = log.len() - 1;
        log[at] ^= 0x01;
        let mut reader = WalReader::new(&log).unwrap();
        assert!(reader.next_record().is_none());
    }

    #[test]
    fn a_log_without_its_magic_is_refused() {
        assert!(WalReader::new(b"not a log").is_none());
        assert!(WalReader::new(b"").is_none());
    }

    #[test]
    fn an_unknown_kind_is_refused() {
        let mut log = Vec::new();
        log.extend_from_slice(WAL_MAGIC);
        let mut covered = vec![99u8];
        covered.extend_from_slice(b"x");
        log.extend_from_slice(&1u32.to_le_bytes());
        log.extend_from_slice(&crc32(&covered).to_le_bytes());
        log.extend_from_slice(&1u64.to_le_bytes());
        log.push(99);
        log.push(b'x');
        let mut reader = WalReader::new(&log).unwrap();
        assert!(reader.next_record().is_none());
    }

    #[test]
    fn the_magic_is_the_documented_one() {
        assert_eq!(WAL_MAGIC, b"RGYWAL01");
        assert_eq!(WAL_HEADER_LEN, 17);
    }
}
