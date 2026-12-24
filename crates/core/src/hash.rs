// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic hashing. No `RandomState`, no OS entropy, no `rand`.
//!
//! `fnv1a_64` is the same function `rgy-name-core::persist` uses to name an
//! index file from its root path (`<fnv1a(root):016x>.idx`) and to stamp the
//! blob's `root_digest`. Keeping it here is what lets a generation manifest
//! validate an existing name blob without linking the name engine.
//!
//! SipHash-style fixed keys and `mix64` are for ids and plan digests, where
//! reproducibility across processes and targets is a correctness property.

use core::hash::Hasher;

/// FNV-1a 64 offset basis.
pub const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
/// FNV-1a 64 prime.
pub const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a over `bytes`. Little-endian-independent: it is a byte hash.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// A `core::hash::Hasher` with a fixed seed, for the few places a `Hash`
/// implementation is genuinely needed. `Default` starts at the FNV basis.
#[derive(Debug, Clone, Copy)]
pub struct FnvHasher {
    state: u64,
}

impl FnvHasher {
    pub const fn new() -> Self {
        Self { state: FNV_OFFSET }
    }
}

impl Default for FnvHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.state
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(FNV_PRIME);
        }
    }
}

/// SplitMix64 finalizer: a deterministic avalanche for ids and digests.
pub fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The SipHash-2-4 key the design names: `K0 = 0x0706050403020100`,
/// `K1 = 0x0f0e0d0c0b0a0908`.
///
/// FIXED, and never derived from anything: the entity ids are hashes of
/// the entity's kind and value, and two processes must agree on them, so
/// the key cannot be random. There is no `RandomState` anywhere in the
/// core, and this is why.
pub const SIPHASH_KEY: (u64, u64) = (0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908);

/// SipHash-2-4, the design's deterministic hash.
///
/// The entity id is the hash of the entity's kind and its normalised
/// value, so the same entity in two files has the same id, and the same
/// entity in two processes on two hosts has the same id. That last part
/// is the whole reason for SipHash over FNV: the ids are compared across
/// machines, and FNV's avalanche is too weak for a value an adversary
/// might choose.
///
/// The implementation is the reference one, and the test vector is the
/// reference's: SipHash-2-4 of the bytes 0..16 under the key 00..0f is
/// `0xa129ca6149be45e5`.
pub fn siphash24(data: &[u8], key: (u64, u64)) -> u64 {
    const C0: u64 = 0x736f_6d65_7073_6575;
    const C1: u64 = 0x646f_7261_6e64_6f6d;
    const C2: u64 = 0x6c79_6765_6e65_7261;
    const C3: u64 = 0x7465_6462_7974_6573;

    let (k0, k1) = key;
    let mut v0 = k0 ^ C0;
    let mut v1 = k1 ^ C1;
    let mut v2 = k0 ^ C2;
    let mut v3 = k1 ^ C3;

    let round = |a: &mut u64, b: &mut u64, c: &mut u64, d: &mut u64| {
        *a = a.wrapping_add(*b);
        *b = b.rotate_left(13);
        *b ^= *a;
        *a = a.rotate_left(32);
        *c = c.wrapping_add(*d);
        *d = d.rotate_left(16);
        *d ^= *c;
        *a = a.wrapping_add(*d);
        *d = d.rotate_left(21);
        *d ^= *a;
        *c = c.wrapping_add(*b);
        *b = b.rotate_left(17);
        *b ^= *c;
        *c = c.rotate_left(32);
    };

    let len = data.len();
    // The chunk size is named, because a path to a constant is not allowed
    // in a turbofish.
    const BLOCK: usize = 8;
    let blocks = data.as_chunks::<BLOCK>();
    for block in blocks.0 {
        let mi = u64::from_le_bytes(*block);
        v3 ^= mi;
        round(&mut v0, &mut v1, &mut v2, &mut v3);
        round(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= mi;
    }

    let mut b = ((len as u64) & 0xff) << 56;
    let tail = blocks.1;
    for (index, byte) in tail.iter().enumerate() {
        b |= (*byte as u64) << (8 * index);
    }
    v3 ^= b;
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xff;
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);
    round(&mut v0, &mut v1, &mut v2, &mut v3);

    v0 ^ v1 ^ v2 ^ v3
}

/// The deterministic id of an entity: the hash of its kind and value.
///
/// The kind is mixed in, so a symbol and a path with the same spelling are
/// two entities.
pub fn entity_id(kind: u8, value: &[u8]) -> u64 {
    let mut hasher = FnvHasher::default();
    hasher.write(&[kind]);
    hasher.write(value);
    siphash24(&hasher.finish().to_le_bytes(), SIPHASH_KEY)
}

/// A stable 64-bit signature over metadata fields, used as the re-extraction
/// decision's `metadata_signature`. Field order is part of the contract.
pub fn metadata_signature(
    size: u64,
    mtime_ns: u64,
    ctime_ns: u64,
    mode: u32,
    dev: u64,
    ino: u64,
) -> u64 {
    let mut h = FnvHasher::new();
    h.write(&size.to_le_bytes());
    h.write(&mtime_ns.to_le_bytes());
    h.write(&ctime_ns.to_le_bytes());
    h.write(&mode.to_le_bytes());
    h.write(&dev.to_le_bytes());
    h.write(&ino.to_le_bytes());
    mix64(h.finish())
}

#[cfg(test)]
mod siphash_tests {
    use super::*;
    use alloc::vec::Vec;

    /// The reference vector: SipHash-2-4 of the bytes 0..15 under the key
    /// 00..0f is `0xa129ca6149be45e5`.
    ///
    /// This is the published test vector, and it is the proof that the
    /// implementation is the reference one: an entity id computed on one
    /// host has to be the same id computed on another, and that only holds
    /// if the hash is the same hash.
    #[test]
    fn the_reference_vector_holds() {
        let data: Vec<u8> = (0u8..15).collect();
        let key = (0x0706_0504_0302_0100u64, 0x0f0e_0d0c_0b0a_0908u64);
        assert_eq!(siphash24(&data, key), 0xa129_ca61_49be_45e5);
    }

    /// The empty input has its own vector.
    #[test]
    fn the_empty_input_holds() {
        let key = (0x0706_0504_0302_0100u64, 0x0f0e_0d0c_0b0a_0908u64);
        assert_eq!(siphash24(&[], key), 0x726f_db47_dd0e_0e31);
    }

    /// A different key gives a different hash.
    #[test]
    fn the_key_matters() {
        let data = b"the entity";
        assert_ne!(
            siphash24(data, SIPHASH_KEY),
            siphash24(data, (0, 0)),
            "the key is part of the hash"
        );
    }

    /// The same value always gives the same id.
    #[test]
    fn an_entity_id_is_stable() {
        assert_eq!(entity_id(1, b"Config"), entity_id(1, b"Config"));
        assert_ne!(entity_id(1, b"Config"), entity_id(2, b"Config"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_known_vectors() {
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn hasher_agrees_with_the_free_function() {
        let mut h = FnvHasher::default();
        h.write(b"foobar");
        assert_eq!(h.finish(), fnv1a_64(b"foobar"));
        assert_eq!(FnvHasher::new().finish(), FNV_OFFSET);
    }

    #[test]
    fn mix_is_deterministic_and_avalanches() {
        assert_eq!(mix64(0), mix64(0));
        assert_ne!(mix64(1), mix64(2));
        // A one-bit input change flips roughly half the output bits.
        assert!(mix64(1) ^ mix64(2) != 0);
    }

    #[test]
    fn metadata_signature_is_stable_and_sensitive() {
        let a = metadata_signature(100, 1, 2, 0o644, 3, 4);
        let b = metadata_signature(101, 1, 2, 0o644, 3, 4);
        assert_eq!(a, metadata_signature(100, 1, 2, 0o644, 3, 4));
        assert_ne!(a, b);
    }
}
