// SPDX-License-Identifier: AGPL-3.0-only

//! The built-in hashing embedder.
//!
//! This is the tool's DEFAULT dense arm, and it is here for a reason the
//! product cares about more than the technique: it needs **no download, no
//! licence and no model file**. A search tool whose whole promise is that
//! it works on the user's own machine, offline, cannot have its semantic
//! arm behind a model download and a consent prompt for the arm to exist
//! at all.
//!
//! The technique is **random indexing** (Cohen et al., "Random indexing for
//! retrieval"): each token is hashed to a dimension and a SIGN, and the
//! vector is the signed sum of the tokens' contributions. Two texts that
//! use the same words land near each other, and two texts that use
//! different words do not.
//!
//! What it is NOT: a neural embedding. It cannot tell that "car" and
//! "automobile" mean the same thing, and it does not read a sentence for
//! its meaning. It is a **distributional** signal over the words actually
//! present — a lexical cousin, not a paraphrase machine. The tool says so
//! in the status, and the neural model is the upgrade for a reader who
//! wants it.
//!
//! The signs matter: without them the sum of a dimension is a count of how
//! often its tokens appeared, and a text that happened to hit a crowded
//! dimension would look close to a text that hit it a lot. With the sign
//! chosen by the hash, a dimension's value is a signed sum, and a
//! cancellation is possible — which is what makes the distance mean
//! something.
//!
//! The dimension is a power of two so the modulo is a mask, and it is
//! small enough to be free and large enough that collisions are rare.

use rgy_core::hash::fnv1a_64;
use rgy_core::traits::{EmbedError, EmbedSpec, Embedder};

/// The model's id, as the status and the manifest record it.
pub const HASHING_MODEL_ID: &str = "rgy-hash-v1";
/// The embedding's version, as the manifest records it.
pub const HASHING_EMBEDDING_VERSION: u16 = 2;
/// The tokenizer's version: the core's folding, which is the same folding
/// the lexical index uses.
pub const HASHING_TOKENIZER_VERSION: u16 = 1;
/// The dimensions the embedder produces by default.
pub const HASHING_DIM: u16 = 256;

/// The embedder that needs nothing but the text.
#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy)]
pub struct HashingEmbedder {
    dim: usize,
}

#[cfg(feature = "std")]
impl HashingEmbedder {
    /// An embedder with the given number of dimensions.
    ///
    /// The dimension is rounded UP to a power of two, so the modulo is a
    /// mask and the hashing is uniform.
    pub fn new(dim: u16) -> Self {
        let dim = dim.max(1) as usize;
        let dim = dim.next_power_of_two();
        Self { dim }
    }

    /// The embedder with the default dimensions.
    pub fn standard() -> Self {
        Self::new(HASHING_DIM)
    }
}

#[cfg(feature = "std")]
impl Default for HashingEmbedder {
    fn default() -> Self {
        Self::standard()
    }
}

#[cfg(feature = "std")]
impl Embedder for HashingEmbedder {
    fn spec(&self) -> EmbedSpec {
        EmbedSpec {
            model_id: rgy_core::hash::fnv1a_64(HASHING_MODEL_ID.as_bytes()),
            dim: self.dim as u16,
            tokenizer_version: HASHING_TOKENIZER_VERSION,
            embedding_version: HASHING_EMBEDDING_VERSION,
        }
    }

    fn model_id(&self) -> &str {
        HASHING_MODEL_ID
    }

    fn dimensions(&self) -> usize {
        self.dim
    }

    /// Embed a batch of texts.
    ///
    /// The rows come back in the INPUT order, not in any order of the
    /// batch planner: the planner sorts by length to make the batches
    /// even, and a caller that indexed its output by the planner's order
    /// would attach every vector to the wrong text.
    fn embed_batch(&self, inputs: &[&str], output: &mut [f32]) -> Result<(), EmbedError> {
        if output.len() < inputs.len() * self.dim {
            return Err(EmbedError::OutputTooSmall);
        }
        for (index, text) in inputs.iter().enumerate() {
            let row = &mut output[index * self.dim..(index + 1) * self.dim];
            row.fill(0.0);
            // The terms are folded exactly the way the lexical index folds
            // them: the two arms must see the same words, or a document
            // that the lexical arm found would be invisible to the dense
            // one.
            for term in rgy_core::token::folded_terms(text.as_bytes()) {
                let hash = fnv1a_64(&term);
                let dimension = (hash as usize) & (self.dim - 1);
                // The sign comes from a DIFFERENT bit than the dimension,
                // so the dimension and the sign are independent.
                let sign = if (hash >> 63) & 1 == 1 {
                    -1.0f32
                } else {
                    1.0f32
                };
                row[dimension] += sign;

                // Character trigrams give morphological overlap for inflected
                // languages (e.g. PT-BR fatura/faturas/faturamento) offline.
                if word_has_at_least_5_chars(&term) {
                    if term.is_ascii() {
                        for w in term.windows(3) {
                            let th = fnv1a_64(w);
                            let tdim = (th as usize) & (self.dim - 1);
                            let tsign = if (th >> 63) & 1 == 1 {
                                -0.35f32
                            } else {
                                0.35f32
                            };
                            row[tdim] += tsign;
                        }
                    } else if let Ok(word) = core::str::from_utf8(&term) {
                        let mut c_iter = word.chars();
                        if let (Some(mut c0), Some(mut c1), Some(mut c2)) =
                            (c_iter.next(), c_iter.next(), c_iter.next())
                        {
                            let mut tri = [0u8; 12];
                            loop {
                                let n0 = c0.encode_utf8(&mut tri[0..4]).len();
                                let n1 = c1.encode_utf8(&mut tri[n0..n0 + 4]).len();
                                let n2 = c2.encode_utf8(&mut tri[n0 + n1..n0 + n1 + 4]).len();
                                let th = fnv1a_64(&tri[..n0 + n1 + n2]);
                                let tdim = (th as usize) & (self.dim - 1);
                                let tsign = if (th >> 63) & 1 == 1 {
                                    -0.35f32
                                } else {
                                    0.35f32
                                };
                                row[tdim] += tsign;
                                let Some(next_c) = c_iter.next() else {
                                    break;
                                };
                                c0 = c1;
                                c1 = c2;
                                c2 = next_c;
                            }
                        }
                    }
                }
            }
            // A text with no terms at all is a zero vector, and a zero
            // vector has no direction: the normalization refuses it and
            // the row stays zero, which the caller counts as "not
            // embedded".
            crate::embedder::norm::l2_normalize_in_place(row);
        }
        Ok(())
    }
}

#[inline]
fn word_has_at_least_5_chars(term: &[u8]) -> bool {
    if term.is_ascii() {
        return term.len() >= 5;
    }
    core::str::from_utf8(term).is_ok_and(|w| w.chars().nth(4).is_some())
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn the_same_text_gives_the_same_vector() {
        let embedder = HashingEmbedder::standard();
        let mut a = vec![0.0f32; embedder.dimensions()];
        let mut b = vec![0.0f32; embedder.dimensions()];
        embedder.embed_batch(&["the idmap config"], &mut a).unwrap();
        embedder.embed_batch(&["the idmap config"], &mut b).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn the_vector_is_unit_length() {
        let embedder = HashingEmbedder::standard();
        let mut out = vec![0.0f32; embedder.dimensions()];
        embedder
            .embed_batch(&["the idmap config"], &mut out)
            .unwrap();
        let sum: f64 = out.iter().map(|x| (*x as f64) * (*x as f64)).sum();
        assert!(
            (sum - 1.0).abs() < 1e-5,
            "the vector is not unit length: {sum}"
        );
    }

    #[test]
    fn the_rows_come_back_in_the_input_order() {
        let embedder = HashingEmbedder::standard();
        let mut one = vec![0.0f32; embedder.dimensions()];
        let mut two = vec![0.0f32; embedder.dimensions() * 2];
        embedder.embed_batch(&["alpha"], &mut one).unwrap();
        embedder.embed_batch(&["alpha", "beta"], &mut two).unwrap();
        assert_eq!(
            &two[..embedder.dimensions()],
            &one[..],
            "the first row moved"
        );
    }

    #[test]
    fn a_text_with_the_same_words_is_nearer_than_one_with_other_words() {
        let embedder = HashingEmbedder::standard();
        let mut query = vec![0.0f32; embedder.dimensions()];
        let mut near = vec![0.0f32; embedder.dimensions()];
        let mut far = vec![0.0f32; embedder.dimensions()];
        embedder
            .embed_batch(&["samba idmap configuration"], &mut query)
            .unwrap();
        embedder
            .embed_batch(&["samba idmap settings"], &mut near)
            .unwrap();
        embedder
            .embed_batch(&["nginx tls certificate"], &mut far)
            .unwrap();
        let dot = |a: &[f32], b: &[f32]| -> f64 {
            a.iter()
                .zip(b.iter())
                .map(|(x, y)| (*x as f64) * (*y as f64))
                .sum()
        };
        assert!(
            dot(&query, &near) > dot(&query, &far),
            "the texts that share words must be nearer"
        );
    }

    #[test]
    fn a_text_with_no_words_is_not_embedded() {
        let embedder = HashingEmbedder::standard();
        let mut out = vec![0.0f32; embedder.dimensions()];
        embedder.embed_batch(&["   "], &mut out).unwrap();
        assert!(
            out.iter().all(|x| *x == 0.0),
            "a text with no terms has no direction"
        );
    }

    #[test]
    fn the_output_must_be_big_enough() {
        let embedder = HashingEmbedder::standard();
        let mut out = vec![0.0f32; embedder.dimensions() - 1];
        assert_eq!(
            embedder.embed_batch(&["alpha"], &mut out),
            Err(EmbedError::OutputTooSmall)
        );
    }

    #[test]
    fn the_dimension_is_a_power_of_two() {
        for asked in [1u16, 3, 100, 255, 256, 1000] {
            let embedder = HashingEmbedder::new(asked);
            assert!(
                embedder.dimensions().is_power_of_two(),
                "{asked} gave {}",
                embedder.dimensions()
            );
            assert!(embedder.dimensions() >= asked as usize);
        }
    }

    #[test]
    fn the_model_has_a_name_and_a_version() {
        let embedder = HashingEmbedder::standard();
        assert_eq!(embedder.model_id(), HASHING_MODEL_ID);
        let spec = embedder.spec();
        assert_eq!(spec.dim, embedder.dimensions() as u16);
        assert_eq!(spec.embedding_version, HASHING_EMBEDDING_VERSION);
    }
}
