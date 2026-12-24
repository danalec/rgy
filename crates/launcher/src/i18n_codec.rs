// SPDX-License-Identifier: AGPL-3.0-only

//! Clean-room `#![no_std]` LZSS + shared-dictionary codec for compact UI locale packs.
//!
//! Format (`RGYI` v1):
//! - `[0..4]`: magic `b"RGYI"`
//! - `[4..6]`: version `1u16` (little-endian)
//! - `[6..8]`: `lang_count: u16` (little-endian)
//! - `[8..10]`: `field_count: u16` (little-endian)
//! - `[10..14]`: `dict_offset: u32` (little-endian)
//! - `[14..18]`: `dict_len: u32` (little-endian)
//! - `[18 .. 18 + lang_count * 14]`: sorted directory entries
//!   `(lang_id: u16, offset: u32, comp_len: u32, raw_len: u32)`.
//! - Shared dictionary bytes at `[dict_offset .. dict_offset + dict_len]`.
//! - Per-language LZSS stream compressed against the shared dictionary:
//!   - Control byte `flags`: 8 bits LSB-first (`0` = 1 literal byte; `1` = back-reference).
//!   - Back-reference: `u16` LE where `dist = (pair >> 3) + 1` (`1..=8192` bytes back into
//!     `dict || out`), and `len_code = pair & 0x07`:
//!     - `0..=6` => `len = len_code + 3` (`3..=9`)
//!     - `7` => followed by 1 byte `extra`, `len = 10 + extra` (`10..=265`).
//! - Decoded payload: `field_count` LEB128-varint length-prefixed UTF-8 strings.
//!   A length of `0` denotes inheritance from the language's parent or English base.

use alloc::string::String;
use alloc::vec::Vec;

/// Four-byte pack magic header.
pub const PACK_MAGIC: &[u8; 4] = b"RGYI";
/// Supported binary pack version.
pub const PACK_VERSION: u16 = 1;
/// Header size in bytes.
const HEADER_LEN: usize = 18;
/// Directory entry size in bytes: `u16 + u32 + u32 + u32`.
const ENTRY_LEN: usize = 14;

/// Maximum sliding-window back-reference distance (`2^13`).
pub const MAX_WINDOW: usize = 8192;

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Read an unsigned LEB128 varint from `buf` starting at `*pos`.
fn read_varint(buf: &[u8], pos: &mut usize) -> Option<usize> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let byte = *buf.get(*pos)?;
        *pos += 1;
        let part = usize::from(byte & 0x7f);
        if shift >= usize::BITS {
            return None;
        }
        val |= part << shift;
        if (byte & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
}

/// Decompress one LZSS stream against an optional shared prefix dictionary.
///
/// The sliding window is conceptually `dict || out`: a back-reference with
/// distance `d` reads from `total_pos - d`, supporting overlapping RLE copies
/// when `d < len`.
pub fn lzss_decompress(dict: &[u8], input: &[u8], expected_len: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 0usize;
    let dict_len = dict.len();

    while out.len() < expected_len {
        let flags = *input.get(pos)?;
        pos += 1;
        for bit in 0..8u8 {
            if out.len() >= expected_len {
                break;
            }
            if (flags & (1u8 << bit)) == 0 {
                let lit = *input.get(pos)?;
                pos += 1;
                out.push(lit);
            } else {
                let pair = read_u16_le(input, pos)?;
                pos += 2;
                let dist = usize::from(pair >> 3) + 1;
                let len_code = usize::from(pair & 0x07);
                let length = if len_code < 7 {
                    len_code + 3
                } else {
                    let extra = *input.get(pos)?;
                    pos += 1;
                    10 + usize::from(extra)
                };
                let total_len = dict_len + out.len();
                if dist > total_len {
                    return None;
                }
                let start = total_len - dist;
                for i in 0..length {
                    if out.len() >= expected_len {
                        break;
                    }
                    let idx = start + i;
                    let byte = if idx < dict_len {
                        dict[idx]
                    } else {
                        out[idx - dict_len]
                    };
                    out.push(byte);
                }
            }
        }
    }

    if out.len() == expected_len {
        Some(out)
    } else {
        None
    }
}

/// Compress raw bytes using clean-room LZSS against `dict` (used by tests and tools).
#[cfg(test)]
pub fn lzss_compress(dict: &[u8], raw: &[u8]) -> Vec<u8> {
    let mut combined = Vec::with_capacity(dict.len() + raw.len());
    combined.extend_from_slice(dict);
    combined.extend_from_slice(raw);
    let base = dict.len();

    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let flag_idx = out.len();
        out.push(0u8);
        let mut flags = 0u8;
        for bit in 0..8u8 {
            if i >= raw.len() {
                break;
            }
            let cur = base + i;
            let win_start = cur.saturating_sub(MAX_WINDOW);
            let max_len = (raw.len() - i).min(265);
            let mut best_len = 0usize;
            let mut best_dist = 0usize;
            if max_len >= 3 {
                let mut cand = cur;
                while cand > win_start {
                    cand -= 1;
                    if combined[cand] != combined[cur] {
                        continue;
                    }
                    let mut len = 1usize;
                    while len < max_len && combined[cand + len] == combined[cur + len] {
                        len += 1;
                    }
                    if len > best_len {
                        best_len = len;
                        best_dist = cur - cand;
                        if best_len == max_len {
                            break;
                        }
                    }
                }
            }
            if best_len >= 3 {
                flags |= 1u8 << bit;
                let dist_code = (best_dist - 1) as u16;
                if best_len < 10 {
                    let pair = (dist_code << 3) | ((best_len - 3) as u16);
                    out.extend_from_slice(&pair.to_le_bytes());
                } else {
                    let pair = (dist_code << 3) | 7u16;
                    out.extend_from_slice(&pair.to_le_bytes());
                    out.push((best_len - 10) as u8);
                }
                i += best_len;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        out[flag_idx] = flags;
    }
    out
}

/// Decoded single-language string table: one contiguous UTF-8 buffer plus byte ranges.
///
/// Storing all strings for one language in a single `String` lets callers leak
/// one heap buffer once per language and slice every `&'static str` field in `O(1)`.
pub struct DecodedLocale {
    /// Contiguous UTF-8 backing storage for all non-empty translated fields.
    pub storage: String,
    /// `(start, end)` byte range inside `storage` per field; `(0, 0)` means inherit.
    pub spans: Vec<(usize, usize)>,
}

/// Decode one language `lang_id` from a compiled `RGYI` pack.
///
/// Returns `None` if `lang_id` is absent or the pack is malformed.
pub fn decode_language(pack: &[u8], lang_id: u16, expected_fields: usize) -> Option<DecodedLocale> {
    if pack.len() < HEADER_LEN || &pack[0..4] != PACK_MAGIC {
        return None;
    }
    let version = read_u16_le(pack, 4)?;
    if version != PACK_VERSION {
        return None;
    }
    let lang_count = usize::from(read_u16_le(pack, 6)?);
    let field_count = usize::from(read_u16_le(pack, 8)?);
    if field_count != expected_fields {
        return None;
    }
    let dict_off = read_u32_le(pack, 10)? as usize;
    let dict_len = read_u32_le(pack, 14)? as usize;
    let dict = pack.get(dict_off..dict_off.checked_add(dict_len)?)?;

    let dir_end = HEADER_LEN.checked_add(lang_count.checked_mul(ENTRY_LEN)?)?;
    if dir_end > pack.len() {
        return None;
    }

    // Binary search the sorted directory by `lang_id`.
    let mut lo = 0usize;
    let mut hi = lang_count;
    let mut found = None;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = HEADER_LEN + mid * ENTRY_LEN;
        let mid_id = read_u16_le(pack, off)?;
        if mid_id == lang_id {
            found = Some(off);
            break;
        } else if mid_id < lang_id {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }

    let entry_off = found?;
    let payload_off = read_u32_le(pack, entry_off + 2)? as usize;
    let comp_len = read_u32_le(pack, entry_off + 6)? as usize;
    let raw_len = read_u32_le(pack, entry_off + 10)? as usize;
    let comp = pack.get(payload_off..payload_off.checked_add(comp_len)?)?;

    let raw = lzss_decompress(dict, comp, raw_len)?;
    let mut pos = 0usize;
    let mut storage = String::with_capacity(raw.len());
    let mut spans = Vec::with_capacity(field_count);
    for _ in 0..field_count {
        let len = read_varint(&raw, &mut pos)?;
        if len == 0 {
            spans.push((0, 0));
            continue;
        }
        let slice = raw.get(pos..pos.checked_add(len)?)?;
        pos += len;
        let text = core::str::from_utf8(slice).ok()?;
        let start = storage.len();
        storage.push_str(text);
        let end = storage.len();
        spans.push((start, end));
    }

    Some(DecodedLocale { storage, spans })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lzss_round_trips_with_shared_dictionary_and_overlap() {
        let dict = b"Open folder\nCopy path\nno connection to the daemon\n";
        let raw = b"Open folder now! Copy path! aaaaaaaaaaaaaaaa no connection to the daemon";
        let comp = lzss_compress(dict, raw);
        assert!(comp.len() < raw.len(), "dictionary + RLE should compress");
        let dec = lzss_decompress(dict, &comp, raw.len()).expect("valid stream");
        assert_eq!(dec, raw);
    }

    #[test]
    fn decode_language_reads_varint_fields_and_inheritance_holes() {
        let dict = b"OpenCopy";
        let mut raw = Vec::new();
        // field 0: "Abrir"
        raw.push(5);
        raw.extend_from_slice("Abrir".as_bytes());
        // field 1: inherit (0)
        raw.push(0);
        // field 2: UTF-8 multi-byte "日本語"
        let jp = "日本語".as_bytes();
        raw.push(jp.len() as u8);
        raw.extend_from_slice(jp);

        let comp = lzss_compress(dict, &raw);
        let mut pack = Vec::new();
        pack.extend_from_slice(PACK_MAGIC);
        pack.extend_from_slice(&PACK_VERSION.to_le_bytes());
        pack.extend_from_slice(&1u16.to_le_bytes()); // lang_count
        pack.extend_from_slice(&3u16.to_le_bytes()); // field_count
        let dict_off = (HEADER_LEN + ENTRY_LEN) as u32;
        pack.extend_from_slice(&dict_off.to_le_bytes());
        pack.extend_from_slice(&(dict.len() as u32).to_le_bytes());

        let payload_off = dict_off + dict.len() as u32;
        pack.extend_from_slice(&42u16.to_le_bytes());
        pack.extend_from_slice(&payload_off.to_le_bytes());
        pack.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        pack.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        pack.extend_from_slice(dict);
        pack.extend_from_slice(&comp);

        let decoded = decode_language(&pack, 42, 3).expect("decodes language 42");
        assert_eq!(
            &decoded.storage[decoded.spans[0].0..decoded.spans[0].1],
            "Abrir"
        );
        assert_eq!(decoded.spans[1], (0, 0));
        assert_eq!(
            &decoded.storage[decoded.spans[2].0..decoded.spans[2].1],
            "日本語"
        );
        assert!(decode_language(&pack, 99, 3).is_none());
    }
}
