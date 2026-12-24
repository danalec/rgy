// SPDX-License-Identifier: AGPL-3.0-only

//! An embedder that answers `Unsupported`.
//!
//! The default build carries no model: a model is an explicitly installed
//! artifact, and a search tool that silently downloaded one would be a
//! different product than the one this is.
//!
//! So the null embedder is not a stub to be filled in later — it is the
//! honest answer of a build with no model installed, and the answer every
//! caller must handle. It writes nothing at all: a refused embed must not
//! leave half-written vectors behind.

use rgy_core::traits::{EmbedError, EmbedSpec, Embedder};

/// The embedder that says there is none.
#[derive(Debug, Clone, Copy, Default)]
pub struct NullEmbedder;

impl Embedder for NullEmbedder {
    fn spec(&self) -> EmbedSpec {
        EmbedSpec {
            model_id: 0,
            dim: 0,
            tokenizer_version: 0,
            embedding_version: 0,
        }
    }

    fn model_id(&self) -> &str {
        ""
    }

    fn dimensions(&self) -> usize {
        0
    }

    fn embed_batch(&self, _inputs: &[&str], _output: &mut [f32]) -> Result<(), EmbedError> {
        Err(EmbedError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The null embedder refuses, and it says so with the one error that
    /// means "there is no model".
    #[test]
    fn the_null_embedder_refuses() {
        let embedder = NullEmbedder;
        let mut output = [1.0f32; 4];
        let err = embedder.embed_batch(&["hello"], &mut output).unwrap_err();
        assert_eq!(err, EmbedError::Unsupported);
        assert_eq!(embedder.model_id(), "");
        assert_eq!(embedder.dimensions(), 0);
        assert_eq!(embedder.spec().model_id, 0);
    }

    /// A refused embed writes nothing: the caller's buffer is untouched.
    #[test]
    fn a_refused_embed_writes_nothing() {
        let embedder = NullEmbedder;
        let mut output = [1.0f32, 2.0, 3.0, 4.0];
        let before = output;
        assert!(embedder.embed_batch(&["a", "b"], &mut output).is_err());
        assert_eq!(output, before);
    }
}
