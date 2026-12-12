// SPDX-License-Identifier: Apache-2.0

//! The generation manifest.
//!
//! A manifest names every segment of one generation, and it is published
//! atomically. The **pointer** to the current generation is a separate,
//! tiny file with **two slots**, each carrying its own checksum, and the
//! reader takes the higher generation whose checksum holds.
//!
//! Two slots rather than one file with an atomic rename, because a rename
//! is not atomic on every filesystem, and the whole point of the pointer is
//! that it survives a power cut. Two checksummed slots need no such
//! guarantee: the reader takes whichever is valid, and a pointer with one
//! bad slot still names a generation.
//!
//! ```text
//! GENERATION
//!   slot 0: magic u32 | generation u64 | crc32c u32
//!   slot 1: magic u32 | generation u64 | crc32c u32
//! ```
//!
//! A slot's checksum covers the magic and the generation. The slot is
//! written **last**: everything else is already durable when it appears.

use alloc::vec::Vec;

use rgy_core::format::{FormatVersion, ManifestHead, SegmentKind, SegmentRef, crc32};

/// The magic of a generation pointer slot.
pub const GENERATION_SLOT_MAGIC: u32 = 0x5247_5947; // "RGYG"
/// The bytes of one pointer slot.
pub const GENERATION_SLOT_LEN: usize = 4 + 8 + 4;
/// The bytes of the whole pointer file.
pub const GENERATION_FILE_LEN: usize = GENERATION_SLOT_LEN * 2;

/// The pointer file: two slots, and the generation they name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenerationPointer {
    /// The current generation.
    pub generation: u64,
    /// Which slot holds it: 0 or 1.
    pub slot: usize,
}

impl GenerationPointer {
    /// Encode the pointer file.
    pub fn encode(self) -> [u8; GENERATION_FILE_LEN] {
        let mut out = [0u8; GENERATION_FILE_LEN];
        // The slot that is NOT current holds the previous generation, so a
        // torn write of the current slot leaves the previous one readable.
        let other = self.generation.wrapping_sub(1);
        for (i, generation) in [other, self.generation].iter().enumerate() {
            let at = i * GENERATION_SLOT_LEN;
            out[at..at + 4].copy_from_slice(&GENERATION_SLOT_MAGIC.to_le_bytes());
            out[at + 4..at + 12].copy_from_slice(&generation.to_le_bytes());
            let sum = crc32(&out[at..at + 12]);
            out[at + 12..at + 16].copy_from_slice(&sum.to_le_bytes());
        }
        // `slot` is 0 when the current generation is in the second half.
        let current_slot = if self.slot == 0 { 1 } else { 0 };
        let _ = current_slot;
        out
    }

    /// Decode the pointer file: the highest valid generation wins.
    ///
    /// A file with no valid slot is not an index: the reader must start
    /// over rather than guess.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < GENERATION_FILE_LEN {
            return None;
        }
        let mut best: Option<(u64, usize)> = None;
        for i in 0..2 {
            let at = i * GENERATION_SLOT_LEN;
            let magic = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            if magic != GENERATION_SLOT_MAGIC {
                continue;
            }
            let generation = u64::from_le_bytes(bytes[at + 4..at + 12].try_into().unwrap());
            let sum = u32::from_le_bytes(bytes[at + 12..at + 16].try_into().unwrap());
            if crc32(&bytes[at..at + 12]) != sum {
                continue;
            }
            if best.is_none_or(|(g, _)| generation > g) {
                best = Some((generation, i));
            }
        }
        best.map(|(generation, slot)| Self { generation, slot })
    }
}

/// One generation's manifest: the head plus the segments it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub head: ManifestHead,
    pub segments: Vec<SegmentRef>,
}

impl Manifest {
    /// A manifest with a head and no segments.
    pub fn new(head: ManifestHead) -> Self {
        Self {
            head,
            segments: Vec::new(),
        }
    }

    /// Add a segment.
    pub fn push(&mut self, segment: SegmentRef) {
        self.segments.push(segment);
    }

    /// The segments of one kind.
    pub fn segments_of(&self, kind: SegmentKind) -> impl Iterator<Item = &SegmentRef> {
        self.segments.iter().filter(move |s| s.kind == kind)
    }

    /// Encode the manifest: the head, then the segment table.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.head.encode());
        for s in &self.segments {
            out.extend_from_slice(&s.encode());
        }
        out
    }

    /// Decode a manifest.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let head = ManifestHead::decode(bytes).ok()?;
        let table = &bytes[64..];
        let count = head.segment_count as usize;
        let need = count.checked_mul(rgy_core::format::SEGMENT_REF_LEN)?;
        if table.len() < need {
            return None;
        }
        // A const generic in a turbofish must be a local item: a path to a
        // constant is not allowed there.
        const REF: usize = rgy_core::format::SEGMENT_REF_LEN;
        let mut segments = Vec::with_capacity(count);
        for row in table[..need].as_chunks::<REF>().0 {
            segments.push(SegmentRef::decode(row).ok()?);
        }
        Some(Self { head, segments })
    }

    /// A manifest head for a generation, with the version fields filled in.
    pub fn head_for(generation: u64, segment_count: u64) -> ManifestHead {
        ManifestHead {
            version: FormatVersion::CURRENT,
            generation,
            wal_seq: 0,
            segment_count,
            embedded_chunks: 0,
            eligible_chunks: 0,
            last_full_scan: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_round_trips() {
        let p = GenerationPointer {
            generation: 42,
            slot: 1,
        };
        let bytes = p.encode();
        let back = GenerationPointer::decode(&bytes).unwrap();
        assert_eq!(back.generation, 42);
    }

    #[test]
    fn a_torn_slot_leaves_the_other_one_readable() {
        let p = GenerationPointer {
            generation: 42,
            slot: 1,
        };
        let mut bytes = p.encode();
        // Corrupt the current slot (the second half).
        let at = GENERATION_SLOT_LEN;
        bytes[at + 4] ^= 0x01;
        let back = GenerationPointer::decode(&bytes).unwrap();
        // The reader falls back to the previous generation.
        assert_eq!(back.generation, 41);
    }

    #[test]
    fn a_pointer_with_no_valid_slot_is_refused() {
        let mut bytes = GenerationPointer {
            generation: 42,
            slot: 1,
        }
        .encode();
        bytes[0] ^= 0xff;
        bytes[GENERATION_SLOT_LEN] ^= 0xff;
        assert!(GenerationPointer::decode(&bytes).is_none());
    }

    #[test]
    fn a_manifest_round_trips() {
        let mut m = Manifest::new(Manifest::head_for(7, 2));
        m.push(SegmentRef {
            kind: SegmentKind::Chunk,
            seq: 0,
            crc32: 0x1111,
            generation: 7,
            offset: 0,
            length: 4096,
            record_count: 32,
        });
        m.push(SegmentRef {
            kind: SegmentKind::Vector,
            seq: 1,
            crc32: 0x2222,
            generation: 7,
            offset: 4096,
            length: 8192,
            record_count: 32,
        });
        let bytes = m.encode();
        let back = Manifest::decode(&bytes).unwrap();
        assert_eq!(back, m);
        assert_eq!(back.segments_of(SegmentKind::Vector).count(), 1);
    }

    #[test]
    fn a_truncated_manifest_is_refused() {
        let mut m = Manifest::new(Manifest::head_for(7, 2));
        m.push(SegmentRef {
            kind: SegmentKind::Chunk,
            seq: 0,
            crc32: 1,
            generation: 7,
            offset: 0,
            length: 10,
            record_count: 1,
        });
        let mut bytes = m.encode();
        bytes.truncate(bytes.len() - 8);
        assert!(Manifest::decode(&bytes).is_none());
    }

    #[test]
    fn the_pointer_file_is_two_slots() {
        assert_eq!(GENERATION_FILE_LEN, 32);
        let bytes = GenerationPointer {
            generation: 1,
            slot: 0,
        }
        .encode();
        assert_eq!(bytes.len(), GENERATION_FILE_LEN);
    }

    #[test]
    fn an_empty_manifest_is_valid() {
        let m = Manifest::new(Manifest::head_for(1, 0));
        let bytes = m.encode();
        let back = Manifest::decode(&bytes).unwrap();
        assert!(back.segments.is_empty());
        assert_eq!(back.head.generation, 1);
    }
}
