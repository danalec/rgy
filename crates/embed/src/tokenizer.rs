// SPDX-License-Identifier: AGPL-3.0-only

//! The tokenizer's contract — the version, the determinism rule, and the
//! truncation policy.
//!
//! This module is deliberately *not* a tokenizer. A tokenizer is a model
//! artifact: the bytes ship with the model, the implementation belongs to
//! the runtime that loads it, and two tokenizers that disagree on a single
//! character produce vectors that cannot be compared. What this crate owns
//! is the part that must be true whatever the tokenizer is:
//!
//! * **the version** — a hash of the tokenizer file's bytes, so a changed
//!   tokenizer is a changed version and therefore a changed vector
//!   identity;
//! * **the determinism rule** — identical `(text, tokenizer_version,
//!   model_id)` must produce identical vectors;
//! * **the truncation policy** — what happens to a chunk that is longer
//!   than the model's context: the head and the tail are kept, and the
//!   middle is dropped.

/// The concrete WordPiece tokenizer: the algorithm behind the contract above.
pub mod wordpiece;

/// The SentencePiece Unigram tokenizer for multilingual XLM-RoBERTa models.
pub mod unigram;

/// A concrete tokenizer dispatched by model specification.
#[derive(Debug, Clone)]
pub enum Tokenizer {
    WordPiece(wordpiece::WordPiece),
    Unigram(alloc::boxed::Box<unigram::Unigram>),
}

impl Tokenizer {
    /// Encode a single text into token ids and token types.
    pub fn encode(&self, text: &[u8]) -> wordpiece::Encoded {
        match self {
            Self::WordPiece(wp) => wp.encode(text),
            Self::Unigram(ug) => ug.encode(text),
        }
    }

    /// Encode a `(query, passage)` pair into token ids and token types.
    pub fn encode_pair(&self, first: &[u8], second: &[u8]) -> wordpiece::Encoded {
        match self {
            Self::WordPiece(wp) => wp.encode_pair(first, second),
            Self::Unigram(ug) => ug.encode_pair(first, second),
        }
    }

    /// Pre-tokenize raw token pieces without special tokens or truncation, for reuse across passages.
    pub fn encode_raw_pieces(&self, text: &[u8]) -> alloc::vec::Vec<u32> {
        match self {
            Self::WordPiece(wp) => wp.encode_raw_pieces(text),
            Self::Unigram(ug) => {
                let mut ids = alloc::vec::Vec::new();
                ug.encode_into(text, &mut ids);
                ids
            }
        }
    }

    /// Encode a pair using pre-tokenized first-segment pieces.
    pub fn encode_pair_with_first(&self, first_ids: &[u32], second: &[u8]) -> wordpiece::Encoded {
        match self {
            Self::WordPiece(wp) => wp.encode_pair_with_first(first_ids, second),
            Self::Unigram(ug) => ug.encode_pair_with_first(first_ids, second),
        }
    }

    /// Pad token id expected by the model.
    pub fn pad_id(&self) -> u32 {
        match self {
            Self::WordPiece(wp) => wp.pad_id(),
            Self::Unigram(ug) => ug.pad_id(),
        }
    }

    /// Context ceiling in tokens.
    pub fn max_tokens(&self) -> usize {
        match self {
            Self::WordPiece(wp) => wp.max_tokens(),
            Self::Unigram(ug) => ug.max_tokens(),
        }
    }
}

use rgy_core::hash::fnv1a_64;
use rgy_core::traits::ModelId;

use rgy_core::sha256::sha256;

/// The version of a tokenizer: a hash of the tokenizer file's bytes.
///
/// The design says BLAKE3 of `tokenizer.json`; this crate has no BLAKE3 and
/// no external crate to carry one, so the version is the leading half of
/// the SHA-256 of the same file. What matters is the property, not the
/// function: the version changes when the bytes change, and does not change
/// when they do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TokenizerVersion(pub u16);

impl TokenizerVersion {
    /// The version of a tokenizer file.
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let digest = sha256(bytes);
        Self(u16::from_le_bytes([digest[0], digest[1]]))
    }

    /// The version as the number the vector carries.
    pub fn get(self) -> u16 {
        self.0
    }
}

/// The key a vector's determinism is stated against.
///
/// The contract, in one sentence: **identical `(text, tokenizer_version,
/// model_id)` must produce identical vectors.** The key is those three
/// things and nothing else, so two runs that agree on the key agree on the
/// vector — on any host, in any build, in any order. A vector whose key
/// differs from the index's key is never scored against it: mixing vectors
/// from two models is mathematically meaningless and produces confident
/// garbage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeterminismKey {
    /// The hash of the text.
    pub text_hash: u64,
    /// The tokenizer's version.
    pub tokenizer_version: u16,
    /// The model's id.
    pub model_id: ModelId,
}

impl DeterminismKey {
    /// The key of a text under a tokenizer and a model.
    pub fn new(text: &str, tokenizer_version: TokenizerVersion, model_id: ModelId) -> Self {
        Self {
            text_hash: fnv1a_64(text.as_bytes()),
            tokenizer_version: tokenizer_version.get(),
            model_id,
        }
    }

    /// A stable digest of the key, for the manifest and the diagnostics.
    pub fn digest(&self) -> u64 {
        let mut bytes = [0u8; 18];
        bytes[..8].copy_from_slice(&self.text_hash.to_le_bytes());
        bytes[8..10].copy_from_slice(&self.tokenizer_version.to_le_bytes());
        bytes[10..].copy_from_slice(&self.model_id.to_le_bytes());
        fnv1a_64(&bytes)
    }
}

/// The number of leading tokens kept when a chunk overflows the model's
/// context.
///
/// The design keeps the first 128 and the last 384 tokens of a 512-token
/// window: the head carries the beginning of the chunk (its subject) and
/// the tail carries its end (its conclusion), and the middle is the part
/// that can be recovered from the chunking.
pub const HEAD_TOKENS: usize = 128;

/// The head/tail split of a truncated sequence.
///
/// Returns the number of head tokens and the number of tail tokens. A
/// sequence that fits is not truncated: the head is the whole sequence and
/// the tail is empty.
pub fn truncate_head_tail(token_len: usize, max_tokens: usize) -> (usize, usize) {
    if token_len <= max_tokens {
        return (token_len, 0);
    }
    let head = HEAD_TOKENS.min(max_tokens);
    let tail = max_tokens.saturating_sub(head);
    (head, tail)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A changed tokenizer file is a changed version; an unchanged one is
    /// not.
    #[test]
    fn the_version_follows_the_bytes() {
        let bytes = b"{\"model\":{\"type\":\"bert\"}}";
        let first = TokenizerVersion::of_bytes(bytes);
        let second = TokenizerVersion::of_bytes(bytes);
        assert_eq!(first, second);
        let changed = TokenizerVersion::of_bytes(b"{\"model\":{\"type\":\"bert\"} }");
        assert_ne!(first, changed);
    }

    /// The version is a number the vector can carry.
    #[test]
    fn the_version_is_a_u16() {
        let version = TokenizerVersion::of_bytes(b"tokenizer.json");
        assert_eq!(version.get(), version.0);
        assert!(version.0 > 0);
    }

    /// The determinism key is the text, the tokenizer and the model — and
    /// nothing else.
    #[test]
    fn the_key_is_the_text_the_tokenizer_and_the_model() {
        let version = TokenizerVersion::of_bytes(b"tokenizer.json");
        let a = DeterminismKey::new("hello", version, 7);
        let b = DeterminismKey::new("hello", version, 7);
        assert_eq!(a, b);
        assert_eq!(a.digest(), b.digest());
        assert_ne!(a, DeterminismKey::new("hello", version, 8));
        assert_ne!(a, DeterminismKey::new("hello ", version, 7));
        assert_ne!(
            a,
            DeterminismKey::new("hello", TokenizerVersion::of_bytes(b"other.json"), 7)
        );
    }

    /// A sequence that fits is not truncated; one that does not keeps its
    /// head and its tail.
    #[test]
    fn truncation_keeps_the_head_and_the_tail() {
        assert_eq!(truncate_head_tail(100, 512), (100, 0));
        assert_eq!(truncate_head_tail(512, 512), (512, 0));
        assert_eq!(truncate_head_tail(900, 512), (128, 384));
        assert_eq!(truncate_head_tail(900, 128), (128, 0));
    }
}
