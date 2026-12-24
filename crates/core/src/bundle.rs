// SPDX-License-Identifier: AGPL-3.0-only

//! The exchange bundle: how two machines share an index.
//!
//! The design's Phase 5 says "multi-machine index sync (content-addressed
//! segments + signed manifest, opt-in, LAN)". This is the shape of it.
//!
//! **A bundle is its own format, and the index's formats are untouched.**
//! The index's segment header, its manifest and its records are FROZEN:
//! they carry versions and a migration contract, and a format that
//! changes for the sake of a transport would spend that contract on
//! nothing. So the bundle wraps the segments rather than replacing them,
//! and the bundle has its own magic and its own version.
//!
//! **Every segment carries its content address.** The bundle's index
//! names each segment by the SHA-256 of its bytes, so a segment that
//! arrives altered is caught by the address rather than by a reader
//! trusting it -- and two machines that hold the same segment hold the
//! same bytes, which is what makes the exchange small.
//!
//! **The segments are sealed with the shared secret.** The passphrase is
//! never written down and never travels: the bundle carries the SALT,
//! and the key is derived from the passphrase with PBKDF2. So a bundle on
//! a shared disk is a bundle nobody else can read, and a bundle on the
//! wire is a bundle nobody else can read.
//!
//! **The AAD of a segment is its own content address.** A sealed segment
//! therefore cannot be moved to another entry in the bundle -- the tag
//! would refuse it -- and a segment cannot be swapped for one the index
//! expects.
//!
//! **The index is authenticated, and it says who sent it.** The tag
//! covers the header and the index, so a bundle cannot be edited to name
//! another peer, and the peer name is in the AAD of that tag.
//!
//! **What this is NOT: a signature.** A MAC under a shared secret says
//! "a holder of the secret sent this", and it does not say "this peer
//! sent this" to a third party. The design says "signed manifest"; a real
//! signature needs a key pair, a certificate story and a revocation
//! list, and a tool that syncs over a LAN with the people who share the
//! house does not need any of them. The honest name is AUTHENTICATED,
//! and this file says so.

use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::{KEY_LEN, NONCE_LEN, TAG_LEN, nonce_for_segment};
use crate::format::SegmentKind;
use crate::kdf::{DEFAULT_ITERATIONS, SALT_LEN, pbkdf2_sha256};
use crate::sha256::Sha256;

/// The magic of a bundle.
pub const MAGIC: &[u8; 8] = b"RGYBNDL1";
/// The version of the bundle format.
pub const VERSION: u32 = 2;
/// The earlier bundle version whose segments used `(generation, seq)` nonces
/// without the segment kind mixed in.
const LEGACY_VERSION: u32 = 1;
/// The header's fixed length.
pub const HEADER_LEN: usize = 48;
/// The length of one index entry.
pub const ENTRY_LEN: usize = 56;
/// The length of the bundle's tag.
///
/// The bundle's tag is an HMAC-SHA256, so it is THIRTY-TWO bytes -- not
/// the AEAD's sixteen. The two are different tags over different things,
/// and using one length for both is how a reader ends up reading half a
/// tag as the body.
pub const BUNDLE_TAG_LEN: usize = 32;

/// The header flags.
pub const FLAG_SEALED: u32 = 1;

/// Why a bundle was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    /// The bytes are not a bundle.
    NotABundle,
    /// The bundle is another version.
    WrongVersion,
    /// The bundle is truncated.
    Truncated,
    /// The bundle's tag did not verify.
    ///
    /// The reason is not given: "wrong passphrase" and "changed bytes" are
    /// one answer, because the difference between them is an oracle.
    Unauthenticated,
    /// A segment's bytes are not the bytes its address names.
    ///
    /// This is NOT the same as the tag failing: the tag covers the index,
    /// and a segment's ADDRESS covers the segment. A bundle whose index is
    /// sound and whose segment is altered is caught here.
    AddressMismatch,
}

impl core::fmt::Display for BundleError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::NotABundle => "these bytes are not an index bundle",
            Self::WrongVersion => "the bundle's version is not this one",
            Self::Truncated => "the bundle is truncated",
            Self::Unauthenticated => "the bundle did not verify",
            Self::AddressMismatch => "a segment is not the bytes its address names",
        };
        f.write_str(s)
    }
}

/// One segment, as the bundle's index names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// What kind of store the segment holds.
    pub kind: SegmentKind,
    /// The segment's sequence number within its kind.
    pub seq: u16,
    /// The generation the segment belongs to.
    pub generation: u64,
    /// How many bytes the segment is.
    pub length: u64,
    /// How many records the segment holds.
    pub record_count: u64,
    /// The SHA-256 of the segment's bytes: its content address.
    pub address: [u8; 32],
}

impl Entry {
    /// The entry's bytes, as the index holds them.
    pub fn encode(&self) -> [u8; ENTRY_LEN] {
        let mut out = [0u8; ENTRY_LEN];
        out[0] = self.kind as u8;
        out[1] = 0;
        out[2..4].copy_from_slice(&self.seq.to_le_bytes());
        out[4..8].copy_from_slice(&(self.record_count as u32).to_le_bytes());
        out[8..16].copy_from_slice(&self.length.to_le_bytes());
        out[16..24].copy_from_slice(&self.generation.to_le_bytes());
        out[24..56].copy_from_slice(&self.address);
        out
    }

    /// Read an entry from the index.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ENTRY_LEN {
            return None;
        }
        let mut address = [0u8; 32];
        address.copy_from_slice(&bytes[24..56]);
        Some(Self {
            kind: SegmentKind::from_u8(bytes[0]).ok()?,
            seq: u16::from_le_bytes([bytes[2], bytes[3]]),
            record_count: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as u64,
            length: u64::from_le_bytes(bytes[8..16].try_into().unwrap_or([0; 8])),
            generation: u64::from_le_bytes(bytes[16..24].try_into().unwrap_or([0; 8])),
            address,
        })
    }
}

/// A bundle, as it is written and as it is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    /// Who sent it.
    pub peer: String,
    /// The salt the key was derived with.
    pub salt: Vec<u8>,
    /// The iteration count the key was derived with.
    pub iterations: u32,
    /// The index: what segments the bundle carries.
    pub index: Vec<Entry>,
    /// The segments, in the index's order.
    pub segments: Vec<Vec<u8>>,
}

impl Bundle {
    /// A bundle for a peer and its segments.
    pub fn new(peer: &str, salt: &[u8], iterations: u32) -> Self {
        Self {
            peer: String::from(peer),
            salt: salt.to_vec(),
            iterations,
            index: Vec::new(),
            segments: Vec::new(),
        }
    }

    /// Add a segment, and its content address.
    pub fn push(&mut self, entry: Entry, bytes: &[u8]) {
        self.index.push(entry);
        self.segments.push(bytes.to_vec());
    }

    /// The key the bundle's sealing uses, from a passphrase.
    pub fn key(&self, passphrase: &[u8]) -> [u8; KEY_LEN] {
        let derived = pbkdf2_sha256(passphrase, &self.salt, self.iterations, KEY_LEN);
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(&derived);
        key
    }

    /// The bundle's bytes, sealed under a passphrase.
    ///
    /// The passphrase is never written down and never travels: the SALT
    /// travels, and the key is derived from the passphrase with the salt.
    pub fn to_bytes(&self, passphrase: &[u8]) -> Vec<u8> {
        let key = self.key(passphrase);

        // The index: the entries, back to back.
        let mut index = Vec::with_capacity(self.index.len() * ENTRY_LEN);
        for entry in &self.index {
            index.extend_from_slice(&entry.encode());
        }

        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&FLAG_SEALED.to_le_bytes());
        out.extend_from_slice(&(self.peer.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.iterations.to_le_bytes());
        out.extend_from_slice(&(self.salt.len() as u32).to_le_bytes());
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.segments.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.index.len() as u32).to_le_bytes());
        out.resize(HEADER_LEN, 0);
        out.extend_from_slice(self.peer.as_bytes());
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&index);

        // The segments, each sealed with the AAD being its own content
        // address: a sealed segment cannot be moved to another entry.
        for (entry, bytes) in self.index.iter().zip(self.segments.iter()) {
            let nonce = nonce_for_segment(entry.generation, entry.kind, entry.seq);
            let sealed = crate::crypto::seal(&key, &nonce, &entry.address, bytes)
                .expect("the sealing cannot fail");
            out.extend_from_slice(&sealed);
        }

        // The tag over the header and the index. Its AAD is the peer's
        // name, so a bundle cannot be re-labelled as coming from another
        // peer.
        let mut mac = Sha256::new();
        mac.update(&out);
        mac.update(self.peer.as_bytes());
        let tag = crate::kdf::hmac_sha256(&key, &mac.finalize());
        out.extend_from_slice(&tag);
        out
    }

    /// Read a bundle's bytes.
    ///
    /// The passphrase is verified by the tag: a wrong one is refused with
    /// the SAME error as a changed bundle, because the difference between
    /// them is an oracle.
    pub fn from_bytes(bytes: &[u8], passphrase: &[u8]) -> Result<Self, BundleError> {
        if bytes.len() < HEADER_LEN + BUNDLE_TAG_LEN {
            return Err(BundleError::Truncated);
        }
        if &bytes[0..8] != MAGIC {
            return Err(BundleError::NotABundle);
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap_or([0; 4]));
        if version != VERSION && version != LEGACY_VERSION {
            return Err(BundleError::WrongVersion);
        }
        let peer_len = u32::from_le_bytes(bytes[16..20].try_into().unwrap_or([0; 4])) as usize;
        let iterations = u32::from_le_bytes(bytes[20..24].try_into().unwrap_or([0; 4]));
        let salt_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap_or([0; 4])) as usize;
        let index_len = u32::from_le_bytes(bytes[28..32].try_into().unwrap_or([0; 4])) as usize;
        let segments_len = u32::from_le_bytes(bytes[32..36].try_into().unwrap_or([0; 4])) as usize;
        let entries = u32::from_le_bytes(bytes[36..40].try_into().unwrap_or([0; 4])) as usize;

        let mut at = HEADER_LEN;
        let take = |at: &mut usize, len: usize| -> Option<&[u8]> {
            let end = at.checked_add(len)?;
            let slice = bytes.get(*at..end)?;
            *at = end;
            Some(slice)
        };
        let peer_bytes = take(&mut at, peer_len).ok_or(BundleError::Truncated)?;
        let peer = String::from_utf8_lossy(peer_bytes).into_owned();
        let salt = take(&mut at, salt_len)
            .ok_or(BundleError::Truncated)?
            .to_vec();
        let index_bytes = take(&mut at, index_len).ok_or(BundleError::Truncated)?;
        if index_bytes.len() != entries * ENTRY_LEN {
            return Err(BundleError::Truncated);
        }
        let mut index = Vec::with_capacity(entries);
        for chunk in index_bytes.as_chunks::<ENTRY_LEN>().0 {
            index.push(Entry::decode(chunk).ok_or(BundleError::Truncated)?);
        }

        // The key is derived from the passphrase and the salt, and the
        // bundle's own salt is what makes two bundles with the same
        // passphrase have different keys.
        let bundle = Bundle {
            peer,
            salt,
            iterations,
            index,
            segments: Vec::new(),
        };
        let key = bundle.key(passphrase);

        if segments_len != entries {
            return Err(BundleError::Truncated);
        }

        // The segments, each opened with the AAD being its own address.
        let mut segments = Vec::with_capacity(segments_len);
        for entry in &bundle.index {
            let length = entry.length as usize;
            let sealed =
                take(&mut at, length.saturating_add(TAG_LEN)).ok_or(BundleError::Truncated)?;
            let nonce = if version == LEGACY_VERSION {
                crate::crypto::nonce_for(entry.generation, entry.seq)
            } else {
                nonce_for_segment(entry.generation, entry.kind, entry.seq)
            };
            let opened = crate::crypto::open(&key, &nonce, &entry.address, sealed)
                .map_err(|_| BundleError::Unauthenticated)?;
            // The address is checked against the bytes: the tag covers the
            // INDEX, and this covers the SEGMENT.
            let digest = crate::sha256::sha256(&opened);
            if digest != entry.address {
                return Err(BundleError::AddressMismatch);
            }
            segments.push(opened);
        }

        // The tag over the header and the index.
        let body = &bytes[..bytes.len() - BUNDLE_TAG_LEN];
        let tag = &bytes[bytes.len() - BUNDLE_TAG_LEN..];
        let mut mac = Sha256::new();
        mac.update(body);
        mac.update(bundle.peer.as_bytes());
        let expected = crate::kdf::hmac_sha256(&key, &mac.finalize());
        let mut difference = 0u8;
        for index in 0..BUNDLE_TAG_LEN {
            difference |= expected[index] ^ tag[index];
        }
        if difference != 0 {
            return Err(BundleError::Unauthenticated);
        }

        Ok(Bundle { segments, ..bundle })
    }

    /// A fresh salt for a new bundle.
    ///
    /// The salt comes from the caller's randomness: a salt made of a
    /// counter is a salt an attacker can predict.
    pub fn fresh_salt(random: &[u8]) -> Vec<u8> {
        let mut salt = random.to_vec();
        salt.truncate(SALT_LEN);
        salt.resize(SALT_LEN, 0);
        salt
    }

    /// The default iteration count.
    pub fn default_iterations() -> u32 {
        DEFAULT_ITERATIONS
    }
}

/// The nonce length, for the callers that build one.
pub const NONCE_SIZE: usize = NONCE_LEN;

/// One document, as the exchange carries it.
///
/// The document is the FILE's path and the TEXT the index holds for it --
/// not the file's original bytes. For a plain text file those are the
/// same thing; for a PDF they are not, and the extracted text is what
/// the index can actually answer about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The file's identity, already in the peer's namespace.
    pub file_id: u64,
    /// Where the file lives, on the peer.
    pub path: Vec<u8>,
    /// The text the peer indexed.
    pub text: Vec<u8>,
}

/// Encode the documents, back to back.
///
/// The layout is one record after another: the file's id, the path's
/// length, the path, the text's length, the text. The lengths come
/// first, so a reader knows how much to skip without guessing.
pub fn encode_documents(documents: &[Document]) -> Vec<u8> {
    let mut out = Vec::new();
    for document in documents {
        out.extend_from_slice(&document.file_id.to_le_bytes());
        out.extend_from_slice(&(document.path.len() as u32).to_le_bytes());
        out.extend_from_slice(&document.path);
        out.extend_from_slice(&(document.text.len() as u32).to_le_bytes());
        out.extend_from_slice(&document.text);
    }
    out
}

/// Decode the documents.
///
/// A truncated payload is refused rather than half-read: a document that
/// is missing its text would be indexed as an EMPTY file, and an empty
/// file in the index is a file that answers nothing and looks like a
/// file that does not exist.
pub fn decode_documents(bytes: &[u8]) -> Option<Vec<Document>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < bytes.len() {
        if at + 12 > bytes.len() {
            return None;
        }
        let file_id = u64::from_le_bytes(bytes[at..at + 8].try_into().ok()?);
        let path_len = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().ok()?) as usize;
        let path_at = at + 12;
        let path_end = path_at.checked_add(path_len)?;
        if path_end + 4 > bytes.len() {
            return None;
        }
        let path = bytes[path_at..path_end].to_vec();
        let text_len = u32::from_le_bytes(bytes[path_end..path_end + 4].try_into().ok()?) as usize;
        let text_at = path_end + 4;
        let text_end = text_at.checked_add(text_len)?;
        if text_end > bytes.len() {
            return None;
        }
        out.push(Document {
            file_id,
            path,
            text: bytes[text_at..text_end].to_vec(),
        });
        at = text_end;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn entry(address: [u8; 32], seq: u16) -> Entry {
        Entry {
            kind: SegmentKind::Lexical,
            seq,
            generation: 3,
            length: 5,
            record_count: 1,
            address,
        }
    }

    fn bundle() -> Bundle {
        let bytes = b"hello".to_vec();
        let mut bundle = Bundle::new("peer-a", &[7u8; SALT_LEN], 1000);
        bundle.push(entry(crate::sha256::sha256(&bytes), 0), &bytes);
        bundle
    }

    #[test]
    fn the_seal_and_the_tag_agree() {
        let bundle = bundle();
        let key = bundle.key(b"the passphrase");
        let bytes = b"hello".to_vec();
        let address = crate::sha256::sha256(&bytes);
        let nonce = nonce_for_segment(3, SegmentKind::Lexical, 0);
        let sealed = crate::crypto::seal(&key, &nonce, &address, &bytes).unwrap();
        let opened = crate::crypto::open(&key, &nonce, &address, &sealed).unwrap();
        assert_eq!(opened, bytes);
        // And the tag over the same bytes.
        let mut mac = Sha256::new();
        mac.update(&sealed);
        mac.update(bundle.peer.as_bytes());
        let tag = crate::kdf::hmac_sha256(&key, &mac.finalize());
        let mut mac2 = Sha256::new();
        mac2.update(&sealed);
        mac2.update(bundle.peer.as_bytes());
        let tag2 = crate::kdf::hmac_sha256(&key, &mac2.finalize());
        assert_eq!(tag, tag2);
    }

    #[test]
    fn a_bundle_round_trips() {
        let bundle = bundle();
        let bytes = bundle.to_bytes(b"the passphrase");

        let read = Bundle::from_bytes(&bytes, b"the passphrase").expect("the bundle opens");
        assert_eq!(read.peer, "peer-a");
        assert_eq!(read.index.len(), 1);
        assert_eq!(read.segments[0], b"hello");
        assert_eq!(read.iterations, 1000);
    }

    #[test]
    fn the_wrong_passphrase_is_refused() {
        let bytes = bundle().to_bytes(b"the passphrase");
        assert_eq!(
            Bundle::from_bytes(&bytes, b"the wrong passphrase"),
            Err(BundleError::Unauthenticated)
        );
    }

    #[test]
    fn a_changed_byte_is_refused() {
        let mut bytes = bundle().to_bytes(b"the passphrase");
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        assert!(Bundle::from_bytes(&bytes, b"the passphrase").is_err());
    }

    #[test]
    fn bytes_that_are_not_a_bundle_are_refused() {
        assert_eq!(
            Bundle::from_bytes(&[0u8; 100], b"p"),
            Err(BundleError::NotABundle)
        );
        assert_eq!(
            Bundle::from_bytes(&[0u8; 10], b"p"),
            Err(BundleError::Truncated)
        );
    }

    #[test]
    fn another_version_is_refused() {
        let mut bytes = bundle().to_bytes(b"the passphrase");
        bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert_eq!(
            Bundle::from_bytes(&bytes, b"the passphrase"),
            Err(BundleError::WrongVersion)
        );
    }

    #[test]
    fn a_truncated_bundle_is_refused() {
        let bytes = bundle().to_bytes(b"the passphrase");
        for cut in [0, 10, HEADER_LEN, bytes.len() - 1] {
            assert!(
                Bundle::from_bytes(&bytes[..cut], b"the passphrase").is_err(),
                "a cut at {cut} was accepted"
            );
        }
    }

    #[test]
    fn the_ciphertext_does_not_hold_the_segment() {
        let bytes = bundle().to_bytes(b"the passphrase");
        assert!(
            !bytes.windows(5).any(|w| w == b"hello"),
            "the segment is in the bundle's bytes"
        );
    }

    #[test]
    fn the_peer_name_is_in_the_clear() {
        // The peer is not a secret: it is provenance, and the reader must
        // be able to see who sent a bundle before it opens it.
        let bytes = bundle().to_bytes(b"the passphrase");
        assert!(
            bytes.windows(6).any(|w| w == b"peer-a"),
            "the peer is not in the bundle's bytes"
        );
    }

    #[test]
    fn an_entry_round_trips() {
        for kind in [
            SegmentKind::Document,
            SegmentKind::Lexical,
            SegmentKind::Chunk,
            SegmentKind::Vector,
            SegmentKind::Entity,
            SegmentKind::NGram,
            SegmentKind::Wal,
        ] {
            let original = Entry {
                kind,
                ..entry(crate::sha256::sha256(b"hello"), 7)
            };
            let bytes = original.encode();
            assert_eq!(Entry::decode(&bytes), Some(original));
        }
        for bad in [0u8, 8, 255] {
            let mut bytes = entry(crate::sha256::sha256(b"hello"), 7).encode();
            bytes[0] = bad;
            assert_eq!(Entry::decode(&bytes), None, "bad code {bad} must fail");
        }
    }

    #[test]
    fn a_bundle_with_absurd_segments_len_is_refused() {
        let mut bytes = bundle().to_bytes(b"the passphrase");
        bytes[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            Bundle::from_bytes(&bytes, b"the passphrase"),
            Err(BundleError::Truncated)
        );
    }

    #[test]
    fn the_documents_round_trip() {
        let documents = vec![
            Document {
                file_id: 1,
                path: b"/home/peer/notes.md".to_vec(),
                text: b"the notes".to_vec(),
            },
            Document {
                file_id: 2,
                path: b"/home/peer/empty.md".to_vec(),
                text: Vec::new(),
            },
        ];
        let bytes = encode_documents(&documents);
        assert_eq!(decode_documents(&bytes), Some(documents));
    }

    #[test]
    fn a_truncated_document_is_refused() {
        let bytes = encode_documents(&[Document {
            file_id: 1,
            path: b"/a".to_vec(),
            text: b"the text".to_vec(),
        }]);
        for cut in 1..bytes.len() {
            assert!(
                decode_documents(&bytes[..cut]).is_none(),
                "a cut at {cut} was accepted"
            );
        }
    }

    #[test]
    fn legacy_v1_bundle_still_opens() {
        let b = bundle();
        let key = b.key(b"the passphrase");
        let mut index = Vec::with_capacity(b.index.len() * ENTRY_LEN);
        for entry in &b.index {
            index.extend_from_slice(&entry.encode());
        }
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&LEGACY_VERSION.to_le_bytes());
        out.extend_from_slice(&FLAG_SEALED.to_le_bytes());
        out.extend_from_slice(&(b.peer.len() as u32).to_le_bytes());
        out.extend_from_slice(&b.iterations.to_le_bytes());
        out.extend_from_slice(&(b.salt.len() as u32).to_le_bytes());
        out.extend_from_slice(&(index.len() as u32).to_le_bytes());
        out.extend_from_slice(&(b.segments.len() as u32).to_le_bytes());
        out.extend_from_slice(&(b.index.len() as u32).to_le_bytes());
        out.resize(HEADER_LEN, 0);
        out.extend_from_slice(b.peer.as_bytes());
        out.extend_from_slice(&b.salt);
        out.extend_from_slice(&index);
        for (entry, seg) in b.index.iter().zip(b.segments.iter()) {
            let nonce = crate::crypto::nonce_for(entry.generation, entry.seq);
            let sealed = crate::crypto::seal(&key, &nonce, &entry.address, seg).unwrap();
            out.extend_from_slice(&sealed);
        }
        let mut mac = Sha256::new();
        mac.update(&out);
        mac.update(b.peer.as_bytes());
        let tag = crate::kdf::hmac_sha256(&key, &mac.finalize());
        out.extend_from_slice(&tag);

        let read = Bundle::from_bytes(&out, b"the passphrase").expect("v1 bundle opens");
        assert_eq!(read.segments[0], b"hello");
    }
}
