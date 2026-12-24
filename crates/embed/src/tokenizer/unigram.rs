// SPDX-License-Identifier: AGPL-3.0-only

//! SentencePiece Unigram tokenizer for multilingual XLM-RoBERTa / E5 models.
//!
//! Pure `no_std` + `alloc` implementation with zero external dependencies:
//!
//! 1. **Load.** Parses HuggingFace `tokenizer.json` (`"vocab": [[piece, score], ...]`)
//!    directly into a flat byte arena + sorted prefix index (`buckets`) so
//!    250k-piece vocabularies load fast and look up candidate substrings
//!    without allocating per candidate.
//! 2. **Metaspace.** Collapses whitespace runs, prepends `▁` (U+2581) when
//!    non-empty, and replaces spaces with `▁`.
//! 3. **Viterbi.** Dynamic programming over UTF-8 character boundaries
//!    maximizes the total Unigram log-probability, falling back to `<unk>`
//!    when a character has no vocabulary entry.
//! 4. **Framing.** Single sequences wrap as `[<s>, ..., </s>]` and pairs wrap
//!    as `[<s>, ...A..., </s>, </s>, ...B..., </s>]`.

use alloc::string::String;
use alloc::vec::Vec;

use super::wordpiece::Encoded;

/// Metaspace replacement character used by XLM-RoBERTa / SentencePiece.
const METASPACE: char = '\u{2581}';

#[derive(Debug, Clone, Copy)]
struct Entry {
    offset: u32,
    len: u16,
    id: u32,
    score: f32,
}

/// Reusable DP workspace shared across words inside `encode_into`.
#[derive(Default)]
struct ViterbiScratch {
    best_score: Vec<f64>,
    best_prev: Vec<usize>,
    best_id: Vec<u32>,
    rev: Vec<u32>,
}

/// A SentencePiece Unigram vocabulary.
#[derive(Debug, Clone)]
pub struct Unigram {
    arena: Vec<u8>,
    entries: Vec<Entry>,
    buckets: [(u32, u32); 256],
    max_piece_bytes: usize,
    bos_id: u32,
    eos_id: u32,
    unk_id: u32,
    pad_id: u32,
    max_tokens: usize,
}

impl Unigram {
    /// Load a Unigram vocabulary from a HuggingFace `tokenizer.json`.
    pub fn from_tokenizer_json(text: &str, max_tokens: usize, pad_id: u32) -> Result<Self, String> {
        let bytes = text.as_bytes();
        let vocab_start = find_vocab_array(bytes)
            .ok_or_else(|| String::from("tokenizer.json has no \"vocab\" array"))?;

        let est_entries = (bytes.len().saturating_sub(vocab_start) / 20).max(16);
        let est_arena = (bytes.len().saturating_sub(vocab_start) / 2).max(64);
        let mut arena = Vec::with_capacity(est_arena);
        let mut entries = Vec::with_capacity(est_entries);
        let mut bos_id = None;
        let mut eos_id = None;
        let mut unk_id = None;
        let mut max_piece_bytes = 0usize;
        let mut raw_id = 0u32;

        let mut i = vocab_start + 1; // right after '['
        skip_ws(bytes, &mut i);
        while i < bytes.len() {
            skip_ws(bytes, &mut i);
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b']' {
                break;
            }
            if bytes[i] == b',' {
                i += 1;
                continue;
            }
            if bytes[i] != b'[' {
                return Err(String::from("malformed vocab entry in tokenizer.json"));
            }
            i += 1;
            skip_ws(bytes, &mut i);
            let offset = arena.len();
            parse_json_string_into(bytes, &mut i, &mut arena)?;
            skip_ws(bytes, &mut i);
            if i >= bytes.len() || bytes[i] != b',' {
                return Err(String::from("missing score separator in tokenizer.json"));
            }
            i += 1;
            skip_ws(bytes, &mut i);
            let score = parse_json_f32(bytes, &mut i)?;
            skip_ws(bytes, &mut i);
            if i >= bytes.len() || bytes[i] != b']' {
                return Err(String::from("unclosed vocab tuple in tokenizer.json"));
            }
            i += 1;

            let id = raw_id;
            raw_id = raw_id.saturating_add(1);
            let piece_len = arena.len() - offset;
            match &arena[offset..] {
                b"<s>" => bos_id = Some(id),
                b"</s>" => eos_id = Some(id),
                b"<unk>" => unk_id = Some(id),
                _ => {}
            }
            if piece_len == 0 || piece_len > u16::MAX as usize {
                arena.truncate(offset);
                continue;
            }
            max_piece_bytes = max_piece_bytes.max(piece_len);
            entries.push(Entry {
                offset: offset as u32,
                len: piece_len as u16,
                id,
                score,
            });
        }

        if raw_id == 0 {
            return Err(String::from("empty Unigram vocabulary"));
        }
        Self::finalize(
            arena,
            entries,
            bos_id,
            eos_id,
            unk_id,
            max_piece_bytes,
            max_tokens,
            pad_id,
        )
    }

    /// Build a Unigram vocabulary from simple `piece\tscore` lines (useful for tests).
    pub fn from_tsv(text: &str, max_tokens: usize, pad_id: u32) -> Result<Self, String> {
        let mut arena = Vec::new();
        let mut entries = Vec::new();
        let mut bos_id = None;
        let mut eos_id = None;
        let mut unk_id = None;
        let mut max_piece_bytes = 0usize;
        let mut raw_id = 0u32;

        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Some((piece, score_str)) = line.split_once('\t') else {
                return Err(String::from("invalid TSV line in Unigram vocab"));
            };
            let score = score_str
                .trim()
                .parse::<f32>()
                .map_err(|_| String::from("invalid score in Unigram vocab"))?;
            let id = raw_id;
            raw_id = raw_id.saturating_add(1);
            match piece {
                "<s>" => bos_id = Some(id),
                "</s>" => eos_id = Some(id),
                "<unk>" => unk_id = Some(id),
                _ => {}
            }
            if piece.is_empty() || piece.len() > u16::MAX as usize {
                continue;
            }
            let offset = arena.len() as u32;
            arena.extend_from_slice(piece.as_bytes());
            max_piece_bytes = max_piece_bytes.max(piece.len());
            entries.push(Entry {
                offset,
                len: piece.len() as u16,
                id,
                score,
            });
        }
        if raw_id == 0 {
            return Err(String::from("empty Unigram vocabulary"));
        }
        Self::finalize(
            arena,
            entries,
            bos_id,
            eos_id,
            unk_id,
            max_piece_bytes,
            max_tokens,
            pad_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finalize(
        arena: Vec<u8>,
        mut entries: Vec<Entry>,
        bos_id: Option<u32>,
        eos_id: Option<u32>,
        unk_id: Option<u32>,
        max_piece_bytes: usize,
        max_tokens: usize,
        pad_id: u32,
    ) -> Result<Self, String> {
        let bos_id = bos_id.ok_or_else(|| String::from("Unigram vocab has no <s> token"))?;
        let eos_id = eos_id.ok_or_else(|| String::from("Unigram vocab has no </s> token"))?;
        let unk_id = unk_id.ok_or_else(|| String::from("Unigram vocab has no <unk> token"))?;

        entries.sort_by(|a, b| {
            let sa = &arena[a.offset as usize..a.offset as usize + a.len as usize];
            let sb = &arena[b.offset as usize..b.offset as usize + b.len as usize];
            sa.cmp(sb)
        });

        let mut buckets = [(0u32, 0u32); 256];
        let mut cur = 0usize;
        for b in 0u16..256 {
            let start = cur as u32;
            while cur < entries.len() && arena[entries[cur].offset as usize] == b as u8 {
                cur += 1;
            }
            buckets[b as usize] = (start, cur as u32);
        }

        Ok(Self {
            arena,
            entries,
            buckets,
            max_piece_bytes,
            bos_id,
            eos_id,
            unk_id,
            pad_id,
            max_tokens: max_tokens.max(8),
        })
    }

    /// Maximum sequence length accepted by the model.
    pub fn max_tokens(&self) -> usize {
        self.max_tokens
    }

    /// Number of entries in the vocabulary.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the vocabulary is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Pad token id.
    pub fn pad_id(&self) -> u32 {
        self.pad_id
    }

    fn lookup(&self, piece: &[u8]) -> Option<(u32, f32)> {
        let first = *piece.first()?;
        let (lo, hi) = self.buckets[first as usize];
        if lo == hi {
            return None;
        }
        let slice = &self.entries[lo as usize..hi as usize];
        let idx = slice
            .binary_search_by(|e| {
                let s = &self.arena[e.offset as usize..e.offset as usize + e.len as usize];
                s.cmp(piece)
            })
            .ok()?;
        let e = slice[idx];
        Some((e.id, e.score))
    }

    /// Encode a single sequence: `[<s>, ...pieces..., </s>]`.
    pub fn encode(&self, text: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.push(self.bos_id);
        self.encode_into(text, &mut encoded.ids);
        encoded.ids.push(self.eos_id);
        encoded.token_types.resize(encoded.ids.len(), 0);
        self.truncate(&mut encoded);
        encoded
    }

    /// Encode a pair for XLM-RoBERTa cross-encoders:
    /// `[<s>, ...first..., </s>, </s>, ...second..., </s>]`.
    pub fn encode_pair(&self, first: &[u8], second: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.push(self.bos_id);
        self.encode_into(first, &mut encoded.ids);
        encoded.ids.push(self.eos_id);
        encoded.ids.push(self.eos_id);
        self.encode_into(second, &mut encoded.ids);
        encoded.ids.push(self.eos_id);
        encoded.token_types.resize(encoded.ids.len(), 0);
        self.truncate(&mut encoded);
        encoded
    }

    /// Encode a pair using pre-tokenized first-segment pieces.
    pub fn encode_pair_with_first(&self, first_ids: &[u32], second: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.reserve(first_ids.len() + second.len() / 2 + 4);
        encoded.ids.push(self.bos_id);
        encoded.ids.extend_from_slice(first_ids);
        encoded.ids.push(self.eos_id);
        encoded.ids.push(self.eos_id);
        self.encode_into(second, &mut encoded.ids);
        encoded.ids.push(self.eos_id);
        encoded.token_types.resize(encoded.ids.len(), 0);
        self.truncate(&mut encoded);
        encoded
    }

    pub(crate) fn encode_into(&self, text: &[u8], out: &mut Vec<u32>) {
        let s = String::from_utf8_lossy(text);
        let metaspace = to_metaspace(&s);
        if metaspace.is_empty() {
            return;
        }
        let bytes = metaspace.as_bytes();
        let meta_len = METASPACE.len_utf8();
        let mut scratch = ViterbiScratch::default();
        let mut start = 0usize;
        while start < bytes.len() {
            let mut end = start + meta_len;
            while end < bytes.len() && !bytes[end..].starts_with(METASPACE_BYTES) {
                end += utf8_width(bytes[end]);
            }
            self.viterbi_segment(&bytes[start..end], out, &mut scratch);
            start = end;
        }
    }

    fn viterbi_segment(&self, segment: &[u8], out: &mut Vec<u32>, scratch: &mut ViterbiScratch) {
        let n = segment.len();
        if n == 0 {
            return;
        }
        scratch.best_score.clear();
        scratch.best_score.resize(n + 1, f64::NEG_INFINITY);
        scratch.best_prev.clear();
        scratch.best_prev.resize(n + 1, 0);
        scratch.best_id.clear();
        scratch.best_id.resize(n + 1, self.unk_id);
        scratch.best_score[0] = 0.0;

        let mut i = 0usize;
        while i < n {
            if !scratch.best_score[i].is_finite() {
                i += utf8_width(segment[i]).max(1);
                continue;
            }
            let char_end = (i + utf8_width(segment[i])).min(n);
            let max_end = (i + self.max_piece_bytes).min(n);
            let mut matched_any = false;

            let mut end = char_end;
            while end <= max_end {
                if let Some((id, score)) = self.lookup(&segment[i..end]) {
                    let cand = scratch.best_score[i] + f64::from(score);
                    if cand > scratch.best_score[end] {
                        scratch.best_score[end] = cand;
                        scratch.best_prev[end] = i;
                        scratch.best_id[end] = id;
                    }
                    matched_any = true;
                }
                if end == max_end {
                    break;
                }
                end += utf8_width(segment[end]).max(1);
            }

            if !matched_any || !scratch.best_score[char_end].is_finite() {
                let unk_score = scratch.best_score[i] - 100.0;
                if unk_score > scratch.best_score[char_end] {
                    scratch.best_score[char_end] = unk_score;
                    scratch.best_prev[char_end] = i;
                    scratch.best_id[char_end] = self.unk_id;
                }
            }
            i = char_end;
        }

        scratch.rev.clear();
        let mut pos = n;
        while pos > 0 {
            let id = scratch.best_id[pos];
            let prev = scratch.best_prev[pos];
            // Collapse adjacent <unk> within the same unknown run.
            if id != self.unk_id || scratch.rev.last().copied() != Some(self.unk_id) {
                scratch.rev.push(id);
            }
            if prev >= pos {
                break;
            }
            pos = prev;
        }
        scratch.rev.reverse();
        out.extend_from_slice(&scratch.rev);
    }

    fn truncate(&self, encoded: &mut Encoded) {
        if encoded.ids.len() <= self.max_tokens {
            return;
        }
        let (head, tail) = super::truncate_head_tail(encoded.ids.len(), self.max_tokens);
        let mut ids = Vec::with_capacity(self.max_tokens);
        let mut types = Vec::with_capacity(self.max_tokens);
        ids.extend_from_slice(&encoded.ids[..head]);
        types.extend_from_slice(&encoded.token_types[..head]);
        if tail > 0 {
            ids.extend_from_slice(&encoded.ids[encoded.ids.len() - tail..]);
            types.extend_from_slice(&encoded.token_types[encoded.token_types.len() - tail..]);
        }
        // Ensure closing </s> is preserved after truncation.
        if let Some(last) = ids.last_mut() {
            *last = self.eos_id;
        }
        encoded.ids = ids;
        encoded.token_types = types;
    }
}

const METASPACE_BYTES: &[u8] = "\u{2581}".as_bytes();

fn to_metaspace(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(METASPACE);
                prev_ws = true;
            }
        } else {
            if prev_ws && out.is_empty() {
                out.push(METASPACE);
            }
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(METASPACE) {
        out.pop();
    }
    out
}

fn utf8_width(byte: u8) -> usize {
    match byte {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

fn find_vocab_array(bytes: &[u8]) -> Option<usize> {
    let needle = b"\"vocab\"";
    let mut at = 0usize;
    while let Some(pos) = bytes[at..].windows(needle.len()).position(|w| w == needle) {
        let mut i = at + pos + needle.len();
        skip_ws(bytes, &mut i);
        if i < bytes.len() && bytes[i] == b':' {
            i += 1;
            skip_ws(bytes, &mut i);
            if i < bytes.len() && bytes[i] == b'[' {
                return Some(i);
            }
        }
        at = at + pos + needle.len();
    }
    None
}

fn skip_ws(bytes: &[u8], i: &mut usize) {
    while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
        *i += 1;
    }
}

fn parse_json_string_into(bytes: &[u8], i: &mut usize, arena: &mut Vec<u8>) -> Result<(), String> {
    if *i >= bytes.len() || bytes[*i] != b'"' {
        return Err(String::from("expected JSON string"));
    }
    *i += 1;
    let mut enc = [0u8; 4];
    while *i < bytes.len() {
        let plain_start = *i;
        while *i < bytes.len() && bytes[*i] != b'"' && bytes[*i] != b'\\' {
            *i += 1;
        }
        if *i > plain_start {
            arena.extend_from_slice(&bytes[plain_start..*i]);
        }
        if *i >= bytes.len() {
            break;
        }
        let b = bytes[*i];
        if b == b'"' {
            *i += 1;
            return Ok(());
        }
        *i += 1;
        if *i >= bytes.len() {
            return Err(String::from("unterminated JSON escape"));
        }
        match bytes[*i] {
            b'"' => {
                arena.push(b'"');
                *i += 1;
            }
            b'\\' => {
                arena.push(b'\\');
                *i += 1;
            }
            b'/' => {
                arena.push(b'/');
                *i += 1;
            }
            b'b' => {
                arena.push(b'\x08');
                *i += 1;
            }
            b'f' => {
                arena.push(b'\x0c');
                *i += 1;
            }
            b'n' => {
                arena.push(b'\n');
                *i += 1;
            }
            b'r' => {
                arena.push(b'\r');
                *i += 1;
            }
            b't' => {
                arena.push(b'\t');
                *i += 1;
            }
            b'u' => {
                *i += 1;
                let code = parse_hex4(bytes, i)?;
                if (0xD800..=0xDBFF).contains(&code)
                    && *i + 6 <= bytes.len()
                    && bytes[*i] == b'\\'
                    && bytes[*i + 1] == b'u'
                {
                    *i += 2;
                    let low = parse_hex4(bytes, i)?;
                    if (0xDC00..=0xDFFF).contains(&low) {
                        let cp = 0x10000
                            + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                        if let Some(ch) = char::from_u32(cp) {
                            arena.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
                            continue;
                        }
                    }
                }
                if let Some(ch) = char::from_u32(u32::from(code)) {
                    arena.extend_from_slice(ch.encode_utf8(&mut enc).as_bytes());
                }
            }
            other => {
                arena.push(other);
                *i += 1;
            }
        }
    }
    Err(String::from("unterminated JSON string"))
}

fn parse_hex4(bytes: &[u8], i: &mut usize) -> Result<u16, String> {
    if *i + 4 > bytes.len() {
        return Err(String::from("truncated \\u escape"));
    }
    let hex =
        core::str::from_utf8(&bytes[*i..*i + 4]).map_err(|_| String::from("invalid \\u escape"))?;
    let val = u16::from_str_radix(hex, 16).map_err(|_| String::from("bad hex in \\u escape"))?;
    *i += 4;
    Ok(val)
}

fn parse_json_f32(bytes: &[u8], i: &mut usize) -> Result<f32, String> {
    let start = *i;
    while *i < bytes.len() && matches!(bytes[*i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
        *i += 1;
    }
    let s =
        core::str::from_utf8(&bytes[start..*i]).map_err(|_| String::from("invalid score bytes"))?;
    s.parse::<f32>()
        .map_err(|_| String::from("invalid score float"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_json() -> &'static str {
        r#"{
            "model": {
                "type": "Unigram",
                "unk_id": 3,
                "vocab": [
                    ["<s>", 0.0],
                    ["<pad>", 0.0],
                    ["</s>", 0.0],
                    ["<unk>", 0.0],
                    ["\u2581config", -2.5],
                    ["ura", -3.0],
                    ["\u00e7\u00e3o", -2.0],
                    ["\u2581não", -2.2],
                    ["\u2581", -6.0],
                    ["\u2581日本語", -2.1]
                ]
            }
        }"#
    }

    #[test]
    fn loads_huggingface_tokenizer_json_and_segments_with_viterbi() {
        let tok = Unigram::from_tokenizer_json(sample_json(), 64, 1).expect("loads");
        let enc = tok.encode("configuração não".as_bytes());
        // <s> (0), ▁config (4), ura (5), ção (6), ▁não (7), </s> (2)
        assert_eq!(enc.ids, vec![0, 4, 5, 6, 7, 2]);
        assert!(enc.token_types.iter().all(|&t| t == 0));
    }

    #[test]
    fn encodes_pairs_with_double_eos_separator() {
        let tok = Unigram::from_tokenizer_json(sample_json(), 64, 1).expect("loads");
        let enc = tok.encode_pair("não".as_bytes(), "日本語".as_bytes());
        assert_eq!(enc.ids, vec![0, 7, 2, 2, 9, 2]);
    }

    #[test]
    fn truncates_long_sequences_keeping_closing_eos() {
        let tok = Unigram::from_tokenizer_json(sample_json(), 8, 1).expect("loads");
        let enc = tok.encode("não não não não não não não não".as_bytes());
        assert_eq!(enc.ids.len(), 8);
        assert_eq!(enc.ids[0], 0);
        assert_eq!(*enc.ids.last().unwrap(), 2);
    }
}
