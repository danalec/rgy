// SPDX-License-Identifier: AGPL-3.0-only

//! Light deterministic stemming (PT-BR, ES, EN) and bilingual technical term expansion.
//!
//! Pure `#![no_std]` + `alloc` integer/slice routines with zero external crates.
//! Used strictly inside the BM25 lexical arm and query expansion so exact literal
//! identifiers remain untouched in the exact arm.

use alloc::vec::Vec;

use crate::lang::LangId;
use crate::token::{self, folded_terms};

fn is_valid_utf8_char_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || idx >= bytes.len() || (bytes[idx] & 0xC0) != 0x80
}

fn stem_strip(word: &[u8], suffix: &[u8], replacement: &[u8], min_stem: usize) -> Option<Vec<u8>> {
    if !word.ends_with(suffix) {
        return None;
    }
    let stem_len = word.len() - suffix.len();
    if stem_len < min_stem || !is_valid_utf8_char_boundary(word, stem_len) {
        return None;
    }
    let mut out = Vec::with_capacity(stem_len + replacement.len());
    out.extend_from_slice(&word[..stem_len]);
    out.extend_from_slice(replacement);
    Some(out)
}

/// RSLP-inspired suffix reduction for folded Portuguese/Spanish terms (`len >= 5`).
pub fn stem_pt(folded_word: &[u8]) -> Option<Vec<u8>> {
    if folded_word.len() < 5 || !folded_word.iter().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }

    // Irregular/latin `-ssao` -> `-m` pairs (e.g. compressao -> compr).
    if let Some(s) = stem_strip(folded_word, b"ssao", b"", 5) {
        return Some(s);
    }
    if let Some(s) = stem_strip(folded_word, b"ssoes", b"", 5) {
        return Some(s);
    }

    // Longest-first derivational/nominal suffixes that align with `-ar/-er/-ir` verbs.
    const PT_RULES: &[(&[u8], &[u8], usize)] = &[
        (b"amentos", b"", 4),
        (b"amento", b"", 4),
        (b"imentos", b"", 4),
        (b"imento", b"", 4),
        (b"acoes", b"", 4),
        (b"icoes", b"", 4),
        (b"acao", b"", 4),
        (b"icao", b"", 4),
        (b"adores", b"", 4),
        (b"adoras", b"", 4),
        (b"ador", b"", 4),
        (b"adora", b"", 4),
        (b"idades", b"", 4),
        (b"idade", b"", 4),
        (b"aveis", b"", 4),
        (b"iveis", b"", 4),
        (b"avel", b"", 4),
        (b"ivel", b"", 4),
        (b"mentos", b"", 4),
        (b"mento", b"", 4),
        (b"mente", b"", 4),
        (b"coes", b"c", 4),
        (b"cao", b"c", 4),
        (b"ando", b"", 4),
        (b"endo", b"", 4),
        (b"indo", b"", 4),
        (b"ados", b"", 4),
        (b"adas", b"", 4),
        (b"idos", b"", 4),
        (b"idas", b"", 4),
        (b"ado", b"", 4),
        (b"ada", b"", 4),
        (b"ido", b"", 4),
        (b"ida", b"", 4),
        (b"aram", b"", 4),
        (b"eram", b"", 4),
        (b"iram", b"", 4),
        (b"ias", b"", 6),
        (b"ia", b"", 6),
        (b"ar", b"", 4),
        (b"er", b"", 4),
        (b"ir", b"", 4),
        (b"oes", b"ao", 3),
        (b"aes", b"ao", 3),
        (b"eis", b"el", 3),
        (b"ais", b"al", 3),
        (b"ns", b"m", 4),
    ];

    for &(suffix, repl, min_stem) in PT_RULES {
        if let Some(stem) = stem_strip(folded_word, suffix, repl, min_stem) {
            return Some(stem);
        }
    }

    if folded_word.ends_with(b"es") && !folded_word.ends_with(b"ses") && folded_word.len() >= 6 {
        return stem_strip(folded_word, b"es", b"", 4);
    }
    if folded_word.ends_with(b"s")
        && !folded_word.ends_with(b"ss")
        && !folded_word.ends_with(b"us")
        && !folded_word.ends_with(b"is")
        && folded_word.len() >= 5
    {
        return stem_strip(folded_word, b"s", b"", 4);
    }
    None
}

/// Conservative Porter-style suffix reduction for folded English terms (`len >= 5`).
pub fn stem_en(folded_word: &[u8]) -> Option<Vec<u8>> {
    if folded_word.len() < 5 || !folded_word.iter().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }

    const EN_RULES: &[(&[u8], &[u8], usize)] = &[
        (b"ization", b"iz", 4),
        (b"ication", b"", 4),
        (b"ation", b"", 4),
        (b"ition", b"", 4),
        (b"ments", b"", 4),
        (b"ment", b"", 4),
        (b"ness", b"", 4),
        (b"ings", b"", 4),
        (b"ing", b"", 4),
        (b"ied", b"y", 3),
        (b"ies", b"y", 3),
        (b"ers", b"", 4),
        (b"ed", b"", 4),
        (b"er", b"", 4),
    ];

    for &(suffix, repl, min_stem) in EN_RULES {
        if let Some(stem) = stem_strip(folded_word, suffix, repl, min_stem) {
            return Some(stem);
        }
    }

    if folded_word.ends_with(b"es") && folded_word.len() >= 6 {
        return stem_strip(folded_word, b"es", b"", 4);
    }
    if folded_word.ends_with(b"s")
        && !folded_word.ends_with(b"ss")
        && !folded_word.ends_with(b"us")
        && !folded_word.ends_with(b"is")
        && folded_word.len() >= 5
    {
        return stem_strip(folded_word, b"s", b"", 4);
    }
    None
}

/// Language-aware stemmer dispatching to Portuguese/Spanish or English.
pub fn stem_term(folded_word: &[u8], lang: LangId) -> Option<Vec<u8>> {
    match lang {
        LangId::Pt | LangId::Es => stem_pt(folded_word),
        LangId::En => stem_en(folded_word),
        LangId::Unknown => stem_pt(folded_word).or_else(|| stem_en(folded_word)),
        _ => None,
    }
}

/// Static bidirectional PT-BR <-> EN technical term expansion table (folded ASCII forms).
pub fn bilingual_expansions(folded_word: &[u8]) -> &'static [&'static [u8]] {
    match folded_word {
        b"autenticacao" => &[b"authentication", b"auth"],
        b"authentication" | b"auth" => &[b"autenticacao"],
        b"criptografia" | b"cifragem" => &[b"encryption", b"crypto"],
        b"encryption" | b"crypto" => &[b"criptografia"],
        b"banco" => &[b"database"],
        b"database" => &[b"banco"],
        b"replicacao" | b"replicar" => &[b"replication"],
        b"replication" => &[b"replicacao"],
        b"indice" | b"indices" => &[b"index"],
        b"index" => &[b"indice"],
        b"busca" | b"pesquisa" => &[b"search", b"retrieval"],
        b"search" | b"retrieval" => &[b"busca"],
        b"memoria" => &[b"memory"],
        b"memory" => &[b"memoria"],
        b"latencia" => &[b"latency"],
        b"latency" => &[b"latencia"],
        b"falha" | b"erro" => &[b"failover", b"error", b"failure"],
        b"failover" | b"error" | b"failure" => &[b"falha", b"erro"],
        b"rede" => &[b"network"],
        b"network" => &[b"rede"],
        b"disco" => &[b"disk"],
        b"disk" => &[b"disco"],
        b"arquivo" => &[b"file"],
        b"file" => &[b"arquivo"],
        b"senha" => &[b"password"],
        b"password" => &[b"senha"],
        b"chave" => &[b"key"],
        b"key" => &[b"chave"],
        b"consulta" => &[b"query"],
        b"query" => &[b"consulta"],
        b"permissao" => &[b"permission"],
        b"permission" => &[b"permissao"],
        b"servidor" => &[b"server"],
        b"server" => &[b"servidor"],
        b"quantizacao" => &[b"quantization"],
        b"quantization" => &[b"quantizacao"],
        b"compressao" => &[b"compression"],
        b"compression" => &[b"compressao"],
        b"tokenizacao" => &[b"tokenization"],
        b"tokenization" => &[b"tokenizacao"],
        b"fragmentacao" => &[b"chunking"],
        b"chunking" => &[b"fragmentacao"],
        b"sincronizacao" => &[b"sync", b"synchronization"],
        b"sync" | b"synchronization" => &[b"sincronizacao"],
        b"armazenamento" => &[b"storage"],
        b"storage" => &[b"armazenamento"],
        b"seguranca" => &[b"security"],
        b"security" => &[b"seguranca"],
        b"desempenho" => &[b"performance"],
        b"performance" => &[b"desempenho"],
        b"transacao" | b"transacoes" => &[b"transaction"],
        b"transaction" => &[b"transacao"],
        b"compilacao" => &[b"compilation", b"build"],
        b"compilation" | b"build" => &[b"compilacao"],
        b"documento" => &[b"document"],
        b"document" => &[b"documento"],
        b"idioma" => &[b"language"],
        b"language" => &[b"idioma"],
        b"pasta" | b"diretorio" => &[b"directory", b"folder"],
        b"directory" | b"folder" => &[b"pasta", b"diretorio"],
        _ => &[],
    }
}

fn push_prefixed_stem(out: &mut Vec<Vec<u8>>, stem: &[u8]) {
    let mut prefixed = Vec::with_capacity(1 + stem.len());
    prefixed.push(b'~');
    prefixed.extend_from_slice(stem);
    out.push(prefixed);
}

fn push_unique(out: &mut Vec<Vec<u8>>, term: Vec<u8>) {
    if !out.iter().any(|existing| existing == &term) {
        out.push(term);
    }
}

/// Produce folded document terms plus prefixed morphological stems (`~<stem>`).
pub fn lexical_terms_with_stems(input: &[u8], lang: LangId) -> Vec<Vec<u8>> {
    let base = folded_terms(input);
    let mut out = Vec::with_capacity(base.len() * 2);
    for term in base {
        let stem = stem_term(&term, lang);
        out.push(term);
        if let Some(s) = stem {
            push_prefixed_stem(&mut out, &s);
        }
    }
    out
}

/// Expand query terms with morphological stems (`~<stem>`) and optional bilingual
/// technical synonyms (both folded and stemmed forms), deduplicated deterministically.
pub fn expand_query_terms(query: &[u8], lang: LangId, bilingual: bool) -> Vec<Vec<u8>> {
    let base = folded_terms(query);
    let mut out = Vec::with_capacity(base.len() * 3);
    for term in base {
        let stem_opt = stem_term(&term, lang);
        if bilingual {
            for &syn in bilingual_expansions(&term) {
                let syn_vec = token::fold_bytes(syn);
                let syn_stem = stem_term(&syn_vec, LangId::Unknown);
                push_unique(&mut out, syn_vec);
                if let Some(ss) = syn_stem {
                    let mut p = Vec::with_capacity(1 + ss.len());
                    p.push(b'~');
                    p.extend_from_slice(&ss);
                    push_unique(&mut out, p);
                }
            }
            if let Some(ref s) = stem_opt {
                for &syn in bilingual_expansions(s) {
                    let syn_vec = token::fold_bytes(syn);
                    let syn_stem = stem_term(&syn_vec, LangId::Unknown);
                    push_unique(&mut out, syn_vec);
                    if let Some(ss) = syn_stem {
                        let mut p = Vec::with_capacity(1 + ss.len());
                        p.push(b'~');
                        p.extend_from_slice(&ss);
                        push_unique(&mut out, p);
                    }
                }
            }
        }
        push_unique(&mut out, term);
        if let Some(s) = stem_opt {
            let mut p = Vec::with_capacity(1 + s.len());
            p.push(b'~');
            p.extend_from_slice(&s);
            push_unique(&mut out, p);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bm25::Bm25;
    use crate::lexical::{LexicalBuilder, LexicalDoc, Posting};
    use alloc::collections::BTreeMap;

    const FIELD_BODY: u8 = 1 << 3;

    #[test]
    fn pt_br_morphological_families_collapse_to_shared_stem() {
        assert_eq!(stem_pt(b"replicacao").as_deref(), Some(&b"replic"[..]));
        assert_eq!(stem_pt(b"replicando").as_deref(), Some(&b"replic"[..]));
        assert_eq!(stem_pt(b"replicar").as_deref(), Some(&b"replic"[..]));
        assert_eq!(stem_pt(b"replicado").as_deref(), Some(&b"replic"[..]));

        assert_eq!(stem_pt(b"autenticacao").as_deref(), Some(&b"autentic"[..]));
        assert_eq!(stem_pt(b"autenticar").as_deref(), Some(&b"autentic"[..]));
        assert_eq!(stem_pt(b"autenticado").as_deref(), Some(&b"autentic"[..]));
        assert_eq!(stem_pt(b"autenticando").as_deref(), Some(&b"autentic"[..]));

        assert_eq!(
            stem_pt(b"criptografia").as_deref(),
            Some(&b"criptograf"[..])
        );
        assert_eq!(
            stem_pt(b"criptografar").as_deref(),
            Some(&b"criptograf"[..])
        );
        assert_eq!(
            stem_pt(b"criptografado").as_deref(),
            Some(&b"criptograf"[..])
        );

        assert_eq!(stem_pt(b"quantizacao").as_deref(), Some(&b"quantiz"[..]));
        assert_eq!(stem_pt(b"quantizar").as_deref(), Some(&b"quantiz"[..]));
        assert_eq!(stem_pt(b"quantizado").as_deref(), Some(&b"quantiz"[..]));

        assert_eq!(stem_pt(b"indexacao").as_deref(), Some(&b"index"[..]));
        assert_eq!(stem_pt(b"indexar").as_deref(), Some(&b"index"[..]));
        assert_eq!(stem_pt(b"indexado").as_deref(), Some(&b"index"[..]));
        assert_eq!(stem_pt(b"indexando").as_deref(), Some(&b"index"[..]));

        assert_eq!(stem_pt(b"configuracao").as_deref(), Some(&b"configur"[..]));
        assert_eq!(stem_pt(b"configurar").as_deref(), Some(&b"configur"[..]));
        assert_eq!(stem_pt(b"configurado").as_deref(), Some(&b"configur"[..]));

        assert_eq!(stem_pt(b"armazenamento").as_deref(), Some(&b"armazen"[..]));
        assert_eq!(stem_pt(b"armazenar").as_deref(), Some(&b"armazen"[..]));
        assert_eq!(stem_pt(b"armazenado").as_deref(), Some(&b"armazen"[..]));

        assert_eq!(stem_pt(b"compressao"), stem_pt(b"compressoes"));
        assert_eq!(stem_pt(b"compressao").as_deref(), Some(&b"compre"[..]));
    }

    #[test]
    fn stemmed_and_bilingual_bm25_recovers_pt_morphs_and_en_technical_docs() {
        let docs: &[(&str, LangId)] = &[
            (
                "Sistema distribuido com replicacao de transacoes em log",
                LangId::Pt,
            ),
            (
                "Disk encryption and user authentication before saving segments",
                LangId::En,
            ),
            (
                "Receita caseira de bolo de chocolate com brigadeiro",
                LangId::Pt,
            ),
        ];

        // Baseline: raw folded terms miss both "replicando"->replicacao and PT->EN.
        let mut base_builder = LexicalBuilder::new(Bm25::DEFAULT);
        for (idx, (doc, _)) in docs.iter().enumerate() {
            let terms = folded_terms(doc.as_bytes());
            let slot = base_builder.push_doc(LexicalDoc {
                doc_id: idx as u64,
                chunk_id: idx as u64,
                file_id: idx as u64,
                token_count: terms.len() as u32,
                total_len: terms.len() as u32,
            });
            let mut counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
            for t in terms {
                *counts.entry(t).or_insert(0) += 1;
            }
            for (t, tf) in counts {
                base_builder.push_posting(
                    &t,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: FIELD_BODY,
                    },
                );
            }
        }
        let base_bytes = base_builder.finish();
        let base_seg = crate::lexical::LexicalSegment::new(&base_bytes).unwrap();
        let q1_base = folded_terms(b"replicando");
        let q1_refs: Vec<&[u8]> = q1_base.iter().map(Vec::as_slice).collect();
        assert!(base_seg.search(&q1_refs, &[256; 8]).is_empty());

        // Upgraded: stems + bilingual query expansion hit both doc 0 and doc 1.
        let mut up_builder = LexicalBuilder::new(Bm25::DEFAULT);
        for (idx, (doc, lang)) in docs.iter().enumerate() {
            let terms = lexical_terms_with_stems(doc.as_bytes(), *lang);
            let slot = up_builder.push_doc(LexicalDoc {
                doc_id: idx as u64,
                chunk_id: idx as u64,
                file_id: idx as u64,
                token_count: terms.len() as u32,
                total_len: terms.len() as u32,
            });
            let mut counts: BTreeMap<Vec<u8>, u32> = BTreeMap::new();
            for t in terms {
                *counts.entry(t).or_insert(0) += 1;
            }
            for (t, tf) in counts {
                up_builder.push_posting(
                    &t,
                    Posting {
                        doc_id: slot,
                        tf,
                        field_mask: FIELD_BODY,
                    },
                );
            }
        }
        let up_bytes = up_builder.finish();
        let up_seg = crate::lexical::LexicalSegment::new(&up_bytes).unwrap();

        let q1_up = expand_query_terms(b"replicando", LangId::Pt, true);
        let q1_up_refs: Vec<&[u8]> = q1_up.iter().map(Vec::as_slice).collect();
        let h1 = up_seg.search(&q1_up_refs, &[256; 8]);
        assert_eq!(h1[0].doc_id, 0);

        let q2_up = expand_query_terms("autenticação e criptografia".as_bytes(), LangId::Pt, true);
        let q2_up_refs: Vec<&[u8]> = q2_up.iter().map(Vec::as_slice).collect();
        let h2 = up_seg.search(&q2_up_refs, &[256; 8]);
        assert_eq!(h2[0].doc_id, 1);
    }
}
