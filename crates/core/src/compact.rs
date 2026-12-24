// SPDX-License-Identifier: AGPL-3.0-only

//! Pre-embedding text compaction & language-aware stopword pruning (`#![no_std]` + `alloc`).
//!
//! Reduces redundant whitespace, markdown boilerplate, and low-information function
//! words before feeding text into fixed-window dense encoders or tokenizers.

use alloc::vec::Vec;

use crate::lang::LangId;
use crate::token::{fold_bytes, is_any_stopword, is_stopword_in};

/// How aggressively input text is compacted before embedding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompactMode {
    /// Keep input bytes verbatim.
    #[default]
    None,
    /// Normalize whitespace/newlines, strip markdown fences/headings/rules, collapse repeated punctuation.
    Light,
    /// Apply `Light`, then prune language-aware stopwords and consecutive duplicate tokens.
    StopwordPruned,
}

/// Before/after byte and token measurements for a compaction pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompactionStats {
    pub raw_bytes: usize,
    pub compact_bytes: usize,
    pub raw_tokens: usize,
    pub compact_tokens: usize,
}

impl CompactionStats {
    /// Permille byte reduction `(raw - compact) * 1000 / raw`.
    pub fn byte_reduction_permille(&self) -> u32 {
        if self.raw_bytes == 0 || self.compact_bytes >= self.raw_bytes {
            return 0;
        }
        (((self.raw_bytes - self.compact_bytes) as u64) * 1000 / self.raw_bytes as u64) as u32
    }
}

/// Compact text according to `mode`, using `lang` for stopword decisions.
pub fn compact_for_embedding(text: &[u8], lang: LangId, mode: CompactMode) -> Vec<u8> {
    if mode == CompactMode::None || text.is_empty() {
        return text.to_vec();
    }

    let light = light_pass(text);
    if mode == CompactMode::Light {
        return light;
    }

    stopword_pass(&light, lang)
}

/// Compact `text` and return both compacted bytes and measurement stats.
pub fn compact_with_stats(
    text: &[u8],
    lang: LangId,
    mode: CompactMode,
) -> (Vec<u8>, CompactionStats) {
    let raw_tokens = count_surface_tokens(text);
    let out = compact_for_embedding(text, lang, mode);
    let compact_tokens = count_surface_tokens(&out);
    let stats = CompactionStats {
        raw_bytes: text.len(),
        compact_bytes: out.len(),
        raw_tokens,
        compact_tokens,
    };
    (out, stats)
}

fn is_markdown_rule_or_fence(token: &str) -> bool {
    if token.len() >= 2
        && token
            .bytes()
            .all(|b| matches!(b, b'#' | b'*' | b'-' | b'=' | b'_' | b'`'))
    {
        return true;
    }
    token.starts_with("```") || token.starts_with("~~~")
}

fn light_pass(input: &[u8]) -> Vec<u8> {
    let Ok(s) = core::str::from_utf8(input) else {
        return collapse_ascii_ws(input);
    };
    let mut out = Vec::with_capacity(input.len());
    let mut pending_space = false;

    for raw_line in s.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_markdown_rule_or_fence(trimmed) {
            continue;
        }
        // Strip leading markdown heading markers (`### `) or list bullets (`- `, `* `)
        let cleaned = strip_leading_md_prefix(trimmed);
        for word in cleaned.split_whitespace() {
            if is_markdown_rule_or_fence(word) {
                continue;
            }
            if pending_space && !out.is_empty() {
                out.push(b' ');
            }
            push_collapsed_punct(&mut out, word);
            pending_space = true;
        }
    }
    out
}

fn strip_leading_md_prefix(line: &str) -> &str {
    let without_hashes = line.trim_start_matches('#').trim_start();
    if let Some(rest) = without_hashes.strip_prefix("- ") {
        return rest.trim_start();
    }
    if let Some(rest) = without_hashes.strip_prefix("* ") {
        return rest.trim_start();
    }
    without_hashes
}

fn push_collapsed_punct(out: &mut Vec<u8>, word: &str) {
    let mut prev_punct: Option<char> = None;
    let mut buf = [0u8; 4];
    for ch in word.chars() {
        if matches!(ch, '!' | '?' | '.' | '-' | '_' | '=') {
            if prev_punct == Some(ch) {
                continue;
            }
            prev_punct = Some(ch);
        } else {
            prev_punct = None;
        }
        let encoded = ch.encode_utf8(&mut buf);
        out.extend_from_slice(encoded.as_bytes());
    }
}

fn collapse_ascii_ws(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut in_ws = true;
    for &b in input {
        if b.is_ascii_whitespace() {
            if !in_ws {
                out.push(b' ');
                in_ws = true;
            }
        } else {
            out.push(b);
            in_ws = false;
        }
    }
    if out.last() == Some(&b' ') {
        out.pop();
    }
    out
}

fn stopword_pass(light: &[u8], lang: LangId) -> Vec<u8> {
    let Ok(s) = core::str::from_utf8(light) else {
        return light.to_vec();
    };
    let mut out = Vec::with_capacity(light.len());
    let mut prev_folded: Option<Vec<u8>> = None;

    for word in s.split_whitespace() {
        let stripped = word.trim_matches(|c: char| !c.is_alphanumeric());
        // Preserve spaceless CJK/Kana/Thai/Brahmic tokens, numbers, and long technical tokens intact.
        let has_spaceless = word.chars().any(is_spaceless);
        if !has_spaceless && !stripped.is_empty() {
            let folded = fold_bytes(stripped.as_bytes());
            let stop = if matches!(lang, LangId::Unknown | LangId::Code) {
                is_any_stopword(&folded)
            } else {
                is_stopword_in(&folded, lang)
            };
            if stop {
                continue;
            }
            if prev_folded.as_deref() == Some(folded.as_slice()) {
                continue;
            }
            prev_folded = Some(folded);
        } else {
            prev_folded = None;
        }
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend_from_slice(word.as_bytes());
    }
    out
}

fn is_spaceless(ch: char) -> bool {
    let c = ch as u32;
    (0x4E00..=0x9FFF).contains(&c)
        || (0x3400..=0x4DBF).contains(&c)
        || (0x3040..=0x30FF).contains(&c)
        || (0x0E00..=0x0E7F).contains(&c)
}

fn count_surface_tokens(input: &[u8]) -> usize {
    match core::str::from_utf8(input) {
        Ok(s) => s.split_whitespace().count(),
        Err(_) => input
            .split(|b| b.is_ascii_whitespace())
            .filter(|w| !w.is_empty())
            .count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_mode_returns_exact_bytes() {
        let raw = b"### Title\n\nEste   e   um   teste!!!";
        assert_eq!(
            compact_for_embedding(raw, LangId::Pt, CompactMode::None),
            raw
        );
    }

    #[test]
    fn light_mode_strips_markdown_noise_and_collapses_whitespace() {
        let raw = b"## Arquitetura   do   Sistema\n---\n```\ncodigo   interno\n```\nDetalhes   tecnicos!!!";
        let compact = compact_for_embedding(raw, LangId::Pt, CompactMode::Light);
        let text = core::str::from_utf8(&compact).unwrap();
        assert!(!text.contains("##"));
        assert!(!text.contains("---"));
        assert!(!text.contains("```"));
        assert!(text.contains("Arquitetura do Sistema"));
        assert!(text.contains("Detalhes tecnicos!"));
    }

    #[test]
    fn stopword_pruned_drops_portuguese_and_english_stopwords_and_consecutive_dupes() {
        let raw_pt = b"A configuracao de autenticacao para o servidor do banco de dados.";
        let (pruned_pt, stats) =
            compact_with_stats(raw_pt, LangId::Pt, CompactMode::StopwordPruned);
        let s = core::str::from_utf8(&pruned_pt).unwrap();
        assert!(s.contains("configuracao"));
        assert!(s.contains("autenticacao"));
        assert!(s.contains("servidor"));
        assert!(
            !s.split_whitespace()
                .any(|w| w == "de" || w == "para" || w == "do")
        );
        assert!(stats.compact_bytes < stats.raw_bytes);

        let raw_en = b"The database database configuration for the distributed search engine";
        let pruned_en = compact_for_embedding(raw_en, LangId::En, CompactMode::StopwordPruned);
        let s_en = core::str::from_utf8(&pruned_en).unwrap();
        assert_eq!(s_en.matches("database").count(), 1);
        assert!(!s_en.contains("The "));
    }

    #[test]
    fn preserves_cjk_content_and_unicode_safely() {
        let raw = "### 架构设计\n\n分布式数据库性能调优与向量压缩。".as_bytes();
        let pruned = compact_for_embedding(raw, LangId::Zh, CompactMode::StopwordPruned);
        let s = core::str::from_utf8(&pruned).unwrap();
        assert!(s.contains("架构设计"));
        assert!(s.contains("分布式数据库性能调优与向量压缩。"));
    }
}
