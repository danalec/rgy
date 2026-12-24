// SPDX-License-Identifier: AGPL-3.0-only

//! The WordPiece tokenizer.
//!
//! This is the concrete half of the tokenizer: the module above owns the
//! CONTRACT (the version, the determinism rule, the truncation policy) and
//! this owns the ALGORITHM, because two tokenizers that disagree on a
//! single character produce vectors that cannot be compared — and a vector
//! that cannot be compared is a vector that cannot be scored.
//!
//! The algorithm is BERT's, and it is three steps:
//!
//! 1. **Normalize.** Lowercase, and fold the Latin-1 accents away. The
//!    core's [`rgy_core::token::fold_preserving`] does it and keeps every
//!    byte, because the punctuation is about to be split off and a fold
//!    that had thrown it away would make the two tokenizers disagree on
//!    every text that had any.
//! 2. **Split.** The whitespace separates the words, and the punctuation
//!    separates itself: BERT's "never split" rule is the opposite of what
//!    a search engine wants and the right thing for a language model.
//! 3. **WordPiece.** Each word is cut into the longest pieces the
//!    vocabulary knows, greedily, and a piece that continues a word
//!    carries the `##` prefix. A word with no known piece at all becomes
//!    the unknown token — one token for the whole word, not one per
//!    character.
//!
//! The vocabulary is the model's own file, one token per line, and the
//! line's number IS the token's id.

#[cfg(not(feature = "std"))]
use alloc::collections::BTreeMap as VocabMap;
use alloc::string::String;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::collections::HashMap as VocabMap;

/// The unknown token.
pub const UNK: &str = "[UNK]";
/// The classification token.
pub const CLS: &str = "[CLS]";
/// The separator token.
pub const SEP: &str = "[SEP]";

/// An encoded text: the ids and the token types.
///
/// The token types are what tell a model that the text after the
/// separator is a DIFFERENT thing — the passage being judged, rather
/// than more of the question. A single text has none of them (all
/// zero) and a pair has one half of each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Encoded {
    /// The token ids.
    pub ids: Vec<u32>,
    /// The token types, one per id.
    pub token_types: Vec<u32>,
}

impl Encoded {
    /// How many tokens the encoding has.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    /// Whether the encoding is empty.
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// Configuration controlling WordPiece text normalization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WordPieceConfig {
    pub lowercase: bool,
    pub strip_accents: bool,
}

impl Default for WordPieceConfig {
    fn default() -> Self {
        Self {
            lowercase: true,
            strip_accents: true,
        }
    }
}

/// A WordPiece vocabulary.
#[derive(Debug, Clone, Default)]
pub struct WordPiece {
    tokens: VocabMap<String, u32>,
    unk: u32,
    cls: u32,
    sep: u32,
    pad: u32,
    max_tokens: usize,
    config: WordPieceConfig,
}

impl WordPiece {
    /// A vocabulary from the model's vocabulary file (uncased + accent-stripping).
    pub fn from_vocab(text: &str, max_tokens: usize) -> Result<Self, String> {
        Self::from_vocab_with_config(text, max_tokens, WordPieceConfig::default())
    }

    /// A vocabulary with explicit normalization configuration.
    pub fn from_vocab_with_config(
        text: &str,
        max_tokens: usize,
        config: WordPieceConfig,
    ) -> Result<Self, String> {
        let mut tokens: VocabMap<String, u32> = VocabMap::new();
        for (id, line) in text.lines().enumerate() {
            let token = line.trim_end_matches(['\r', '\n']);
            if token.is_empty() {
                continue;
            }
            tokens.insert(String::from(token), id as u32);
        }
        let unk = *tokens
            .get(UNK)
            .ok_or_else(|| String::from("the vocabulary has no [UNK] token"))?;
        let cls = *tokens
            .get(CLS)
            .ok_or_else(|| String::from("the vocabulary has no [CLS] token"))?;
        let sep = *tokens
            .get(SEP)
            .ok_or_else(|| String::from("the vocabulary has no [SEP] token"))?;
        let pad = tokens.get("[PAD]").copied().unwrap_or(0);
        Ok(Self {
            tokens,
            unk,
            cls,
            sep,
            pad,
            max_tokens: max_tokens.max(8),
            config,
        })
    }

    /// The pad token id.
    pub fn pad_id(&self) -> u32 {
        self.pad
    }

    /// How many tokens the model takes at most.
    pub fn max_tokens(&self) -> usize {
        self.max_tokens
    }

    /// How many tokens the vocabulary holds.
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Whether the vocabulary is empty.
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// The id of a token, if the vocabulary knows it.
    pub fn id_of(&self, token: &str) -> Option<u32> {
        self.tokens.get(token).copied()
    }

    /// The tokens of a text, with the two special tokens around them.
    ///
    /// The result is the model's input: `[CLS]`, the pieces, `[SEP]`. A
    /// text on its own carries ONE separator; a pair carries two, and the
    /// one between the halves is what tells the model that the text after
    /// it is the thing being judged rather than more of the question.
    pub fn encode(&self, text: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.push(self.cls);
        for word in words_of_with(text, self.config) {
            self.encode_word(&word, &mut encoded.ids);
        }
        encoded.ids.push(self.sep);
        // A text on its own has no types: every token is the first kind.
        encoded.token_types.resize(encoded.ids.len(), 0);
        self.truncate(&mut encoded);
        encoded
    }

    /// The tokens of a PAIR: a question and an answer.
    ///
    /// BERT's pair encoding is `[CLS] question [SEP] answer [SEP]`, and
    /// the token types are 0 for the first half and 1 for the second. A
    /// cross-encoder reads the pair, and without the types the model
    /// cannot tell the two halves apart.
    pub fn encode_pair(&self, first: &[u8], second: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.push(self.cls);
        encoded.token_types.push(0);
        for word in words_of_with(first, self.config) {
            let before = encoded.ids.len();
            self.encode_word(&word, &mut encoded.ids);
            encoded.token_types.resize(encoded.ids.len(), 0);
            debug_assert!(encoded.ids.len() > before || word.is_empty());
        }
        encoded.ids.push(self.sep);
        encoded.token_types.push(0);
        for word in words_of_with(second, self.config) {
            let before = encoded.ids.len();
            self.encode_word(&word, &mut encoded.ids);
            encoded.token_types.resize(encoded.ids.len(), 1);
            debug_assert!(encoded.ids.len() > before || word.is_empty());
        }
        encoded.ids.push(self.sep);
        encoded.token_types.push(1);
        self.truncate(&mut encoded);
        encoded
    }

    /// Encode pre-tokenized body tokens for a pair given already-encoded first-segment pieces.
    pub fn encode_pair_with_first(&self, first_ids: &[u32], second: &[u8]) -> Encoded {
        let mut encoded = Encoded::default();
        encoded.ids.reserve(first_ids.len() + 16);
        encoded.token_types.reserve(first_ids.len() + 16);
        encoded.ids.push(self.cls);
        encoded.ids.extend_from_slice(first_ids);
        encoded.ids.push(self.sep);
        encoded.token_types.resize(encoded.ids.len(), 0);
        let mut pieces = Vec::with_capacity(8);
        for word in words_of_with(second, self.config) {
            self.encode_word_into(&word, &mut encoded.ids, &mut pieces);
        }
        encoded.ids.push(self.sep);
        encoded.token_types.resize(encoded.ids.len(), 1);
        self.truncate(&mut encoded);
        encoded
    }

    /// Encode text into raw piece ids without `[CLS]` / `[SEP]` wrappers (for query reuse).
    pub fn encode_raw_pieces(&self, text: &[u8]) -> Vec<u32> {
        let mut out = Vec::new();
        let mut pieces = Vec::with_capacity(8);
        for word in words_of_with(text, self.config) {
            self.encode_word_into(&word, &mut out, &mut pieces);
        }
        out
    }

    /// The pieces of one word, appended to the ids.
    fn encode_word(&self, word: &[u8], ids: &mut Vec<u32>) {
        let mut pieces = Vec::new();
        self.encode_word_into(word, ids, &mut pieces);
    }

    fn encode_word_into(&self, word: &[u8], ids: &mut Vec<u32>, pieces: &mut Vec<u32>) {
        if word.is_empty() {
            return;
        }
        let mut start = 0usize;
        pieces.clear();
        while start < word.len() {
            let mut end = word.len();
            let mut found: Option<u32> = None;
            while start < end {
                match self.lookup_piece(&word[start..end], start == 0) {
                    Some(id) => {
                        found = Some(id);
                        break;
                    }
                    None => end = previous_boundary(word, start, end),
                }
            }
            let Some(id) = found else {
                // The word has no known piece: the whole word becomes the
                // unknown token, and the rest of the word is not tried.
                ids.push(self.unk);
                return;
            };
            pieces.push(id);
            start = end;
        }
        ids.extend_from_slice(pieces);
    }

    /// The id of a piece: with the `##` prefix when it continues a word.
    fn lookup_piece(&self, piece: &[u8], first: bool) -> Option<u32> {
        if first {
            return self.tokens.get(str_of(piece)).copied();
        }
        let mut stack = [0u8; 128];
        if piece.len() + 2 <= stack.len() {
            stack[0] = b'#';
            stack[1] = b'#';
            stack[2..2 + piece.len()].copy_from_slice(piece);
            return self.tokens.get(str_of(&stack[..2 + piece.len()])).copied();
        }
        let mut candidate = Vec::with_capacity(piece.len() + 2);
        candidate.extend_from_slice(b"##");
        candidate.extend_from_slice(piece);
        self.tokens.get(str_of(&candidate)).copied()
    }

    /// The truncation: the head and the tail, and the middle dropped.
    ///
    /// The head carries the beginning of the text — its subject — and the
    /// tail carries its end — its conclusion. The middle is the part the
    /// chunker can recover.
    fn truncate(&self, encoded: &mut Encoded) {
        if encoded.ids.len() <= self.max_tokens {
            return;
        }
        let (head, tail) = super::truncate_head_tail(encoded.ids.len(), self.max_tokens);
        let mut ids: Vec<u32> = Vec::with_capacity(self.max_tokens);
        let mut types: Vec<u32> = Vec::with_capacity(self.max_tokens);
        ids.extend_from_slice(&encoded.ids[..head]);
        types.extend_from_slice(&encoded.token_types[..head]);
        if tail > 0 {
            ids.extend_from_slice(&encoded.ids[encoded.ids.len() - tail..]);
            types.extend_from_slice(&encoded.token_types[encoded.token_types.len() - tail..]);
        }
        encoded.ids = ids;
        encoded.token_types = types;
    }
}

/// The piece's bytes as a string slice, lossily.
fn str_of(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("")
}

/// The boundary before `end`, so that a piece never cuts a character in
/// half.
///
/// The greedy search shortens the piece one byte at a time, and a byte is
/// not always a character: a piece that starts in the middle of an
/// accented letter would never be in the vocabulary, and the search would
/// walk past it.
fn previous_boundary(word: &[u8], start: usize, end: usize) -> usize {
    let mut candidate = end - 1;
    while candidate > start && (word[candidate] & 0xc0) == 0x80 {
        candidate -= 1;
    }
    candidate.max(start)
}

/// The words of a text: the whitespace separates, and the punctuation
/// separates itself.
///
/// BERT's rule: a "word character" is a letter, a digit or an
/// underscore, and the CJK ideographs are punctuation — each one is a
/// token of its own. Everything else is punctuation too, and it is split
/// off.
#[cfg(test)]
fn words_of(text: &[u8]) -> Vec<Vec<u8>> {
    words_of_with(text, WordPieceConfig::default())
}

fn words_of_with(text: &[u8], config: WordPieceConfig) -> Vec<Vec<u8>> {
    let normalized: Vec<u8> = match (config.lowercase, config.strip_accents) {
        (_, true) => rgy_core::token::fold_preserving(text),
        (true, false) => String::from_utf8_lossy(text).to_lowercase().into_bytes(),
        (false, false) => text.to_vec(),
    };
    let mut words = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while i < normalized.len() {
        let byte = normalized[i];
        let width = utf8_width(byte);
        let piece = &normalized[i..(i + width).min(normalized.len())];
        if byte.is_ascii_whitespace() {
            if !current.is_empty() {
                words.push(core::mem::take(&mut current));
            }
        } else if is_word_character(piece) {
            current.extend_from_slice(piece);
        } else {
            if !current.is_empty() {
                words.push(core::mem::take(&mut current));
            }
            words.push(piece.to_vec());
        }
        i += width;
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// How many bytes the UTF-8 character starting with this byte takes.
fn utf8_width(byte: u8) -> usize {
    match byte {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    }
}

/// Whether a character is a word character.
///
/// The letters, the digits and the underscore are. The CJK ideographs are
/// NOT: BERT splits each of them into a token of its own, and a vocabulary
/// that holds them one by one is a vocabulary that expects them that way.
fn is_word_character(piece: &[u8]) -> bool {
    if piece.len() == 1 {
        let byte = piece[0];
        return byte.is_ascii_alphanumeric() || byte == b'_';
    }
    !is_cjk(piece)
}

/// Whether a character is a CJK ideograph.
///
/// The four ranges BERT uses. A model trained on English never sees one,
/// and a model trained on Chinese sees them one by one.
fn is_cjk(piece: &[u8]) -> bool {
    let code = match piece.len() {
        3 => {
            u32::from(piece[0] & 0x0f) << 12
                | u32::from(piece[1] & 0x3f) << 6
                | u32::from(piece[2] & 0x3f)
        }
        4 => {
            u32::from(piece[0] & 0x07) << 18
                | u32::from(piece[1] & 0x3f) << 12
                | u32::from(piece[2] & 0x3f) << 6
                | u32::from(piece[3] & 0x3f)
        }
        _ => return false,
    };
    (0x4e00..=0x9fff).contains(&code)
        || (0x3400..=0x4dbf).contains(&code)
        || (0x20000..=0x2a6df).contains(&code)
        || (0x2a700..=0x2b73f).contains(&code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small vocabulary, with the three special tokens.
    fn vocab() -> WordPiece {
        WordPiece::from_vocab(
            "[UNK]\n[CLS]\n[SEP]\nhello\nworld\nun\n##want\n##ed\nplay\n##ing\n,\n.\nidmap\nsids\n",
            16,
        )
        .expect("the vocabulary loads")
    }

    #[test]
    fn the_special_tokens_surround_the_text() {
        let ids = vocab().encode(b"hello world").ids;
        assert_eq!(ids, vec![1, 3, 4, 2]);
    }

    #[test]
    fn the_punctuation_is_a_token_of_its_own() {
        let ids = vocab().encode(b"hello, world").ids;
        assert_eq!(ids, vec![1, 3, 10, 4, 2]);
    }

    #[test]
    fn a_continuation_piece_carries_the_prefix() {
        // "unwanted" is "un" + "##want" + "##ed".
        let ids = vocab().encode(b"unwanted").ids;
        assert_eq!(ids, vec![1, 5, 6, 7, 2]);
    }

    #[test]
    fn an_unknown_word_is_one_unknown_token() {
        let ids = vocab().encode(b"zzz").ids;
        assert_eq!(ids, vec![1, 0, 2]);
    }

    #[test]
    fn the_text_is_folded_before_it_is_split() {
        // The uppercase folds and the accents go away.
        let ids = vocab().encode(b"HELLO").ids;
        assert_eq!(ids, vec![1, 3, 2]);
    }

    #[test]
    fn the_sequence_is_truncated_to_the_model_s_window() {
        let mut text = Vec::new();
        for _ in 0..40 {
            text.extend_from_slice(b"hello ");
        }
        let ids = vocab().encode(&text).ids;
        assert!(ids.len() <= 16, "the sequence must fit: {}", ids.len());
    }

    #[test]
    fn a_vocabulary_without_the_specials_is_refused() {
        let answer = WordPiece::from_vocab("hello\nworld\n", 16);
        assert!(answer.is_err(), "a vocabulary without [CLS] is not one");
    }

    #[test]
    fn the_words_split_on_the_punctuation_and_the_spaces() {
        let words = words_of(b"hello, world");
        assert_eq!(
            words,
            vec![b"hello".to_vec(), b",".to_vec(), b"world".to_vec()]
        );
    }

    /// A pair is the two halves with a separator between them.
    #[test]
    fn a_pair_has_a_separator_between_its_halves() {
        let ids = vocab().encode_pair(b"hello", b"world").ids;
        assert_eq!(ids, vec![1, 3, 2, 4, 2]);
    }

    /// A text on its own carries ONE separator, and a pair carries two.
    #[test]
    fn a_text_carries_one_separator_and_a_pair_carries_two() {
        let vocab = vocab();
        assert_eq!(vocab.encode(b"hello").len(), 3);
        assert_eq!(vocab.encode_pair(b"hello", b"world").len(), 5);
    }
}
