// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic query classification and retrieval planning.
//!
//! The planner is a **pure function**: `plan(query, index_state, forced_mode)`
//! reads bytes and three integers, calls no clock, opens no file, and iterates
//! no hash map. The same query and the same index state therefore produce a
//! byte-identical `Plan`, which is what makes `--explain` auditable and
//! `--json` snapshot-testable.
//!
//! A learned query classifier is deliberately *not* used in the default path:
//! it is non-deterministic across model versions, costs latency, and cannot be
//! diffed. If one is ever added it must sit behind this same `Planner` trait
//! and beat the deterministic baseline in the evaluation suite first.

use alloc::vec::Vec;

use crate::token;

// Signal bits, recorded for `--explain` even when a higher-priority rule won.
pub const SIG_REGEX: u8 = 1 << 0;
pub const SIG_UUID: u8 = 1 << 1;
pub const SIG_HEX: u8 = 1 << 2;
pub const SIG_ERROR: u8 = 1 << 3;
pub const SIG_CVE: u8 = 1 << 4;
pub const SIG_PATH: u8 = 1 << 5;
pub const SIG_IDENT: u8 = 1 << 6;
pub const SIG_QUESTION: u8 = 1 << 7;

/// The first matching class wins; the ladder is fixed and published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryClass {
    Regex,
    Uuid,
    Cve,
    ErrorCode,
    Hex,
    Path,
    Identifier,
    NaturalLanguage,
    Keyword,
}

/// What the classifier saw. `signals` is a bitset of `SIG_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    pub class: QueryClass,
    pub signals: u8,
    pub token_count: usize,
    pub stopword_ratio_permille: u16,
}

/// The four retrieval modes exposed as explicit flags and chosen by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetrievalMode {
    Exact,
    Lexical,
    Semantic,
    Hybrid,
}

/// The index state the planner is allowed to know about. Everything here is
/// recomputed from the generation manifest at query time — never trusted from
/// a cached counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexState {
    /// Semantic coverage in per-mille (1000 = fully embedded).
    pub coverage_permille: u16,
    /// Chunks still waiting in the embedding queue.
    pub pending_chunks: u32,
    /// Whether the lexical index is fresh and complete.
    pub lexical_ready: bool,
}

impl IndexState {
    pub const EMPTY: Self = Self {
        coverage_permille: 0,
        pending_chunks: 0,
        lexical_ready: false,
    };
    pub const FRESH: Self = Self {
        coverage_permille: 1000,
        pending_chunks: 0,
        lexical_ready: true,
    };

    /// The hard rule: a semantic arm is allowed only for a fresh index.
    pub fn semantic_ready(self) -> bool {
        self.lexical_ready && self.coverage_permille >= 950 && self.pending_chunks == 0
    }
}

/// A fully resolved retrieval plan. `Eq` because every weight is Q0.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub class: QueryClass,
    pub mode: RetrievalMode,
    /// The exact arm's candidate cap. Zero means the arm does not run.
    ///
    /// The arm is the name blob plus an exact byte match: a literal, an
    /// identifier, a UUID, an error code. It is a *separate* cap from the
    /// lexical arm because it is a different machine, and a plan that ran
    /// the BM25 arm for an exact-looking query would dilute the answer the
    /// user asked for.
    pub exact_cap: u16,
    /// The BM25 arm's candidate cap. Zero means the arm does not run.
    pub bm25_k: u16,
    /// The dense arm's candidate cap. Zero means the arm does not run.
    pub dense_k: u16,
    /// RRF constant.
    pub rrf_k: u16,
    /// Rerank candidate cap; zero means tier 1 (no rerank).
    pub rerank_top: u16,
    /// How many chunks of one file may be returned.
    pub per_file_cap: u8,
    /// `[lexical, semantic, exact]` weights in Q0.8 (256 = 1.0).
    pub weights_q8: [u16; 3],
    pub signals: u8,
    pub degraded: bool,
    pub reason: &'static str,
}

fn split_tokens(q: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut s = 0usize;
    while s < q.len() {
        if q[s].is_ascii_whitespace() {
            s += 1;
            continue;
        }
        let mut e = s + 1;
        while e < q.len() && !q[e].is_ascii_whitespace() {
            e += 1;
        }
        out.push(&q[s..e]);
        s = e;
    }
    out
}

fn has_regex_meta(q: &[u8]) -> bool {
    q.iter().any(|b| {
        matches!(
            *b,
            b'|' | b'*'
                | b'?'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'^'
                | b'$'
                | b'\\'
                | b'+'
        )
    })
}

fn has_hex_token(tokens: &[&[u8]]) -> bool {
    tokens.iter().any(|t| {
        if t.len() >= 3 && t[0] == b'0' && (t[1] == b'x' || t[1] == b'X') {
            return t[2..].iter().all(u8::is_ascii_hexdigit);
        }
        t.len() >= 16 && t.iter().all(u8::is_ascii_hexdigit)
    })
}

/// Case-insensitive substring search that preserves punctuation. `fold_bytes`
/// is deliberately NOT used here: it drops `-`, and `CVE-2024-` would become
/// `cve2024`.
fn find_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    (0..=haystack.len() - needle.len()).any(|at| {
        haystack[at..at + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

fn has_cve(q: &[u8]) -> bool {
    for prefix in [&b"cve-"[..], &b"ghsa-"[..], &b"msrc-"[..]] {
        let mut at = 0usize;
        while at + prefix.len() <= q.len() {
            if find_ci(&q[at..at + prefix.len()], prefix) {
                let rest = &q[at + prefix.len()..];
                if rest.len() >= 4 && rest[..4].iter().all(u8::is_ascii_digit) {
                    return true;
                }
            }
            at += 1;
        }
    }
    false
}

fn has_error_word(q: &[u8]) -> bool {
    [
        &b"error"[..],
        &b"err"[..],
        &b"status"[..],
        &b"failed"[..],
        &b"erro"[..],
        &b"falha"[..],
        &b"falhou"[..],
        &b"fehler"[..],
        &b"erreur"[..],
    ]
    .iter()
    .any(|needle| find_ci(q, needle))
}

fn looks_like_path(tokens: &[&[u8]]) -> bool {
    tokens.iter().any(|t| {
        let sep = t.contains(&b'/') || t.contains(&b'\\');
        if !sep {
            return false;
        }
        if t[0] == b'/' || t[0] == b'~' {
            return true;
        }
        // An extension: a dot followed by 1..=8 alphanumerics at the end.
        match t.iter().rposition(|&b| b == b'.') {
            Some(dot) => {
                let ext = &t[dot + 1..];
                !ext.is_empty() && ext.len() <= 8 && ext.iter().all(u8::is_ascii_alphanumeric)
            }
            None => false,
        }
    })
}

fn looks_like_identifier(tokens: &[&[u8]]) -> bool {
    if tokens.len() != 1 {
        return false;
    }
    let t = tokens[0];
    if t.is_empty() || t.len() > 128 {
        return false;
    }
    let style = t.contains(&b'_')
        || t.contains(&b'-')
        || t.contains(&b'.')
        || t.windows(2).any(|w| w == &b"::"[..])
        || t.windows(2)
            .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase());
    style
        && t.iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'-' | b'.' | b':'))
}

fn question_word(t: &[u8]) -> bool {
    const WORDS: &[&str] = &[
        // English
        "why",
        "how",
        "what",
        "when",
        "where",
        "who",
        "did",
        "does",
        "is",
        "are",
        "can",
        "could",
        "should",
        "would",
        // Portuguese & Spanish
        "como",
        "onde",
        "quando",
        "porque",
        "por que",
        "qual",
        "quais",
        "quem",
        "quanto",
        "quantos",
        "posso",
        "pode",
        "devo",
        "donde",
        "como",
        "cuando",
        "quien",
        // French, German, Italian
        "comment",
        "pourquoi",
        "quand",
        "quel",
        "quelle",
        "warum",
        "wie",
        "wann",
        "wo",
        "wer",
        "was",
        "come",
        "dove",
        "perche",
        // Russian, Arabic, Indonesian, Turkish
        "почему",
        "как",
        "где",
        "когда",
        "что",
        "كيف",
        "لماذا",
        "اين",
        "متى",
        "هل",
        "bagaimana",
        "mengapa",
        "nasil",
        "neden",
        "nerede",
    ];
    // Trailing punctuation is folded away before comparison.
    let folded = token::fold_bytes(t);
    let Ok(s) = core::str::from_utf8(&folded) else {
        return false;
    };
    WORDS.contains(&s)
}

fn has_multilingual_question_mark(q: &[u8]) -> bool {
    if q.last() == Some(&b'?') {
        return true;
    }
    if let Ok(s) = core::str::from_utf8(q) {
        return s.ends_with('？')
            || s.ends_with('؟')
            || s.starts_with('¿')
            || s.contains('？')
            || s.contains('؟');
    }
    false
}

/// Classify a raw query. Fixed priority ladder; the first match wins.
pub fn classify(q: &[u8]) -> Features {
    let tokens = split_tokens(q);
    let mut signals = 0u8;

    // A trailing '?' on a multi-word query (or Spanish leading '¿' when paired
    // with '?') is natural-language punctuation, not a regex quantifier.
    let regex_q: &[u8] = if q.last() == Some(&b'?') && q.iter().any(u8::is_ascii_whitespace) {
        &q[..q.len() - 1]
    } else {
        q
    };
    if has_regex_meta(regex_q) {
        signals |= SIG_REGEX;
    }
    let uuid = token::tokenize(q);
    if uuid.len() == 1 && uuid[0].kind == token::TokenKind::Uuid {
        signals |= SIG_UUID;
    }
    let hex = has_hex_token(&tokens);
    if hex {
        signals |= SIG_HEX;
    }
    let error = hex && has_error_word(q);
    if error {
        signals |= SIG_ERROR;
    }
    let cve = has_cve(q);
    if cve {
        signals |= SIG_CVE;
    }
    let path = looks_like_path(&tokens);
    if path {
        signals |= SIG_PATH;
    }
    let ident = looks_like_identifier(&tokens);
    if ident {
        signals |= SIG_IDENT;
    }
    let trailing_q = has_multilingual_question_mark(q);
    let question = trailing_q || tokens.iter().any(|t| question_word(t));
    if question {
        signals |= SIG_QUESTION;
    }

    let stopwords = tokens.iter().filter(|t| token::is_any_stopword(t)).count();
    let ratio = if tokens.is_empty() {
        0
    } else {
        (stopwords * 1000 / tokens.len()) as u16
    };
    let effective_tokens = if tokens.len() <= 2 {
        tokens.len().max(token::count_tokens(q))
    } else {
        tokens.len()
    };
    let natural = tokens.len() >= 7
        || question
        || (tokens.len() >= 4 && ratio >= 150)
        || (tokens.len() <= 2 && !ident && !path && effective_tokens >= 7);

    // Priority: exact-looking selectors must never be diluted by a vector arm.
    let class = if signals & SIG_REGEX != 0 {
        QueryClass::Regex
    } else if signals & SIG_UUID != 0 {
        QueryClass::Uuid
    } else if cve {
        QueryClass::Cve
    } else if error {
        QueryClass::ErrorCode
    } else if hex {
        QueryClass::Hex
    } else if path {
        QueryClass::Path
    } else if ident {
        QueryClass::Identifier
    } else if natural {
        QueryClass::NaturalLanguage
    } else {
        QueryClass::Keyword
    };

    Features {
        class,
        signals,
        token_count: tokens.len(),
        stopword_ratio_permille: ratio,
    }
}

fn uses_semantic(mode: RetrievalMode) -> bool {
    matches!(mode, RetrievalMode::Semantic | RetrievalMode::Hybrid)
}

/// Resolve a plan. `forced` is an explicit `--exact/--lexical/--semantic/
/// --hybrid` flag; it wins over the classifier but **never** over coverage.
pub fn plan(q: &[u8], state: IndexState, forced: Option<RetrievalMode>) -> Plan {
    let f = classify(q);
    let mut mode = match f.class {
        QueryClass::Regex
        | QueryClass::Uuid
        | QueryClass::Cve
        | QueryClass::ErrorCode
        | QueryClass::Hex
        | QueryClass::Path
        | QueryClass::Identifier => RetrievalMode::Exact,
        QueryClass::NaturalLanguage | QueryClass::Keyword => RetrievalMode::Hybrid,
    };
    let mut reason = "auto:class";
    if let Some(m) = forced {
        mode = m;
        reason = "explicit-flag";
    }
    let mut degraded = false;
    if uses_semantic(mode) && !state.semantic_ready() {
        // Monotone downgrade: decreasing coverage never adds a semantic arm.
        mode = RetrievalMode::Lexical;
        reason = "semantic-unavailable";
        degraded = true;
    }

    // Each arm gets its own cap, because each arm is a different machine.
    // An exact-looking query runs the exact arm alone: the BM25 arm would
    // dilute the answer the user asked for.
    let (exact_cap, bm25_k, dense_k, rerank_top, weights) = match mode {
        RetrievalMode::Exact => (256, 0, 0, 0, [0, 0, 256]),
        RetrievalMode::Lexical => (0, 100, 0, 0, [256, 0, 0]),
        RetrievalMode::Semantic => (0, 0, 100, 20, [0, 256, 0]),
        RetrievalMode::Hybrid => (256, 100, 100, 20, [102, 154, 64]),
    };

    Plan {
        class: f.class,
        mode,
        exact_cap,
        bm25_k,
        dense_k,
        rrf_k: 60,
        rerank_top,
        per_file_cap: 3,
        weights_q8: weights,
        signals: f.signals,
        degraded,
        reason,
    }
}

/// Choose dynamic `[lexical, semantic, exact]` weights (Q0.8) and rerank budget
/// from the query's structural features and active corpus majority language.
pub fn adaptive_hybrid_weights(
    features: Features,
    query: &[u8],
    corpus_primary: crate::lang::LangId,
) -> ([u16; 3], u16) {
    let q_lang = crate::lang::detect(query).lang;
    let cross_lingual =
        q_lang.is_natural() && corpus_primary.is_natural() && q_lang != corpus_primary;
    let code_leaning = matches!(
        features.class,
        QueryClass::Identifier
            | QueryClass::ErrorCode
            | QueryClass::Hex
            | QueryClass::Path
            | QueryClass::Cve
            | QueryClass::Uuid
    ) || (features.signals & (SIG_IDENT | SIG_HEX | SIG_ERROR | SIG_PATH) != 0);

    if code_leaning {
        ([160, 96, 128], 15)
    } else if features.class == QueryClass::NaturalLanguage
        || (features.signals & SIG_QUESTION != 0)
        || cross_lingual
    {
        ([76, 180, 48], 30)
    } else {
        ([112, 144, 64], 20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_four_queries_from_the_brief_classify_as_intended() {
        assert_eq!(classify(b"error 0x80070005").class, QueryClass::ErrorCode);
        assert_eq!(classify(b"TODO|FIXME").class, QueryClass::Regex);
        assert_eq!(classify(b"idmap_ad").class, QueryClass::Identifier);
        assert_eq!(
            classify(b"why did the Samba share stop mounting?").class,
            QueryClass::NaturalLanguage
        );
    }

    #[test]
    fn exact_looking_queries_never_get_a_dense_arm() {
        let state = IndexState::FRESH;
        for q in [
            &b"idmap_ad"[..],
            &b"error 0x80070005"[..],
            &b"CVE-2024-1234"[..],
        ] {
            let p = plan(q, state, None);
            assert_eq!(
                p.mode,
                RetrievalMode::Exact,
                "{}",
                core::str::from_utf8(q).unwrap()
            );
            assert_eq!(p.dense_k, 0);
            assert_eq!(p.bm25_k, 0);
            assert!(p.exact_cap > 0);
        }
    }

    #[test]
    fn a_natural_language_query_activates_both_arms() {
        let p = plan(
            b"why did the Samba share stop mounting?",
            IndexState::FRESH,
            None,
        );
        assert_eq!(p.mode, RetrievalMode::Hybrid);
        assert_eq!(p.bm25_k, 100);
        assert_eq!(p.dense_k, 100);
        assert_eq!(p.rrf_k, 60);
        assert_eq!(p.rerank_top, 20);
    }

    #[test]
    fn an_explicit_flag_overrides_the_classifier() {
        let p = plan(
            b"idmap_ad",
            IndexState::FRESH,
            Some(RetrievalMode::Semantic),
        );
        assert_eq!(p.mode, RetrievalMode::Semantic);
        assert_eq!(p.reason, "explicit-flag");
        assert_eq!(p.bm25_k, 0);
    }

    #[test]
    fn coverage_downgrades_are_monotone_and_never_silent() {
        let q = b"Samba permission error idmap";
        let fresh = plan(q, IndexState::FRESH, None);
        assert_eq!(fresh.mode, RetrievalMode::Hybrid);

        let stale = IndexState {
            coverage_permille: 984,
            pending_chunks: 137,
            lexical_ready: true,
        };
        let downgraded = plan(q, stale, None);
        assert_eq!(downgraded.mode, RetrievalMode::Lexical);
        assert_eq!(downgraded.dense_k, 0);
        assert!(downgraded.degraded);
        assert_eq!(downgraded.reason, "semantic-unavailable");

        // Even an explicit --semantic cannot override coverage.
        let forced = plan(q, stale, Some(RetrievalMode::Semantic));
        assert_eq!(forced.mode, RetrievalMode::Lexical);
        assert!(forced.degraded);
    }

    #[test]
    fn an_empty_index_has_no_semantic_arm() {
        let p = plan(b"config TLS nginx", IndexState::EMPTY, None);
        assert_eq!(p.mode, RetrievalMode::Lexical);
        assert!(p.degraded);
    }

    #[test]
    fn plans_are_byte_stable_for_the_same_input() {
        let q = b"nginx TLS handshake configuration";
        let a = plan(q, IndexState::FRESH, None);
        let b = plan(q, IndexState::FRESH, None);
        assert_eq!(a, b);
        // A different index state is the only thing allowed to change a plan.
        assert_ne!(a, plan(q, IndexState::EMPTY, None));
    }

    #[test]
    fn signals_are_recorded_even_when_a_higher_rule_wins() {
        let f = classify(b"error 0x80070005");
        assert_ne!(f.signals & SIG_HEX, 0);
        assert_ne!(f.signals & SIG_ERROR, 0);
    }

    #[test]
    fn multilingual_questions_and_spaceless_queries_classify_as_natural_language() {
        assert_eq!(
            classify("onde fica a fatura de energia".as_bytes()).class,
            QueryClass::NaturalLanguage
        );
        assert_eq!(
            classify("¿cómo configurar el servidor".as_bytes()).class,
            QueryClass::NaturalLanguage
        );
        assert_eq!(
            classify("为什么服务器无法挂载共享文件夹？".as_bytes()).class,
            QueryClass::NaturalLanguage
        );
        assert_eq!(
            classify("لماذا لا يعمل الخادم؟".as_bytes()).class,
            QueryClass::NaturalLanguage
        );
        assert_eq!(
            classify("falha 0x80070005".as_bytes()).class,
            QueryClass::ErrorCode
        );
    }

    #[test]
    fn adaptive_weights_shift_between_code_nl_and_cross_lingual() {
        let code_f = classify(b"0x80070005 idmap_ad");
        let (code_w, code_rr) =
            adaptive_hybrid_weights(code_f, b"0x80070005 idmap_ad", crate::lang::LangId::En);
        assert!(code_w[0] > code_w[1]);
        assert_eq!(code_rr, 15);

        let nl_f = classify("como configurar criptografia em disco?".as_bytes());
        let (nl_w, nl_rr) = adaptive_hybrid_weights(
            nl_f,
            "como configurar criptografia em disco?".as_bytes(),
            crate::lang::LangId::Pt,
        );
        assert!(nl_w[1] > nl_w[0]);
        assert_eq!(nl_rr, 30);

        let cross_f = classify("autenticação de usuários".as_bytes());
        let (cross_w, cross_rr) = adaptive_hybrid_weights(
            cross_f,
            "autenticação de usuários".as_bytes(),
            crate::lang::LangId::En,
        );
        assert!(cross_w[1] > cross_w[0]);
        assert_eq!(cross_rr, 30);
    }
}
