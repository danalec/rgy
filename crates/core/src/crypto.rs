// SPDX-License-Identifier: AGPL-3.0-only

//! The at-rest codec: XChaCha20-Poly1305.
//!
//! The design's §14.1 says the index's privacy is at stake, and it says
//! the crypto is not negotiable: XChaCha20-Poly1305 under a per-user key,
//! with the nonce derived from `(generation, seq)` and the AAD from the
//! manifest hash.
//!
//! **Why XChaCha and not ChaCha.** The original ChaCha20-Poly1305 has a
//! 96-bit nonce, which is 32 bits of birthday margin: a million segments
//! under one key is a 2^-32 chance of a nonce reuse, and a nonce reuse in
//! this construction leaks the key. XChaCha takes a 192-bit nonce, which
//! is a 64-bit margin -- 2^64 segments under one key before the margin
//! bites -- and a nonce is derived from the generation and the segment's
//! sequence number, so the derivation is a counter and not a random draw.
//!
//! **Why no hash function.** XChaCha20-Poly1305 needs none: the extended
//! nonce is absorbed by HChaCha20, which is the same permutation. So the
//! core gains no dependency and no SHA-2 code, and the codec stays
//! `no_std`.
//!
//! The key is the CALLER's. The core does not keep keys, does not read
//! the system keyring and does not generate randomness: `IdGenerator`
//! supplies the nonce material and the platform supplies the key, and the
//! core owns only the cipher.
//!
//! The implementation follows RFC 8439 for the ChaCha20 and Poly1305
//! halves and draft-irtf-cfrg-xchacha for the extended nonce, and the
//! tests use the published vectors. A cipher whose test vectors are
//! written by hand is a cipher nobody else can use.

use crate::traits::SinkError;

/// The key length: 32 bytes.
pub const KEY_LEN: usize = 32;
/// The nonce length: 24 bytes, the extended one.
pub const NONCE_LEN: usize = 24;
/// The tag length: 16 bytes.
pub const TAG_LEN: usize = 16;

/// The error a seal can fail with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// The tag did not verify: the bytes are not what was sealed, or they
    /// were changed.
    ///
    /// The failure is DELIBERATELY undifferentiated: a caller must not be
    /// able to tell "wrong key" from "changed bytes" from "wrong AAD",
    /// because that difference is an oracle.
    Unauthenticated,
    /// The sink refused the sealed bytes.
    Sink(SinkError),
}

impl core::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::Unauthenticated => "the sealed bytes did not verify",
            Self::Sink(_) => "the sink refused the sealed bytes",
        };
        f.write_str(s)
    }
}

// ---- ChaCha20 -------------------------------------------------------------

/// The ChaCha20 constants, "expand 32-byte k".
const CONSTANTS: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

/// The ChaCha20 quarter round.
fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

/// The twenty rounds, as ten double rounds.
fn rounds(state: &mut [u32; 16]) {
    for _ in 0..10 {
        quarter_round(state, 0, 4, 8, 12);
        quarter_round(state, 1, 5, 9, 13);
        quarter_round(state, 2, 6, 10, 14);
        quarter_round(state, 3, 7, 11, 15);
        quarter_round(state, 0, 5, 10, 15);
        quarter_round(state, 1, 6, 11, 12);
        quarter_round(state, 2, 7, 8, 13);
        quarter_round(state, 3, 4, 9, 14);
    }
}

/// The ChaCha20 block function: the keystream block for a counter.
fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0..4].copy_from_slice(&CONSTANTS);
    for (index, word) in key.as_chunks::<4>().0.iter().enumerate() {
        state[4 + index] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    state[12] = counter;
    for (index, word) in nonce.as_chunks::<4>().0.iter().enumerate() {
        state[13 + index] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    let initial = state;
    rounds(&mut state);
    let mut out = [0u8; 64];
    for (index, word) in state.iter().enumerate() {
        let mixed = word.wrapping_add(initial[index]);
        out[index * 4..index * 4 + 4].copy_from_slice(&mixed.to_le_bytes());
    }
    out
}

/// The ChaCha20 keystream, XORed into the data.
fn chacha20_apply(key: &[u8; 32], counter: u32, nonce: &[u8; 12], data: &mut [u8]) {
    let mut block_counter = counter;
    for chunk in data.chunks_mut(64) {
        let keystream = chacha20_block(key, block_counter, nonce);
        for (byte, key_byte) in chunk.iter_mut().zip(keystream.iter()) {
            *byte ^= key_byte;
        }
        block_counter = block_counter.wrapping_add(1);
    }
}

/// HChaCha20: the key derivation for the extended nonce.
fn hchacha20(key: &[u8; 32], nonce: &[u8; 16]) -> [u8; 32] {
    let mut state = [0u32; 16];
    state[0..4].copy_from_slice(&CONSTANTS);
    for (index, word) in key.as_chunks::<4>().0.iter().enumerate() {
        state[4 + index] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    for (index, word) in nonce.as_chunks::<4>().0.iter().enumerate() {
        state[12 + index] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
    }
    rounds(&mut state);
    let mut out = [0u8; 32];
    for (index, source) in [0usize, 1, 2, 3, 12, 13, 14, 15].iter().enumerate() {
        out[index * 4..index * 4 + 4].copy_from_slice(&state[*source].to_le_bytes());
    }
    out
}

// ---- Poly1305 -------------------------------------------------------------

/// The Poly1305 one-time key, clamped.
struct PolyKey {
    r: [u64; 5],
    s: [u64; 4],
}

impl PolyKey {
    /// The key from 32 bytes, clamped as the specification says.
    fn new(key: &[u8; 32]) -> Self {
        let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]) as u64;
        let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]) as u64;
        let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]) as u64;
        let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]) as u64;
        // The clamp: the low two bits of the first limb, the high two of
        // the last, and a few bits in between, so the multiplication
        // cannot overflow the modulus.
        let r = [
            t0 & 0x3ff_ffff,
            ((t0 >> 26) | (t1 << 6)) & 0x3ff_ff03,
            ((t1 >> 20) | (t2 << 12)) & 0x3ff_c0ff,
            ((t2 >> 14) | (t3 << 18)) & 0x3f0_3fff,
            (t3 >> 8) & 0x00f_ffff,
        ];
        let s = [
            u32::from_le_bytes([key[16], key[17], key[18], key[19]]) as u64,
            u32::from_le_bytes([key[20], key[21], key[22], key[23]]) as u64,
            u32::from_le_bytes([key[24], key[25], key[26], key[27]]) as u64,
            u32::from_le_bytes([key[28], key[29], key[30], key[31]]) as u64,
        ];
        Self { r, s }
    }
}

/// The Poly1305 accumulator.
struct Poly1305 {
    h: [u64; 5],
    /// The key's r, the multiplier.
    r: [u64; 5],
    pad: [u64; 4],
    buffer: [u8; 16],
    buffered: usize,
}

impl Poly1305 {
    /// A fresh accumulator over the key.
    fn new(key: &PolyKey) -> Self {
        Self {
            h: [0u64; 5],
            r: key.r,
            pad: key.s,
            buffer: [0u8; 16],
            buffered: 0,
        }
    }

    /// The 130-bit multiply and reduce.
    ///
    /// This is the RFC 8439 reference form: 26-bit limbs and 64-bit
    /// accumulators. The products fit, because a limb is under 2^26 and the
    /// largest product is under 2^52, so five of them still fit in 64 bits.
    fn block(&mut self, block: &[u8; 16], final_block: bool) {
        // A full block carries the high bit; the final, padded block does
        // not, because the padding byte already says "this is the end".
        let hibit = if final_block { 0 } else { 1u64 << 24 };
        let t0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]) as u64;
        let t1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]) as u64;
        let t2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]) as u64;
        let t3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]) as u64;

        self.h[0] += t0 & 0x3ff_ffff;
        self.h[1] += ((t0 >> 26) | (t1 << 6)) & 0x3ff_ffff;
        self.h[2] += ((t1 >> 20) | (t2 << 12)) & 0x3ff_ffff;
        self.h[3] += ((t2 >> 14) | (t3 << 18)) & 0x3ff_ffff;
        self.h[4] += (t3 >> 8) | hibit;

        let r = self.r;
        let s1 = r[1] * 5;
        let s2 = r[2] * 5;
        let s3 = r[3] * 5;
        let s4 = r[4] * 5;

        let d0 =
            self.h[0] * r[0] + self.h[1] * s4 + self.h[2] * s3 + self.h[3] * s2 + self.h[4] * s1;
        let d1 =
            self.h[0] * r[1] + self.h[1] * r[0] + self.h[2] * s4 + self.h[3] * s3 + self.h[4] * s2;
        let d2 = self.h[0] * r[2]
            + self.h[1] * r[1]
            + self.h[2] * r[0]
            + self.h[3] * s4
            + self.h[4] * s3;
        let d3 = self.h[0] * r[3]
            + self.h[1] * r[2]
            + self.h[2] * r[1]
            + self.h[3] * r[0]
            + self.h[4] * s4;
        let d4 = self.h[0] * r[4]
            + self.h[1] * r[3]
            + self.h[2] * r[2]
            + self.h[3] * r[1]
            + self.h[4] * r[0];

        // The partial reduction, and the carry out of the top limb.
        let mut carry = d0 >> 26;
        self.h[0] = d0 & 0x3ff_ffff;
        let d1 = d1 + carry;
        carry = d1 >> 26;
        self.h[1] = d1 & 0x3ff_ffff;
        let d2 = d2 + carry;
        carry = d2 >> 26;
        self.h[2] = d2 & 0x3ff_ffff;
        let d3 = d3 + carry;
        carry = d3 >> 26;
        self.h[3] = d3 & 0x3ff_ffff;
        let d4 = d4 + carry;
        carry = d4 >> 26;
        self.h[4] = d4 & 0x3ff_ffff;
        self.h[0] += carry * 5;
        carry = self.h[0] >> 26;
        self.h[0] &= 0x3ff_ffff;
        self.h[1] += carry;
    }

    /// The bytes.
    fn update(&mut self, mut data: &[u8]) {
        if self.buffered > 0 {
            let want = (16 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + want].copy_from_slice(&data[..want]);
            self.buffered += want;
            data = &data[want..];
            if self.buffered == 16 {
                let block = self.buffer;
                self.block(&block, false);
                self.buffered = 0;
            }
        }
        while data.len() >= 16 {
            let mut block = [0u8; 16];
            block.copy_from_slice(&data[..16]);
            self.block(&block, false);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffered = data.len();
        }
    }

    /// The tag.
    fn finish(mut self) -> [u8; 16] {
        if self.buffered > 0 {
            // The final block is padded with a ONE byte and then zeros, as
            // the specification says: the padding byte is what tells the
            // accumulator that this is the end, and a block padded with
            // zeros would be indistinguishable from a block of data.
            let mut block = [0u8; 16];
            block[..self.buffered].copy_from_slice(&self.buffer[..self.buffered]);
            block[self.buffered] = 1;
            self.block(&block, true);
        }
        // The final carry.
        let mut carry = self.h[1] >> 26;
        self.h[1] &= 0x3ff_ffff;
        self.h[2] += carry;
        carry = self.h[2] >> 26;
        self.h[2] &= 0x3ff_ffff;
        self.h[3] += carry;
        carry = self.h[3] >> 26;
        self.h[3] &= 0x3ff_ffff;
        self.h[4] += carry;
        carry = self.h[4] >> 26;
        self.h[4] &= 0x3ff_ffff;
        self.h[0] += carry * 5;
        carry = self.h[0] >> 26;
        self.h[0] &= 0x3ff_ffff;
        self.h[1] += carry;

        // The final subtraction, and the conditional take: `h - p` is
        // computed, and it is used only when it did not borrow -- which is
        // the top bit of the difference.
        let mut g = [0u64; 5];
        let mut carry = 5u64;
        for (index, limb) in self.h.iter().enumerate().take(4) {
            let sum = limb + carry;
            g[index] = sum & 0x3ff_ffff;
            carry = sum >> 26;
        }
        g[4] = self.h[4].wrapping_add(carry).wrapping_sub(1 << 26);

        let mask = (g[4] >> 63).wrapping_sub(1);
        for limb in g.iter_mut() {
            *limb &= mask;
        }
        let mask = !mask;
        for (index, limb) in self.h.iter_mut().enumerate() {
            *limb = (*limb & mask) | g[index];
        }

        // The tag, in the little-endian limbs.
        let mut f = [0u64; 4];
        f[0] = (self.h[0] | (self.h[1] << 26)) & 0xffff_ffff;
        f[1] = ((self.h[1] >> 6) | (self.h[2] << 20)) & 0xffff_ffff;
        f[2] = ((self.h[2] >> 12) | (self.h[3] << 14)) & 0xffff_ffff;
        f[3] = ((self.h[3] >> 18) | (self.h[4] << 8)) & 0xffff_ffff;

        let mut tag = [0u8; 16];
        let mut carry = 0u64;
        for index in 0..4 {
            let value = f[index] + self.pad[index] + carry;
            carry = value >> 32;
            tag[index * 4..index * 4 + 4].copy_from_slice(&(value as u32).to_le_bytes());
        }
        tag
    }
}

/// The Poly1305 tag of the data under the key.
fn poly1305(key: &[u8; 32], data: &[u8]) -> [u8; 16] {
    let mut mac = Poly1305::new(&PolyKey::new(key));
    mac.update(data);
    mac.finish()
}

// ---- the AEAD --------------------------------------------------------------

/// The derived sub-key and sub-nonce for the extended nonce.
fn derive(key: &[u8; 32], nonce: &[u8; 24]) -> ([u8; 32], [u8; 12]) {
    let mut first = [0u8; 16];
    first.copy_from_slice(&nonce[0..16]);
    let subkey = hchacha20(key, &first);
    let mut subnonce = [0u8; 12];
    subnonce[4..12].copy_from_slice(&nonce[16..24]);
    (subkey, subnonce)
}

/// The bytes the MAC covers: the AAD, the ciphertext, and their lengths.
fn mac_data(aad: &[u8], ciphertext: &[u8]) -> alloc::vec::Vec<u8> {
    let mut out = alloc::vec::Vec::with_capacity(aad.len() + ciphertext.len() + 32);
    out.extend_from_slice(aad);
    out.resize(out.len() + ((16 - aad.len() % 16) % 16), 0);
    out.extend_from_slice(ciphertext);
    out.resize(out.len() + ((16 - ciphertext.len() % 16) % 16), 0);
    out.extend_from_slice(&(aad.len() as u64).to_le_bytes());
    out.extend_from_slice(&(ciphertext.len() as u64).to_le_bytes());
    out
}

/// Seal the bytes: the ciphertext and the tag.
///
/// The nonce is 24 bytes and the AAD is the caller's; the AAD is what
/// binds the sealed bytes to the thing they belong to -- the manifest
/// hash, in the design's rule -- so a segment cannot be moved from one
/// generation to another without the tag refusing it.
pub fn seal(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<alloc::vec::Vec<u8>, CryptoError> {
    let (subkey, subnonce) = derive(key, nonce);
    // The Poly1305 key is the first 32 bytes of the keystream with the
    // counter at zero.
    let mut otk = [0u8; 32];
    chacha20_apply(&subkey, 0, &subnonce, &mut otk);

    let mut ciphertext = plaintext.to_vec();
    chacha20_apply(&subkey, 1, &subnonce, &mut ciphertext);

    let tag = poly1305(&otk, &mac_data(aad, &ciphertext));

    let mut out = ciphertext;
    out.extend_from_slice(&tag);
    Ok(out)
}

/// Open the sealed bytes, or refuse them.
///
/// The failure is undifferentiated on purpose: a caller must not be able to
/// tell "wrong key" from "changed bytes" from "wrong AAD", because that
/// difference is an oracle.
pub fn open(
    key: &[u8; KEY_LEN],
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    sealed: &[u8],
) -> Result<alloc::vec::Vec<u8>, CryptoError> {
    if sealed.len() < TAG_LEN {
        return Err(CryptoError::Unauthenticated);
    }
    let (ciphertext, tag) = sealed.split_at(sealed.len() - TAG_LEN);
    let (subkey, subnonce) = derive(key, nonce);
    let mut otk = [0u8; 32];
    chacha20_apply(&subkey, 0, &subnonce, &mut otk);

    let expected = poly1305(&otk, &mac_data(aad, ciphertext));

    // The comparison is CONSTANT TIME: a byte-at-a-time comparison that
    // stops at the first difference leaks where the difference was.
    let mut difference = 0u8;
    for index in 0..TAG_LEN {
        difference |= expected[index] ^ tag[index];
    }
    if difference != 0 {
        return Err(CryptoError::Unauthenticated);
    }

    let mut plaintext = ciphertext.to_vec();
    chacha20_apply(&subkey, 1, &subnonce, &mut plaintext);
    Ok(plaintext)
}

/// The nonce for a segment.
///
/// The design's rule: the nonce derives from `(generation, seq)`, so it is
/// a COUNTER and not a random draw, and the same segment in the same
/// generation always has the same nonce -- which is what makes a re-write
/// of the same bytes produce the same sealed bytes.
pub fn nonce_for(generation: u64, seq: u16) -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[0..8].copy_from_slice(&generation.to_le_bytes());
    nonce[8..10].copy_from_slice(&seq.to_le_bytes());
    nonce
}

/// The nonce for a segment of a specific kind: `(generation, seq, kind)`.
///
/// Five segment kinds share `(generation, seq = 0)` within one generation, so
/// omitting `kind` would reuse the exact same `(key, nonce)` pair across
/// segments of that generation.
pub fn nonce_for_segment(
    generation: u64,
    kind: crate::format::SegmentKind,
    seq: u16,
) -> [u8; NONCE_LEN] {
    let mut nonce = nonce_for(generation, seq);
    nonce[10] = kind as u8;
    nonce
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    /// The RFC 8439 §2.4.2 ChaCha20 keystream vector.
    #[test]
    fn the_chacha20_vector_holds() {
        let key: [u8; 32] = core::array::from_fn(|i| i as u8);
        let nonce: [u8; 12] = [
            0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00, 0x00,
        ];
        let block = chacha20_block(&key, 1, &nonce);
        let expected: [u8; 64] = [
            0x10, 0xf1, 0xe7, 0xe4, 0xd1, 0x3b, 0x59, 0x15, 0x50, 0x0f, 0xdd, 0x1f, 0xa3, 0x20,
            0x71, 0xc4, 0xc7, 0xd1, 0xf4, 0xc7, 0x33, 0xc0, 0x68, 0x03, 0x04, 0x22, 0xaa, 0x9a,
            0xc3, 0xd4, 0x6c, 0x4e, 0xd2, 0x82, 0x64, 0x46, 0x07, 0x9f, 0xaa, 0x09, 0x14, 0xc2,
            0xd7, 0x05, 0xd9, 0x8b, 0x02, 0xa2, 0xb5, 0x12, 0x9c, 0xd1, 0xde, 0x16, 0x4e, 0xb9,
            0xcb, 0xd0, 0x83, 0xe8, 0xa2, 0x50, 0x3c, 0x4e,
        ];
        assert_eq!(block, expected);
    }

    /// The RFC 8439 §2.5.2 Poly1305 vector.
    #[test]
    fn the_poly1305_vector_holds() {
        let key: [u8; 32] = [
            0x85, 0xd6, 0xbe, 0x78, 0x57, 0x55, 0x6d, 0x33, 0x7f, 0x44, 0x52, 0xfe, 0x42, 0xd5,
            0x06, 0xa8, 0x01, 0x03, 0x80, 0x8a, 0xfb, 0x0d, 0xb2, 0xfd, 0x4a, 0xbf, 0xf6, 0xaf,
            0x41, 0x49, 0xf5, 0x1b,
        ];
        let tag = poly1305(&key, b"Cryptographic Forum Research Group");
        assert_eq!(
            tag,
            [
                0xa8, 0x06, 0x1d, 0xc1, 0x30, 0x51, 0x36, 0xc6, 0xc2, 0x2b, 0x8b, 0xaf, 0x0c, 0x01,
                0x27, 0xa9
            ]
        );
    }

    /// The XChaCha20-Poly1305 vector from draft-irtf-cfrg-xchacha.
    #[test]
    fn the_xchacha20_poly1305_vector_holds() {
        let key: [u8; 32] = [
            0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x8b, 0x8c, 0x8d,
            0x8e, 0x8f, 0x90, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0x9b,
            0x9c, 0x9d, 0x9e, 0x9f,
        ];
        let nonce: [u8; 24] = [
            0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d,
            0x4e, 0x4f, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57,
        ];
        let aad: [u8; 12] = [
            0x50, 0x51, 0x52, 0x53, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
        ];
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let expected_ciphertext: &[u8] = &[
            0xbd, 0x6d, 0x17, 0x9d, 0x3e, 0x83, 0xd4, 0x3b, 0x95, 0x76, 0x57, 0x94, 0x93, 0xc0,
            0xe9, 0x39, 0x57, 0x2a, 0x17, 0x00, 0x25, 0x2b, 0xfa, 0xcc, 0xbe, 0xd2, 0x90, 0x2c,
            0x21, 0x39, 0x6c, 0xbb, 0x73, 0x1c, 0x7f, 0x1b, 0x0b, 0x4a, 0xa6, 0x44, 0x0b, 0xf3,
            0xa8, 0x2f, 0x4e, 0xda, 0x7e, 0x39, 0xae, 0x64, 0xc6, 0x70, 0x8c, 0x54, 0xc2, 0x16,
            0xcb, 0x96, 0xb7, 0x2e, 0x12, 0x13, 0xb4, 0x52, 0x2f, 0x8c, 0x9b, 0xa4, 0x0d, 0xb5,
            0xd9, 0x45, 0xb1, 0x1b, 0x69, 0xb9, 0x82, 0xc1, 0xbb, 0x9e, 0x3f, 0x3f, 0xac, 0x2b,
            0xc3, 0x69, 0x48, 0x8f, 0x76, 0xb2, 0x38, 0x35, 0x65, 0xd3, 0xff, 0xf9, 0x21, 0xf9,
            0x66, 0x4c, 0x97, 0x63, 0x7d, 0xa9, 0x76, 0x88, 0x12, 0xf6, 0x15, 0xc6, 0x8b, 0x13,
            0xb5, 0x2e,
        ];
        let expected_tag: &[u8] = &[
            0xc0, 0x87, 0x59, 0x24, 0xc1, 0xc7, 0x98, 0x79, 0x47, 0xde, 0xaf, 0xd8, 0x78, 0x0a,
            0xcf, 0x49,
        ];

        let sealed = seal(&key, &nonce, &aad, plaintext).expect("the seal works");
        assert_eq!(sealed.len(), plaintext.len() + TAG_LEN);
        assert_eq!(&sealed[..plaintext.len()], expected_ciphertext);
        assert_eq!(&sealed[plaintext.len()..], expected_tag);

        // And it opens.
        let opened = open(&key, &nonce, &aad, &sealed).expect("the seal opens");
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn a_changed_byte_does_not_open() {
        let key = [7u8; 32];
        let nonce = nonce_for(3, 1);
        let sealed = seal(&key, &nonce, b"aad", b"the secret words").unwrap();
        let mut broken = sealed.clone();
        broken[0] ^= 1;
        assert_eq!(
            open(&key, &nonce, b"aad", &broken),
            Err(CryptoError::Unauthenticated)
        );
    }

    #[test]
    fn the_wrong_aad_does_not_open() {
        let key = [7u8; 32];
        let nonce = nonce_for(3, 1);
        let sealed = seal(&key, &nonce, b"aad", b"the secret words").unwrap();
        assert_eq!(
            open(&key, &nonce, b"other", &sealed),
            Err(CryptoError::Unauthenticated)
        );
    }

    #[test]
    fn the_wrong_key_does_not_open() {
        let nonce = nonce_for(3, 1);
        let sealed = seal(&[7u8; 32], &nonce, b"aad", b"the secret words").unwrap();
        assert_eq!(
            open(&[8u8; 32], &nonce, b"aad", &sealed),
            Err(CryptoError::Unauthenticated)
        );
    }

    #[test]
    fn a_truncated_seal_does_not_open() {
        let key = [7u8; 32];
        let nonce = nonce_for(3, 1);
        let sealed = seal(&key, &nonce, b"aad", b"the secret words").unwrap();
        for cut in 0..sealed.len() {
            assert!(
                open(&key, &nonce, b"aad", &sealed[..cut]).is_err(),
                "a cut at {cut} opened"
            );
        }
    }

    #[test]
    fn the_nonce_is_a_counter_not_a_draw() {
        // The same segment in the same generation has the same nonce, so a
        // re-write of the same bytes produces the same sealed bytes.
        assert_eq!(nonce_for(9, 4), nonce_for(9, 4));
        assert_ne!(nonce_for(9, 4), nonce_for(9, 5));
        assert_ne!(nonce_for(9, 4), nonce_for(10, 4));
        assert_ne!(
            nonce_for_segment(9, crate::format::SegmentKind::Document, 0),
            nonce_for_segment(9, crate::format::SegmentKind::Chunk, 0)
        );
        assert_ne!(
            nonce_for_segment(9, crate::format::SegmentKind::Lexical, 0),
            nonce_for_segment(9, crate::format::SegmentKind::Vector, 0)
        );
    }

    #[test]
    fn the_same_bytes_seal_the_same_way() {
        let key = [3u8; 32];
        let nonce = nonce_for(1, 0);
        let a = seal(&key, &nonce, b"aad", b"same bytes").unwrap();
        let b = seal(&key, &nonce, b"aad", b"same bytes").unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn an_empty_plaintext_seals_and_opens() {
        let key = [3u8; 32];
        let nonce = nonce_for(1, 0);
        let sealed = seal(&key, &nonce, b"", b"").unwrap();
        assert_eq!(sealed.len(), TAG_LEN);
        assert_eq!(open(&key, &nonce, b"", &sealed).unwrap(), Vec::<u8>::new());
    }
}
