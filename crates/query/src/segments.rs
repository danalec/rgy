// SPDX-License-Identifier: AGPL-3.0-only

//! The retrievers that read a segment.
//!
//! The executor takes its retrievers as trait objects, and these are the
//! ones that answer from a segment's bytes. Nothing here opens a file: the
//! segment arrives as a `&[u8]` region, which is what an mmap gives and
//! what a decrypted block gives, and the reader is the same either way.

use alloc::vec::Vec;

use rgy_core::lexical::{LexicalLookup, LexicalSegment};
use rgy_core::traits::{AnnIndex, ChunkId, CoreConfig};

use crate::exec::{DenseRetriever, LexicalRetriever, Scored};
use crate::result::QueryError;

enum LookupSlot<'a> {
    Owned(LexicalLookup),
    Borrowed(&'a LexicalLookup),
}

impl LookupSlot<'_> {
    #[inline]
    fn as_ref(&self) -> &LexicalLookup {
        match self {
            Self::Owned(l) => l,
            Self::Borrowed(l) => l,
        }
    }
}

/// The lexical arm, over one lexical segment.
///
/// The retriever holds the **query's terms**, not the query text: the terms
/// are folded once, when the retriever is built, and the segment is asked
/// for them. Folding at query time instead would fold the same text once
/// per segment, and the segments are many.
pub struct SegmentLexical<'a> {
    segment: LexicalSegment<'a>,
    lookup: LookupSlot<'a>,
    terms: Vec<Vec<u8>>,
    field_weights: [u16; 8],
}

impl<'a> SegmentLexical<'a> {
    /// Build a retriever over a segment, for a query's terms.
    pub fn new(segment: LexicalSegment<'a>, terms: Vec<Vec<u8>>, field_weights: [u16; 8]) -> Self {
        let lookup = LookupSlot::Owned(segment.build_lookup());
        Self {
            segment,
            lookup,
            terms,
            field_weights,
        }
    }

    /// Build a retriever reusing a borrowed prebuilt [`LexicalLookup`] (zero clone).
    pub fn with_borrowed_lookup(
        segment: LexicalSegment<'a>,
        lookup: &'a LexicalLookup,
        terms: Vec<Vec<u8>>,
        field_weights: [u16; 8],
    ) -> Self {
        Self {
            segment,
            lookup: LookupSlot::Borrowed(lookup),
            terms,
            field_weights,
        }
    }

    /// The terms this retriever looks up.
    pub fn terms(&self) -> &[Vec<u8>] {
        &self.terms
    }

    /// How many documents the segment holds.
    pub fn doc_count(&self) -> u32 {
        self.segment.doc_count()
    }
}

impl LexicalRetriever for SegmentLexical<'_> {
    fn search(&self, limit: u16) -> Result<Vec<Scored>, QueryError> {
        let refs: Vec<&[u8]> = self.terms.iter().map(|t| t.as_slice()).collect();
        let hits = self.segment.search_with_lookup(
            self.lookup.as_ref(),
            &refs,
            &self.field_weights,
            Some(limit as usize),
        );
        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            // A posting names a document by its SLOT; the caller wants the
            // chunk, so the slot is resolved here rather than passed on.
            let chunk_id = self
                .segment
                .doc(h.doc_id as u32)
                .map(|d| d.chunk_id)
                .unwrap_or(h.doc_id);
            out.push(Scored {
                chunk_id,
                score_q16: h.score_q16,
            });
        }
        Ok(out)
    }
}

/// The field weights the configuration names, in the posting mask's order.
pub fn field_weights(config: &CoreConfig) -> [u16; 8] {
    config.field_weights_q8
}

/// The terms of a query, folded the way the index folded the documents.
pub fn query_terms(query: &[u8]) -> Vec<Vec<u8>> {
    rgy_core::token::folded_terms(query)
}

/// Query terms expanded with language-aware stems (`~<stem>`) and optional
/// bilingual technical synonyms (`PT-BR <-> EN`).
pub fn query_terms_for_lang(
    query: &[u8],
    lang: rgy_core::lang::LangId,
    bilingual: bool,
) -> Vec<Vec<u8>> {
    rgy_core::stem::expand_query_terms(query, lang, bilingual)
}

/// The dense arm, over an ANN index.
///
/// The index is the core's trait, so the executor does not know whether it
/// is an HNSW graph or an IVF-PQ index, and the ANN crate does not know
/// anything about the query plan. The score comes back in Q16.16, so the
/// fusion sees the same scale the lexical arm's score is on.
pub struct SegmentDense<'a, E: core::fmt::Display + 'static> {
    index: &'a dyn AnnIndex<Error = E>,
    query: Vec<f32>,
}

impl<'a, E: core::fmt::Display + 'static> SegmentDense<'a, E> {
    /// Build a dense arm over an index, for a query's vector.
    pub fn new(index: &'a dyn AnnIndex<Error = E>, query: Vec<f32>) -> Self {
        Self { index, query }
    }

    /// The score of one candidate, for the reranker's shortlist.
    pub fn score_of(&self, chunk_id: ChunkId) -> i64 {
        let mut hits = [rgy_core::traits::AnnHit::default(); 1];
        let Ok(n) = self.index.search(&self.query, 1, &mut hits) else {
            return 0;
        };
        if n == 0 || hits[0].id != chunk_id {
            return 0;
        }
        hits[0].score_q16 as i64
    }
}

impl<E: core::fmt::Display + 'static> DenseRetriever for SegmentDense<'_, E> {
    fn search(&self, limit: u16) -> Result<Vec<Scored>, QueryError> {
        let k = limit.max(1) as usize;
        let mut hits = alloc::vec![rgy_core::traits::AnnHit::default(); k];
        let n = self
            .index
            .search(&self.query, k, &mut hits)
            .map_err(|_| QueryError::RetrieverFailed)?;
        let mut out = Vec::with_capacity(n);
        for hit in hits.iter().take(n) {
            out.push(Scored {
                chunk_id: hit.id,
                score_q16: hit.score_q16 as i64,
            });
        }
        Ok(out)
    }

    fn score_of(&self, chunk_id: ChunkId) -> i64 {
        SegmentDense::score_of(self, chunk_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use rgy_core::bm25::Bm25;
    use rgy_core::lexical::{LexicalBuilder, LexicalDoc, Posting};

    fn segment() -> Vec<u8> {
        let mut b = LexicalBuilder::new(Bm25::DEFAULT);
        let docs = [
            "samba mounts after idmap change",
            "nginx tls handshake configuration",
            "samba share permissions denied",
        ];
        let mut chunk = 10u64;
        for text in docs {
            let doc_id = b.push_doc(LexicalDoc {
                doc_id: 0,
                chunk_id: chunk,
                file_id: 1,
                token_count: 100,
                total_len: 100,
            });
            chunk += 10;
            for term in rgy_core::token::folded_terms(text.as_bytes()) {
                b.push_posting(
                    &term,
                    Posting {
                        doc_id,
                        tf: 1,
                        field_mask: 0b1000,
                    },
                );
            }
        }
        b.finish()
    }

    #[test]
    fn a_query_finds_the_document_that_holds_its_terms() {
        let payload = segment();
        let seg = LexicalSegment::new(&payload).unwrap();
        let terms = query_terms(b"samba permissions");
        let retriever = SegmentLexical::new(seg, terms, field_weights(&CoreConfig::DEFAULT));
        let hits = retriever.search(10).unwrap();
        assert_eq!(hits.len(), 2);
        // Both documents hold "samba"; the one that also holds
        // "permissions" comes first. The chunk id is the document's, not
        // its slot.
        assert_eq!(hits[0].chunk_id, 30);
        assert!(hits[0].score_q16 > hits[1].score_q16);
    }

    #[test]
    fn a_query_with_no_term_in_the_segment_finds_nothing() {
        let payload = segment();
        let seg = LexicalSegment::new(&payload).unwrap();
        let terms = query_terms(b"kubernetes");
        let retriever = SegmentLexical::new(seg, terms, field_weights(&CoreConfig::DEFAULT));
        assert!(retriever.search(10).unwrap().is_empty());
    }

    #[test]
    fn the_limit_is_honoured() {
        let payload = segment();
        let seg = LexicalSegment::new(&payload).unwrap();
        let terms = query_terms(b"samba nginx permissions configuration tls handshake");
        let retriever = SegmentLexical::new(seg, terms, field_weights(&CoreConfig::DEFAULT));
        assert_eq!(retriever.search(1).unwrap().len(), 1);
    }

    #[test]
    fn the_same_query_gives_the_same_scores() {
        let payload = segment();
        let seg = LexicalSegment::new(&payload).unwrap();
        let terms = query_terms(b"samba idmap");
        let a = SegmentLexical::new(seg, terms.clone(), field_weights(&CoreConfig::DEFAULT))
            .search(10)
            .unwrap();
        let seg = LexicalSegment::new(&payload).unwrap();
        let b = SegmentLexical::new(seg, terms, field_weights(&CoreConfig::DEFAULT))
            .search(10)
            .unwrap();
        assert_eq!(a, b);
    }

    /// An ANN index that answers with a fixed list.
    ///
    /// The query crate does not depend on `rgy-ann` — the ANN crate does not
    /// know anything about the query plan — so the dense arm is tested
    /// against the core's trait, and the real index is tested in its own
    /// crate.
    struct FakeAnn {
        hits: Vec<rgy_core::traits::AnnHit>,
    }

    impl AnnIndex for FakeAnn {
        type Error = core::convert::Infallible;

        fn config(&self) -> rgy_core::traits::AnnConfig {
            rgy_core::traits::AnnConfig::default()
        }

        fn len(&self) -> u64 {
            self.hits.len() as u64
        }

        fn insert(
            &mut self,
            _id: rgy_core::traits::VectorId,
            _vector: &[f32],
        ) -> Result<(), Self::Error> {
            Ok(())
        }

        fn delete(&mut self, _id: rgy_core::traits::VectorId) -> Result<bool, Self::Error> {
            Ok(false)
        }

        fn search(
            &self,
            _query: &[f32],
            k: usize,
            out: &mut [rgy_core::traits::AnnHit],
        ) -> Result<usize, Self::Error> {
            let n = k.min(self.hits.len()).min(out.len());
            out[..n].copy_from_slice(&self.hits[..n]);
            Ok(n)
        }

        fn compact(
            &mut self,
            _live: &dyn Fn(rgy_core::traits::VectorId) -> bool,
        ) -> Result<u64, Self::Error> {
            Ok(0)
        }
    }

    #[test]
    fn the_dense_arm_answers_from_the_index() {
        let ann = FakeAnn {
            hits: vec![
                rgy_core::traits::AnnHit {
                    id: 10,
                    score_q16: 900,
                },
                rgy_core::traits::AnnHit {
                    id: 20,
                    score_q16: 400,
                },
            ],
        };
        let arm = SegmentDense::new(&ann, vec![0.1, 0.2, 0.3]);
        let hits = DenseRetriever::search(&arm, 10).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].chunk_id, 10);
        assert_eq!(hits[0].score_q16, 900);
        assert_eq!(hits[1].chunk_id, 20);
    }

    #[test]
    fn the_dense_arm_honours_its_limit() {
        let ann = FakeAnn {
            hits: vec![
                rgy_core::traits::AnnHit {
                    id: 10,
                    score_q16: 900,
                },
                rgy_core::traits::AnnHit {
                    id: 20,
                    score_q16: 400,
                },
            ],
        };
        let arm = SegmentDense::new(&ann, vec![0.1]);
        assert_eq!(DenseRetriever::search(&arm, 1).unwrap().len(), 1);
    }

    #[test]
    fn the_dense_arm_scores_one_candidate_for_the_reranker() {
        let ann = FakeAnn {
            hits: vec![rgy_core::traits::AnnHit {
                id: 10,
                score_q16: 900,
            }],
        };
        let arm = SegmentDense::new(&ann, vec![0.1]);
        assert_eq!(arm.score_of(10), 900);
        // A candidate the index did not return has no score, and a score of
        // zero is honest about that.
        assert_eq!(arm.score_of(99), 0);
    }
}
