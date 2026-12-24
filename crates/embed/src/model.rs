// SPDX-License-Identifier: AGPL-3.0-only

//! The model card, the install gate, and the store of installed models.
//!
//! The product rule this module enforces: **the default build carries no
//! model and makes no network call.** A model is an artifact the user
//! explicitly installs, with a pinned SHA-256 verified *before* it is
//! loaded, and there is no auto-update.
//!
//! So the crate owns three things and no more:
//!
//! 1. [`crate::model::Card`] — what a model is: its identity, its
//!    dimension, its pinned digest, its licences, its tokenizer version,
//!    its quantisation, its size and its context ceiling.
//! 2. [`crate::model::InstallConsent`] — the explicit yes. Nothing in this
//!    crate builds a granted consent for the caller; the caller (the CLI)
//!    shows the scope line and records the answer.
//! 3. [`crate::model::ModelStore`] — what is installed. It lists the
//!    models and it refuses an install that has no consent behind it or
//!    whose bytes do not hash to the pinned digest.
//!
//! The store never downloads anything. It takes the bytes the caller
//! already has and checks them. The downloader lives in the CLI, where the
//! network policy lives; this crate has no HTTP client and never will.
//! The digest comes from [`crate::sha256`].

use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;
use core::fmt;
use core::write;

use rgy_core::hash::fnv1a_64;
use rgy_core::traits::{EmbedSpec, ModelId};

use rgy_core::sha256::{hex_decode, sha256, sha256_hex};

/// The version of the embedding pipeline itself.
///
/// Bumped whenever the same text under the same model would produce a
/// different vector — a different pooling, a different normalization, a
/// different truncation. It is part of [`EmbedSpec`] and therefore part of
/// every vector's identity: vectors of different versions are never scored
/// together.
pub const EMBEDDING_VERSION: u16 = 1;

/// How a model's weights are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum Quantisation {
    /// 32-bit floating point. The oracle: the bytes the eval compares
    /// against.
    #[default]
    Fp32 = 0,
    /// 16-bit floating point.
    Fp16 = 1,
    /// 8-bit integers, dynamically quantised.
    Int8 = 2,
}

impl Quantisation {
    /// The name the card and the status line use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fp32 => "fp32",
            Self::Fp16 => "fp16",
            Self::Int8 => "int8",
        }
    }
}

/// What a model card must say before a model may be installed.
///
/// The card is the *pinned identity* of a model: the digest is what the
/// bytes are checked against, and the tokenizer version is part of the
/// vector identity. A card without a digest is not a card — it is a wish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    /// The model's repository name, e.g. `intfloat/multilingual-e5-small`.
    pub id: String,
    /// The dimension of the vectors it produces.
    pub dim: u16,
    /// The SHA-256 of the model file, hex. Verified before it is loaded.
    pub sha256: String,
    /// The licences the model ships under.
    pub licenses: Vec<String>,
    /// The tokenizer's version, hashed from its file.
    pub tokenizer_version: u16,
    /// How the weights are stored.
    pub quantisation: Quantisation,
    /// The exact size of the model file, in bytes.
    pub byte_size: u64,
    /// The model's context ceiling, in tokens.
    pub max_tokens: u32,
}

impl Card {
    /// A card with the fields an install needs and nothing else filled in.
    pub fn new(id: &str, dim: u16, sha256: &str) -> Self {
        Self {
            id: id.to_string(),
            dim,
            sha256: sha256.to_string(),
            licenses: Vec::new(),
            tokenizer_version: 1,
            quantisation: Quantisation::default(),
            byte_size: 0,
            max_tokens: 512,
        }
    }

    /// Whether the card carries everything an install needs.
    ///
    /// A card with no digest is refused: without a pinned digest there is
    /// nothing to verify the bytes against, and an unverifiable model is
    /// exactly the thing the privacy section forbids.
    pub fn is_complete(&self) -> bool {
        !self.id.is_empty()
            && self.dim > 0
            && self.digest().is_some()
            && !self.licenses.is_empty()
            && self.tokenizer_version > 0
            && self.byte_size > 0
            && self.max_tokens > 0
    }

    /// The pinned digest, parsed.
    pub fn digest(&self) -> Option<[u8; 32]> {
        let bytes = hex_decode(&self.sha256)?;
        if bytes.len() != 32 {
            return None;
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        Some(out)
    }

    /// Whether the bytes are the model this card pins.
    ///
    /// The check is the digest, and only the digest: the same bytes under
    /// two cards are the same model, and two cards that pin the same digest
    /// are the same model however they spell their id.
    pub fn verify(&self, bytes: &[u8]) -> bool {
        match self.digest() {
            Some(expected) => sha256(bytes) == expected,
            None => false,
        }
    }

    /// The canonical identity bytes of the card.
    ///
    /// The encoding is fixed: the id, a separator, the dimension, the
    /// digest, the tokenizer version, the quantisation and the context
    /// ceiling. Two cards that differ in any of these have different
    /// identities, and therefore different model ids — so two different
    /// models never share an id and a vector of one is never scored against
    /// a vector of the other.
    pub fn identity(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.id.as_bytes());
        out.push(0);
        out.extend_from_slice(&self.dim.to_le_bytes());
        out.push(0);
        out.extend_from_slice(self.sha256.to_ascii_lowercase().as_bytes());
        out.push(0);
        out.extend_from_slice(&self.tokenizer_version.to_le_bytes());
        out.push(self.quantisation as u8);
        out.extend_from_slice(&self.max_tokens.to_le_bytes());
        out
    }

    /// The id a vector carries: a hash of the card's identity.
    pub fn model_id(&self) -> ModelId {
        fnv1a_64(&self.identity())
    }

    /// The spec a vector of this model carries.
    pub fn spec(&self) -> EmbedSpec {
        EmbedSpec {
            model_id: self.model_id(),
            dim: self.dim,
            tokenizer_version: self.tokenizer_version,
            embedding_version: EMBEDDING_VERSION,
        }
    }
}

/// The explicit consent a caller must construct before a model may be
/// downloaded.
///
/// Nothing in this crate grants one. The CLI prints the scope line — the
/// model id, the licences, the size — and builds the consent from the
/// user's answer. A consent that is not granted, or that names another
/// model or another digest, is refused by [`ModelStore::install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallConsent {
    /// The model the user named.
    pub model_id: String,
    /// The digest the user was shown and approved, hex.
    pub expected_sha256: String,
    /// Whether the user agreed.
    pub granted: bool,
}

impl InstallConsent {
    /// The consent to ask about: the scope line the CLI prints, before the
    /// answer is known.
    pub fn requested(card: &Card) -> Self {
        Self {
            model_id: card.id.clone(),
            expected_sha256: card.sha256.clone(),
            granted: false,
        }
    }

    /// The user's answer.
    pub fn answer(mut self, granted: bool) -> Self {
        self.granted = granted;
        self
    }

    /// Whether the consent covers exactly this card.
    ///
    /// All three must hold: the user agreed, the consent names this model,
    /// and the consent names this digest. A consent for another model is
    /// not consent for this one.
    pub fn covers(&self, card: &Card) -> bool {
        self.granted
            && self.model_id == card.id
            && self.expected_sha256.eq_ignore_ascii_case(&card.sha256)
    }
}

/// An install: the model, and the consent to install it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    /// The card of the model to install.
    pub card: Card,
    /// The consent to install it.
    pub consent: InstallConsent,
}

impl InstallRequest {
    /// A request with a card and a consent.
    pub fn new(card: Card, consent: InstallConsent) -> Self {
        Self { card, consent }
    }

    /// The request to ask about: the consent is not yet granted.
    pub fn requested(card: Card) -> Self {
        let consent = InstallConsent::requested(&card);
        Self { card, consent }
    }

    /// The user's answer, carried on the request.
    pub fn answer(mut self, granted: bool) -> Self {
        self.consent.granted = granted;
        self
    }
}

/// Why an install was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// The card does not carry everything an install needs.
    IncompleteCard,
    /// There is no consent behind the request.
    ConsentDenied,
    /// The consent names another model than the card.
    ModelIdMismatch,
    /// The consent names another digest than the card.
    ConsentDigestMismatch {
        /// The digest the card pins.
        expected: String,
        /// The digest the consent names.
        actual: String,
    },
    /// The bytes do not hash to the pinned digest.
    DigestMismatch {
        /// The digest the card pins.
        expected: String,
        /// The digest of the bytes that were offered.
        actual: String,
    },
    /// The bytes are not the size the card says.
    SizeMismatch {
        /// The size the card says.
        expected: u64,
        /// The size of the bytes that were offered.
        actual: u64,
    },
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IncompleteCard => f.write_str("the model card is incomplete"),
            Self::ConsentDenied => f.write_str("the install was not consented to"),
            Self::ModelIdMismatch => f.write_str("the consent names another model"),
            Self::ConsentDigestMismatch { expected, actual } => {
                write!(
                    f,
                    "the consent names another digest: {actual} != {expected}"
                )
            }
            Self::DigestMismatch { expected, actual } => {
                write!(f, "the model digest does not match: {actual} != {expected}")
            }
            Self::SizeMismatch { expected, actual } => {
                write!(f, "the model size does not match: {actual} != {expected}")
            }
        }
    }
}

/// A model the user installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModel {
    /// The card of the model.
    pub card: Card,
    /// Where the bytes live, as the installer recorded it.
    pub path: String,
}

/// The models the user installed.
///
/// The store is the answer to "what is installed"; the install path is the
/// answer to "may this be installed", and the answer is *no* unless a
/// consent covers the card and the bytes hash to the pinned digest.
#[derive(Debug, Clone, Default)]
pub struct ModelStore {
    models: Vec<InstalledModel>,
}

impl ModelStore {
    /// An empty store: no model is installed, which is the default build's
    /// honest state.
    pub fn new() -> Self {
        Self { models: Vec::new() }
    }

    /// The installed models, in the order they were installed.
    pub fn list(&self) -> &[InstalledModel] {
        &self.models
    }

    /// The installed model with this id.
    pub fn get(&self, id: &str) -> Option<&InstalledModel> {
        self.models.iter().find(|m| m.card.id == id)
    }

    /// How many models are installed.
    pub fn len(&self) -> usize {
        self.models.len()
    }

    /// Whether no model is installed.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Installs a model, if the request is allowed and the bytes are the
    /// model the card pins.
    ///
    /// The store does not download: `bytes` are the bytes the caller
    /// already has, and they are verified here. An install of the same id
    /// replaces the earlier entry — that is an explicit update, not an
    /// automatic one: it happened because the user asked for that model
    /// and consented to that digest.
    pub fn install(
        &mut self,
        request: &InstallRequest,
        bytes: &[u8],
        path: &str,
    ) -> Result<&InstalledModel, InstallError> {
        if !request.card.is_complete() {
            return Err(InstallError::IncompleteCard);
        }
        if !request.consent.granted {
            return Err(InstallError::ConsentDenied);
        }
        if request.consent.model_id != request.card.id {
            return Err(InstallError::ModelIdMismatch);
        }
        if !request
            .consent
            .expected_sha256
            .eq_ignore_ascii_case(&request.card.sha256)
        {
            return Err(InstallError::ConsentDigestMismatch {
                expected: request.card.sha256.clone(),
                actual: request.consent.expected_sha256.clone(),
            });
        }
        let actual = sha256_hex(bytes);
        if !actual.eq_ignore_ascii_case(&request.card.sha256) {
            return Err(InstallError::DigestMismatch {
                expected: request.card.sha256.clone(),
                actual,
            });
        }
        if request.card.byte_size != bytes.len() as u64 {
            return Err(InstallError::SizeMismatch {
                expected: request.card.byte_size,
                actual: bytes.len() as u64,
            });
        }

        let installed = InstalledModel {
            card: request.card.clone(),
            path: path.to_string(),
        };
        match self
            .models
            .iter_mut()
            .find(|m| m.card.id == installed.card.id)
        {
            Some(slot) => *slot = installed,
            None => self.models.push(installed),
        }
        Ok(self.models.last().expect("the model was just installed"))
    }

    /// Removes an installed model, and returns it.
    pub fn remove(&mut self, id: &str) -> Option<InstalledModel> {
        let at = self.models.iter().position(|m| m.card.id == id)?;
        Some(self.models.remove(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec;

    /// A card whose bytes are the model file "rgy model".
    fn card() -> Card {
        let bytes = b"rgy model";
        Card {
            id: "acme/e5-small".to_string(),
            dim: 384,
            sha256: sha256_hex(bytes),
            licenses: vec!["apache-2.0".to_string()],
            tokenizer_version: 3,
            quantisation: Quantisation::Int8,
            byte_size: bytes.len() as u64,
            max_tokens: 512,
        }
    }

    /// A card with no digest is refused: an unverifiable model is not a
    /// model the user may install.
    #[test]
    fn a_card_without_a_digest_is_incomplete() {
        let mut c = card();
        c.sha256 = String::new();
        assert!(!c.is_complete());
        c.sha256 = "not hex".to_string();
        assert!(!c.is_complete());
        c.sha256 = "ab".to_string();
        assert!(!c.is_complete());
        assert!(!c.verify(b"rgy model"));
    }

    /// The right bytes verify; the wrong ones do not.
    #[test]
    fn verify_accepts_the_right_bytes_and_refuses_the_wrong_ones() {
        let c = card();
        assert!(c.verify(b"rgy model"));
        assert!(!c.verify(b"rgy mode"));
        assert!(!c.verify(b""));
    }

    /// Two different models never share an id; the same card always does.
    #[test]
    fn the_model_id_is_a_hash_of_the_card_identity() {
        let a = card();
        let b = card();
        assert_eq!(a.model_id(), b.model_id());
        let mut c = card();
        c.id = "acme/e5-other".to_string();
        assert_ne!(a.model_id(), c.model_id());
        let mut d = card();
        d.dim = 768;
        assert_ne!(a.model_id(), d.model_id());
        let mut e = card();
        e.tokenizer_version = 4;
        assert_ne!(a.model_id(), e.model_id());
    }

    /// The spec carries the model's identity, its dimension and the
    /// pipeline's version.
    #[test]
    fn the_spec_carries_the_identity() {
        let c = card();
        let spec = c.spec();
        assert_eq!(spec.model_id, c.model_id());
        assert_eq!(spec.dim, 384);
        assert_eq!(spec.tokenizer_version, 3);
        assert_eq!(spec.embedding_version, EMBEDDING_VERSION);
    }

    /// An install without a consent is refused.
    #[test]
    fn an_install_without_consent_is_refused() {
        let c = card();
        let request = InstallRequest::requested(c.clone());
        let mut store = ModelStore::new();
        let err = store
            .install(&request, b"rgy model", "/models/e5.onnx")
            .unwrap_err();
        assert_eq!(err, InstallError::ConsentDenied);
        assert!(store.is_empty());
    }

    /// An install whose bytes do not match the pinned digest is refused.
    #[test]
    fn an_install_with_the_wrong_bytes_is_refused() {
        let c = card();
        let request = InstallRequest::requested(c.clone()).answer(true);
        let mut store = ModelStore::new();
        let err = store
            .install(&request, b"not the model", "/models/e5.onnx")
            .unwrap_err();
        assert!(matches!(err, InstallError::DigestMismatch { .. }));
        assert!(store.is_empty());
    }

    /// A consent for another model does not install this one.
    #[test]
    fn a_consent_for_another_model_is_refused() {
        let c = card();
        let mut consent = InstallConsent::requested(&c).answer(true);
        consent.model_id = "acme/something-else".to_string();
        let request = InstallRequest::new(c.clone(), consent);
        let mut store = ModelStore::new();
        let err = store
            .install(&request, b"rgy model", "/models/e5.onnx")
            .unwrap_err();
        assert_eq!(err, InstallError::ModelIdMismatch);
    }

    /// The consented, verified install lands in the store and is listed.
    #[test]
    fn a_consented_verified_install_is_listed() {
        let c = card();
        let request = InstallRequest::requested(c.clone()).answer(true);
        let mut store = ModelStore::new();
        store
            .install(&request, b"rgy model", "/models/e5.onnx")
            .unwrap();
        assert_eq!(store.len(), 1);
        let installed = store.get("acme/e5-small").expect("the model is installed");
        assert_eq!(installed.card.model_id(), c.model_id());
        assert_eq!(installed.path, "/models/e5.onnx");
    }

    /// An install of the same id replaces the earlier one: an update is
    /// explicit, never automatic.
    #[test]
    fn installing_the_same_id_replaces_it() {
        let c = card();
        let request = InstallRequest::requested(c.clone()).answer(true);
        let mut store = ModelStore::new();
        store
            .install(&request, b"rgy model", "/models/one.onnx")
            .unwrap();
        store
            .install(&request, b"rgy model", "/models/two.onnx")
            .unwrap();
        assert_eq!(store.len(), 1);
        assert_eq!(store.get("acme/e5-small").unwrap().path, "/models/two.onnx");
    }

    /// The store starts empty: the default build carries no model.
    #[test]
    fn the_store_starts_empty() {
        let store = ModelStore::new();
        assert!(store.is_empty());
        assert_eq!(store.list().len(), 0);
        assert!(store.get("acme/e5-small").is_none());
    }

    /// The error messages name what went wrong.
    #[test]
    fn the_errors_explain_themselves() {
        let c = card();
        let request = InstallRequest::requested(c.clone());
        let mut store = ModelStore::new();
        let err = store
            .install(&request, b"rgy model", "/models/e5.onnx")
            .unwrap_err();
        let text = format!("{err}");
        assert!(text.contains("consented"), "{text}");
    }
}
