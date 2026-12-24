// SPDX-License-Identifier: AGPL-3.0-only

//! Canonical LEB128 unsigned varints and delta coding for sorted ids.
//!
//! Postings, term ids, record counts and chunk ids are all sorted integer
//! sequences. A canonical encoding (no overlong forms) is not a nicety: the
//! segment CRC, the generation manifest and the query-plan digest are all
//! computed over these bytes, so the same integers must always serialize to
//! the same bytes on every host and target.

use alloc::vec::Vec;

use crate::{CoreError, Result};

/// The largest number of bytes a `u64` varint may occupy.
pub const MAX_LEN: usize = 10;

/// Append `value` to `out` as a canonical LEB128 varint.
pub fn put_uvarint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// How many bytes `put_uvarint` would append.
pub fn encoded_len(value: u64) -> usize {
    let mut n = 1;
    let mut v = value;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// Decode one canonical varint, advancing `at`.
///
/// Rejects: a truncated stream, an eleventh byte, a tenth byte that would
/// shift real bits out of a `u64`, and an overlong (non-canonical) encoding.
pub fn get_uvarint(bytes: &[u8], at: &mut usize) -> Result<u64> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut count = 0usize;
    loop {
        if *at >= bytes.len() {
            return Err(CoreError::Truncated);
        }
        if count >= MAX_LEN {
            return Err(CoreError::Overflow);
        }
        let b = bytes[*at];
        *at += 1;
        count += 1;
        if count == MAX_LEN && (b & 0x80 != 0 || b > 1) {
            return Err(CoreError::Overflow);
        }
        value |= u64::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            if count > 1 && b == 0 {
                return Err(CoreError::Malformed("overlong varint"));
            }
            return Ok(value);
        }
        shift += 7;
    }
}

/// Encode a sorted, non-decreasing sequence as first value plus gaps.
///
/// Callers guarantee the order; a wrapping subtraction would silently produce
/// nonsense for an unsorted input, so the debug build asserts it.
pub fn delta_encode(sorted: &[u64], out: &mut Vec<u8>) {
    let mut prev = 0u64;
    for &v in sorted {
        debug_assert!(v >= prev, "delta_encode needs a sorted input");
        put_uvarint(out, v - prev);
        prev = v;
    }
}

/// Decode `count` values written by [`delta_encode`].
pub fn delta_decode(bytes: &[u8], count: usize) -> Result<Vec<u64>> {
    // Every varint is at least one byte, so a count larger than the input is
    // a malformed header asking us to allocate unbounded memory. Refuse it
    // before touching the allocator.
    if count > bytes.len() {
        return Err(CoreError::Capacity);
    }
    let mut at = 0usize;
    let mut out = Vec::with_capacity(count);
    let mut acc = 0u64;
    for _ in 0..count {
        let gap = get_uvarint(bytes, &mut at)?;
        acc = acc.checked_add(gap).ok_or(CoreError::Overflow)?;
        out.push(acc);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn known_vectors() {
        let cases: &[(u64, &[u8])] = &[
            (0, &[0x00]),
            (127, &[0x7f]),
            (128, &[0x80, 0x01]),
            (300, &[0xac, 0x02]),
            (
                u64::MAX,
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
            ),
        ];
        for &(v, want) in cases {
            let mut buf = Vec::new();
            put_uvarint(&mut buf, v);
            assert_eq!(buf.as_slice(), want, "encoding {v}");
            assert_eq!(encoded_len(v), want.len(), "encoded_len {v}");
        }
    }

    #[test]
    fn round_trip_every_width() {
        let values = [
            0u64,
            1,
            127,
            128,
            129,
            255,
            256,
            16_383,
            16_384,
            1 << 28,
            1 << 35,
            1 << 56,
            u64::MAX - 1,
            u64::MAX,
        ];
        let mut buf = Vec::new();
        for &v in &values {
            put_uvarint(&mut buf, v);
        }
        let mut at = 0usize;
        for &v in &values {
            assert_eq!(get_uvarint(&buf, &mut at).unwrap(), v);
        }
        assert_eq!(at, buf.len());
    }

    #[test]
    fn overlong_and_overflow_are_refused() {
        let mut at = 0;
        assert_eq!(
            get_uvarint(&[0x80, 0x00], &mut at),
            Err(CoreError::Malformed("overlong varint"))
        );
        let mut at = 0;
        assert_eq!(get_uvarint(&[0x80], &mut at), Err(CoreError::Truncated));
        let mut at = 0;
        assert_eq!(
            get_uvarint(
                &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02],
                &mut at
            ),
            Err(CoreError::Overflow)
        );
    }

    #[test]
    fn delta_round_trip() {
        let sorted = vec![0u64, 1, 1, 4, 9, 1_000, 1_000, 1 << 40];
        let mut buf = Vec::new();
        delta_encode(&sorted, &mut buf);
        assert_eq!(delta_decode(&buf, sorted.len()).unwrap(), sorted);
    }

    #[test]
    fn a_count_larger_than_the_input_is_refused() {
        assert_eq!(delta_decode(&[0x01], 100), Err(CoreError::Capacity));
    }
}
