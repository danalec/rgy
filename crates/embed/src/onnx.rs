// SPDX-License-Identifier: AGPL-3.0-only

//! The ONNX seam: the C-ABI contract, and the trait a host implements.
//!
//! # Why a trait and not `dlopen`
//!
//! The design (§9.2) offers two backends: the `ort` crate, or a narrow
//! C-ABI seam. Neither is available here — the library tree links no
//! external crate, hard rule, checked by `scripts/check-vendoring.sh` —
//! and the second option, a hand-written `dlopen`/`LoadLibrary`, would put
//! a dynamic loader, four untyped function pointers and a `status` code
//! that nothing in this repository can check into the crate. The unsafe
//! would be here, untestable, and would have to be trusted on every host
//! the product runs on.
//!
//! So the crate owns the **contract** and the caller owns the **runtime**:
//!
//! * [`crate::onnx::EmbedRequest`], [`crate::onnx::EmbedResponse`],
//!   [`crate::onnx::RerankRequest`] and [`crate::onnx::RerankResponse`] are
//!   the `#[repr(C)]` layouts a small shared library would fill in — the
//!   narrow C-ABI of the design, spelled out;
//! * [`crate::onnx::OnnxBackend`] is the trait a host implements over those
//!   layouts, and the only thing this crate calls;
//! * [`crate::onnx::OnnxStatus`] is the status vocabulary, and it is the
//!   same one the C-ABI carries, so a host that bridges to a shared library
//!   translates nothing.
//!
//! The host owns the model file, the ONNX Runtime, the tokenizer and the
//! threads. This crate owns the batching, the normalization, the budget,
//! the identity and the refusal to load a model that is not the one that
//! was pinned.
//!
//! The three entry points a shared library would export — `ort_create`,
//! `ort_run` and `ort_destroy` — are named by the typedefs below, so a
//! host's library and the host's adapter speak the same dialect. The crate
//! itself never calls them: it performs no `unsafe` call at all, which is
//! the point of choosing the trait over a hand-written `dlopen`.

use rgy_core::traits::{Candidate, EmbedError};

/// Clean-room `#![no_std]` ONNX runtime modules.
pub mod graph;
pub mod math;
pub mod modular;
pub mod native;
pub mod ops;
pub mod proto;
pub mod simd;
pub mod tensor;

/// The status of a successful call.
pub const ORT_OK: i32 = 0;
/// The runtime refused the input.
pub const ORT_INVALID_INPUT: i32 = 1;
/// The model could not be loaded.
pub const ORT_MODEL_UNAVAILABLE: i32 = 2;
/// The runtime failed.
pub const ORT_BACKEND_FAILURE: i32 = 3;
/// The output buffer was too small.
pub const ORT_OUTPUT_TOO_SMALL: i32 = 4;

/// The C-ABI request a shared library receives for one embedding batch.
///
/// A host that bridges to such a library fills these fields and calls the
/// library's `ort_run`. The crate does not call such a library itself (see
/// the module note); the layout is fixed here so a host implements *this*
/// dialect and not a second one.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EmbedRequest {
    /// How many rows the batch has.
    pub rows: u32,
    /// The padded length of every row.
    pub seq_len: u32,
    /// The dimension of one vector.
    pub dim: u32,
    /// The token ids: `rows * seq_len` of them, row-major, right-padded.
    pub token_ids: *const u32,
    /// The output: `rows * dim` floats, row-major.
    pub out: *mut f32,
}

/// The C-ABI answer to an [`EmbedRequest`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct EmbedResponse {
    /// One of the `ORT_*` codes.
    pub status: i32,
    /// How many floats were written.
    pub written: u32,
}

/// The C-ABI request a shared library receives for one rerank batch.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RerankRequest {
    /// The query's token count.
    pub query_len: u32,
    /// The query's token ids.
    pub query: *const u32,
    /// How many pairs the batch holds.
    pub pairs: u32,
    /// The passages' token ids, `pairs` runs of them.
    pub passages: *const u32,
    /// The passage lengths, one per pair.
    pub passage_lens: *const u32,
    /// The output: one score per pair.
    pub out: *mut f32,
}

/// The C-ABI answer to a [`RerankRequest`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct RerankResponse {
    /// One of the `ORT_*` codes.
    pub status: i32,
    /// How many scores were written.
    pub written: u32,
}

/// The entry points a small shared library exports.
///
/// The crate does not call these: it performs no `unsafe` call and holds
/// no library handle (see the module note). They are spelled out here
/// because they *are* the seam's wire contract — a host that bridges to a
/// shared library implements exactly these three, with exactly these
/// layouts, and the host's adapter turns them into an [`OnnxBackend`].
pub type OrtCreate =
    unsafe extern "C" fn(model_path: *const u8, options: *const u8) -> *mut core::ffi::c_void;

/// Runs one batch: the request in, the response out, the status as the
/// return value and in the response.
pub type OrtRun = unsafe extern "C" fn(
    session: *mut core::ffi::c_void,
    request: *const EmbedRequest,
    response: *mut EmbedResponse,
) -> i32;

/// Releases a session.
pub type OrtDestroy = unsafe extern "C" fn(session: *mut core::ffi::c_void);

/// What the runtime said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnnxStatus {
    /// It worked.
    Ok,
    /// The input was refused.
    InvalidInput,
    /// The model could not be loaded.
    ModelUnavailable,
    /// The runtime failed.
    BackendFailure,
    /// The output buffer was too small.
    OutputTooSmall,
}

impl OnnxStatus {
    /// The status of a call that worked.
    pub const OK: Self = Self::Ok;

    /// The C-ABI code of a status.
    pub fn code(self) -> i32 {
        match self {
            Self::Ok => ORT_OK,
            Self::InvalidInput => ORT_INVALID_INPUT,
            Self::ModelUnavailable => ORT_MODEL_UNAVAILABLE,
            Self::BackendFailure => ORT_BACKEND_FAILURE,
            Self::OutputTooSmall => ORT_OUTPUT_TOO_SMALL,
        }
    }

    /// The status of a C-ABI code. An unknown code is a backend failure:
    /// a runtime this crate does not know is not a runtime it can trust.
    pub fn from_code(code: i32) -> Self {
        match code {
            ORT_OK => Self::Ok,
            ORT_INVALID_INPUT => Self::InvalidInput,
            ORT_MODEL_UNAVAILABLE => Self::ModelUnavailable,
            ORT_OUTPUT_TOO_SMALL => Self::OutputTooSmall,
            _ => Self::BackendFailure,
        }
    }
}

/// The status becomes the error the core knows.
///
/// `Ok` is not an error and has no meaning here; it is mapped to
/// [`EmbedError::Backend`], which is the "that cannot happen" answer. A
/// refused input is reported as [`EmbedError::TokenOverflow`]: the only
/// input this crate sends is a padded token batch, and the only reason a
/// runtime refuses one is that it does not fit.
impl From<OnnxStatus> for EmbedError {
    fn from(status: OnnxStatus) -> Self {
        match status {
            OnnxStatus::Ok => Self::Backend,
            OnnxStatus::InvalidInput => Self::TokenOverflow,
            OnnxStatus::ModelUnavailable => Self::ModelUnavailable,
            OnnxStatus::BackendFailure => Self::Backend,
            OnnxStatus::OutputTooSmall => Self::OutputTooSmall,
        }
    }
}

/// The runtime a host installs.
///
/// The trait is the whole seam: the crate never sees a file name, a
/// library handle or an `unsafe` call. Everything the host does behind it
/// — loading the ONNX graph, tokenizing, choosing the threads — is the
/// host's business, and everything this crate does with the answers — the
/// batching, the L2 normalization, the identity, the budget — is the
/// crate's.
pub trait OnnxBackend {
    /// The dimension of the vectors the model produces.
    fn dim(&self) -> u16;

    /// How many tokens the model's tokenizer produces for a text.
    ///
    /// The crate needs the count to plan the batches; the host owns the
    /// tokenizer, so the host answers.
    fn token_count(&self, text: &[u8]) -> usize;

    /// Tokenize a batch of texts once, returning token id sequences when supported.
    /// Backends that return `Some` can be driven via [`Self::embed_tokenized`] so
    /// planning and inference share a single tokenization pass.
    fn tokenize_batch(&self, _texts: &[&[u8]]) -> Option<alloc::vec::Vec<alloc::vec::Vec<u32>>> {
        None
    }

    /// Embed pre-tokenized sequences directly without re-tokenizing inputs.
    fn embed_tokenized(
        &mut self,
        _token_ids: &[&[u32]],
        _out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        Err(OnnxStatus::BackendFailure)
    }

    /// Embeds a batch of texts.
    ///
    /// `texts` holds the batch's texts; `out` must have room for
    /// `texts.len() * dim()` floats, row-major. The implementation may
    /// return the vectors unnormalized: this crate normalizes them.
    fn embed(&mut self, texts: &[&[u8]], out: &mut [f32]) -> Result<(), OnnxStatus>;

    /// Tokenize `(query, passage)` pairs once when supported so rerankers can plan
    /// and score without repeating tokenization.
    fn tokenize_pairs(
        &self,
        _query: &[u8],
        _passages: &[&[u8]],
    ) -> Option<alloc::vec::Vec<crate::tokenizer::wordpiece::Encoded>> {
        None
    }

    /// Score pre-tokenized `(query, passage)` pairs directly.
    fn score_tokenized(
        &mut self,
        _encoded: &[crate::tokenizer::wordpiece::Encoded],
        _out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        Err(OnnxStatus::BackendFailure)
    }

    /// Scores (query, passage) pairs for the cross-encoder.
    ///
    /// `out` must have room for one score per pair. The scores are logits,
    /// not probabilities, and the crate does not pretend otherwise.
    fn score(
        &mut self,
        query: &[u8],
        passages: &[&[u8]],
        out: &mut [f32],
    ) -> Result<(), OnnxStatus>;
}

/// Host-supplied safe bridge implementing the C-ABI [`EmbedRequest`]/[`RerankRequest`]
/// wire contract (without embedding `unsafe` inside `rgy-embed`).
pub trait ExternalOrtRuntime {
    fn dim(&self) -> u16;
    fn pad_id(&self) -> u32 {
        0
    }
    fn max_tokens(&self) -> usize {
        512
    }
    fn tokenize(&self, text: &[u8]) -> alloc::vec::Vec<u32>;
    fn run_embed(
        &mut self,
        req: &EmbedRequest,
        padded_ids: &[u32],
        out: &mut [f32],
    ) -> EmbedResponse;
    fn run_rerank(
        &mut self,
        _req: &RerankRequest,
        _query_ids: &[u32],
        _passages_flat: &[u32],
        _passage_lens: &[u32],
        _out: &mut [f32],
    ) -> RerankResponse {
        RerankResponse {
            status: ORT_MODEL_UNAVAILABLE,
            written: 0,
        }
    }
}

/// Adapter turning any host [`ExternalOrtRuntime`] into a standard [`OnnxBackend`].
pub struct ExternalOrtAdapter<R> {
    runtime: R,
}

impl<R: ExternalOrtRuntime> ExternalOrtAdapter<R> {
    /// Wrap an external ORT runtime bridge.
    pub fn new(runtime: R) -> Self {
        Self { runtime }
    }
}

impl<R: ExternalOrtRuntime> OnnxBackend for ExternalOrtAdapter<R> {
    fn dim(&self) -> u16 {
        self.runtime.dim()
    }

    fn token_count(&self, text: &[u8]) -> usize {
        self.runtime.tokenize(text).len()
    }

    fn tokenize_batch(&self, texts: &[&[u8]]) -> Option<alloc::vec::Vec<alloc::vec::Vec<u32>>> {
        Some(texts.iter().map(|t| self.runtime.tokenize(t)).collect())
    }

    fn embed_tokenized(&mut self, token_ids: &[&[u32]], out: &mut [f32]) -> Result<(), OnnxStatus> {
        if token_ids.is_empty() {
            return Ok(());
        }
        let dim = usize::from(self.runtime.dim());
        let rows = token_ids.len();
        if out.len() < rows * dim {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let seq_len = token_ids
            .iter()
            .map(|s| s.len())
            .max()
            .unwrap_or(0)
            .clamp(1, self.runtime.max_tokens().max(1));
        let pad = self.runtime.pad_id();
        let mut padded = alloc::vec![pad; rows * seq_len];
        for (r, seq) in token_ids.iter().enumerate() {
            let keep = seq.len().min(seq_len);
            padded[r * seq_len..r * seq_len + keep].copy_from_slice(&seq[..keep]);
        }
        let req = EmbedRequest {
            rows: rows as u32,
            seq_len: seq_len as u32,
            dim: dim as u32,
            token_ids: padded.as_ptr(),
            out: out.as_mut_ptr(),
        };
        let resp = self.runtime.run_embed(&req, &padded, out);
        match OnnxStatus::from_code(resp.status) {
            OnnxStatus::Ok => Ok(()),
            err => Err(err),
        }
    }

    fn embed(&mut self, texts: &[&[u8]], out: &mut [f32]) -> Result<(), OnnxStatus> {
        let encoded: alloc::vec::Vec<alloc::vec::Vec<u32>> =
            texts.iter().map(|t| self.runtime.tokenize(t)).collect();
        let refs: alloc::vec::Vec<&[u32]> = encoded.iter().map(alloc::vec::Vec::as_slice).collect();
        self.embed_tokenized(&refs, out)
    }

    fn score(
        &mut self,
        query: &[u8],
        passages: &[&[u8]],
        out: &mut [f32],
    ) -> Result<(), OnnxStatus> {
        if passages.is_empty() {
            return Ok(());
        }
        if out.len() < passages.len() {
            return Err(OnnxStatus::OutputTooSmall);
        }
        let q_ids = self.runtime.tokenize(query);
        let mut p_flat = alloc::vec::Vec::new();
        let mut p_lens = alloc::vec::Vec::with_capacity(passages.len());
        for p in passages {
            let ids = self.runtime.tokenize(p);
            p_lens.push(ids.len() as u32);
            p_flat.extend_from_slice(&ids);
        }
        let req = RerankRequest {
            query_len: q_ids.len() as u32,
            query: q_ids.as_ptr(),
            pairs: passages.len() as u32,
            passages: p_flat.as_ptr(),
            passage_lens: p_lens.as_ptr(),
            out: out.as_mut_ptr(),
        };
        let resp = self.runtime.run_rerank(&req, &q_ids, &p_flat, &p_lens, out);
        match OnnxStatus::from_code(resp.status) {
            OnnxStatus::Ok => Ok(()),
            err => Err(err),
        }
    }
}

/// Where a candidate's text comes from.
///
/// The core's [`Candidate`] carries an offset and a length, not a pointer:
/// a path is bytes, and a candidate is a range in a buffer somebody else
/// owns. The reranker needs the bytes, so it asks the source that owns
/// them.
pub trait PassageSource {
    /// The text of a candidate, if the candidate is still live.
    fn passage(&self, candidate: &Candidate) -> Option<&[u8]>;
}

/// A source behind a reference is a source.
///
/// A caller that holds the text in a local and lends it to the reranker
/// should not have to give up the local to do it.
impl<T: PassageSource + ?Sized> PassageSource for &T {
    fn passage(&self, candidate: &Candidate) -> Option<&[u8]> {
        (**self).passage(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The status vocabulary is the same one the C-ABI carries.
    #[test]
    fn the_status_codes_round_trip() {
        for status in [
            OnnxStatus::Ok,
            OnnxStatus::InvalidInput,
            OnnxStatus::ModelUnavailable,
            OnnxStatus::BackendFailure,
            OnnxStatus::OutputTooSmall,
        ] {
            assert_eq!(OnnxStatus::from_code(status.code()), status);
        }
        assert_eq!(OnnxStatus::from_code(-1), OnnxStatus::BackendFailure);
    }

    /// A missing model is told apart from a broken one.
    #[test]
    fn a_missing_model_is_not_a_broken_one() {
        assert_eq!(
            EmbedError::from(OnnxStatus::ModelUnavailable),
            EmbedError::ModelUnavailable
        );
        assert_eq!(
            EmbedError::from(OnnxStatus::BackendFailure),
            EmbedError::Backend
        );
        assert_eq!(
            EmbedError::from(OnnxStatus::OutputTooSmall),
            EmbedError::OutputTooSmall
        );
    }
}
