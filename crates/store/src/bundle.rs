// SPDX-License-Identifier: AGPL-3.0-only

//! The exchange: what a peer sends, and what the receiver makes of it.
//!
//! **The peer sends DOCUMENTS, not segments.** The design's Phase 5 says
//! "multi-machine index sync (content-addressed segments + signed
//! manifest, opt-in, LAN)", and the segments it means are the DERIVED
//! ones -- the lexical index and the ANN graph -- and those cannot be
//! exchanged as they are.
//!
//! The reason is worth stating plainly, because it is the kind of thing a
//! design sketch gets wrong:
//!
//! * The lexical segment is a MERGE. It is the term dictionary of every
//!   document the index holds, so exchanging it means exchanging a merge,
//!   and merging two merges is not a thing -- the postings would have to
//!   be re-based, the dictionary re-sorted and the offsets recomputed.
//! * The ANN segment is a GRAPH over the vectors, and a graph is built
//!   from the vectors it holds. Two machines' graphs cannot be merged
//!   without rebuilding the neighbours.
//!
//! So the exchange carries the DOCUMENTS -- the paths and the text the
//! index holds -- and each machine indexes them ITSELF, with its own
//! pipeline, its own model and its own lexical index. The receiver's
//! index stays internally consistent, which is the property that matters
//! most and the one a segment exchange would put at risk.
//!
//! **The file's identity is namespaced.** The peer's file ids are the
//! peer's, and they would collide with the receiver's. So the exporter
//! maps them through the peer's namespace -- a random id per index -- and
//! the receiver adopts the namespaced ids as they are. The mapping is a
//! bijection, so nothing is lost, and a peer's file can never be the
//! receiver's file.
//!
//! **The path carries the peer.** The reader must be able to see that a
//! result comes from another machine, so the path is prefixed with the
//! peer's name. A path is the first thing the reader sees, and it
//! should say where the file lives.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use rgy_core::bundle::{Bundle, Document, Entry, decode_documents, encode_documents};
use rgy_core::format::{ChunkRecord128, FileRecord, SegmentKind};
use rgy_core::hash::mix64;

use crate::manifest::Manifest;
use crate::store::Store;

/// The sequence number of the text segment.
const TEXT_SEQ: u16 = 0;
/// The sequence number of the file-records segment.
const FILES_SEQ: u16 = 1;

/// Why an exchange could not be made or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExchangeError {
    /// The index has no generation yet.
    NoIndex,
    /// A segment the export needs is not readable.
    Segment(String),
    /// The bundle is not readable.
    Bundle(String),
    /// The bundle carries no documents.
    Empty,
}

impl core::fmt::Display for ExchangeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NoIndex => f.write_str("there is no index to exchange"),
            Self::Segment(what) => write!(f, "a segment is not readable: {what}"),
            Self::Bundle(what) => write!(f, "the bundle is not readable: {what}"),
            Self::Empty => f.write_str("the bundle carries no documents"),
        }
    }
}

/// Gather the index's documents into an exchange bundle.
///
/// The peer name is in the paths and in the bundle's header, and the
/// namespace is the peer's: the file ids are mapped through it, so the
/// receiver's files and the peer's files can never be the same file.
pub fn export_documents(
    store: &Store,
    manifest: &Manifest,
    namespace: u64,
    peer: &str,
    salt: &[u8],
    passphrase: &[u8],
) -> Result<Vec<u8>, ExchangeError> {
    let mut files_refs: Vec<_> = manifest
        .segments_of(SegmentKind::Document)
        .filter(|r| r.seq % 3 == FILES_SEQ)
        .collect();
    files_refs.sort_by_key(|r| r.seq);
    let mut paths: Vec<(u64, Vec<u8>)> = Vec::new();
    for reference in files_refs {
        let files = store
            .read_segment_payload(reference.generation, reference.kind, reference.seq)
            .map_err(|e| ExchangeError::Segment(e.to_string()))?;
        for record in decode_file_records(&files) {
            paths.push((record.file_id, record.path));
        }
    }

    let mut text_refs: BTreeMap<u16, u64> = BTreeMap::new();
    for reference in manifest.segments_of(SegmentKind::Document) {
        if reference.seq % 3 == TEXT_SEQ {
            text_refs.insert(reference.seq, reference.generation);
        }
    }

    // The texts, by the file's id: the chunks of a file, in order, across all shards.
    let mut texts: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
    const RECORD: usize = ChunkRecord128::LEN;
    let mut chunk_refs: Vec<_> = manifest.segments_of(SegmentKind::Chunk).collect();
    chunk_refs.sort_by_key(|r| r.seq);
    for chunk_ref in chunk_refs {
        let chunks = store
            .read_segment_payload(chunk_ref.generation, chunk_ref.kind, chunk_ref.seq)
            .map_err(|e| ExchangeError::Segment(e.to_string()))?;
        let text_seq = chunk_ref.seq.saturating_mul(3);
        let Some(&text_gen) = text_refs.get(&text_seq) else {
            return Err(ExchangeError::Segment(format!(
                "missing text segment for shard {}",
                chunk_ref.seq
            )));
        };
        let text = store
            .read_segment_payload(text_gen, SegmentKind::Document, text_seq)
            .map_err(|e| ExchangeError::Segment(e.to_string()))?;
        for chunk in chunks.as_chunks::<RECORD>().0 {
            let Some(record) = ChunkRecord128::decode(chunk) else {
                continue;
            };
            let start = record.text_offset as usize;
            let end = start.saturating_add(record.text_len as usize);
            if end > text.len() {
                continue;
            }
            texts
                .entry(record.file_id)
                .or_default()
                .extend_from_slice(&text[start..end]);
        }
    }

    // The documents, in the order of the file records -- so the export is
    // deterministic, and the same index always gives the same bundle.
    let prefix = format!("{peer}:");
    let mut documents = Vec::with_capacity(paths.len());
    for (file_id, path) in &paths {
        let body = texts.remove(file_id).unwrap_or_default();
        let mut full = prefix.as_bytes().to_vec();
        full.extend_from_slice(path);
        documents.push(Document {
            file_id: mix64(namespace ^ file_id),
            path: full,
            text: body,
        });
    }

    if documents.is_empty() {
        return Err(ExchangeError::Empty);
    }

    let mut bundle = Bundle::new(peer, salt, Bundle::default_iterations());
    let payload = encode_documents(&documents);
    bundle.push(
        Entry {
            kind: SegmentKind::Document,
            seq: TEXT_SEQ,
            generation: manifest.head.generation,
            length: payload.len() as u64,
            record_count: documents.len() as u64,
            address: rgy_core::sha256::sha256(&payload),
        },
        &payload,
    );
    Ok(bundle.to_bytes(passphrase))
}

/// Read an exchange bundle's documents.
///
/// The bundle is authenticated before anything is read out of it: a
/// bundle that does not verify is not a bundle, and a reader that pulled
/// documents out of it first would be reading an attacker's bytes.
pub fn import_documents(
    bytes: &[u8],
    passphrase: &[u8],
) -> Result<(String, Vec<Document>), ExchangeError> {
    let bundle =
        Bundle::from_bytes(bytes, passphrase).map_err(|e| ExchangeError::Bundle(e.to_string()))?;
    let entry = bundle.index.first().ok_or(ExchangeError::Empty)?;
    let payload = bundle.segments.first().ok_or(ExchangeError::Empty)?;
    let documents = decode_documents(payload)
        .ok_or_else(|| ExchangeError::Bundle(String::from("the documents are not readable")))?;
    if documents.is_empty() {
        return Err(ExchangeError::Empty);
    }
    // The address is checked against the bytes, once more, on this side:
    // the bundle's tag covers the index, and the address covers the
    // payload.
    if rgy_core::sha256::sha256(payload) != entry.address {
        return Err(ExchangeError::Bundle(String::from(
            "the documents are not the bytes their address names",
        )));
    }
    Ok((bundle.peer, documents))
}

/// The file records of the documents, for the receiver's index.
pub fn file_records(documents: &[Document]) -> Vec<FileRecord> {
    documents
        .iter()
        .map(|document| FileRecord {
            file_id: document.file_id,
            path: document.path.clone(),
        })
        .collect()
}

/// The file records of the documents, decoded.
fn decode_file_records(bytes: &[u8]) -> Vec<FileRecord> {
    rgy_core::format::decode_file_records(bytes).unwrap_or_default()
}
