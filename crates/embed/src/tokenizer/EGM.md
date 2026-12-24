# crates/embed/src/tokenizer

## Overview

The tokenizer's contract (`tokenizer.rs`) and its algorithms
(`wordpiece.rs` for WordPiece, `unigram.rs` for SentencePiece Unigram).

The contract is what must be true whatever the tokenizer is: the version,
the determinism rule and the truncation policy. The algorithm is BERT's
WordPiece, and it is here because two tokenizers that disagree on a single
character produce vectors that cannot be compared — and a vector that
cannot be compared is a vector that cannot be scored.

## Interface

- `[wordpiece.rs:WordPiece]` — the vocabulary: the tokens, the three
  specials, and the model's window.
- `[wordpiece.rs:WordPieceConfig]` — configurable special token ids (`pad_id`,
  `cls_id`, `sep_id`, `unk_id`).
- `[wordpiece.rs:WordPiece::from_vocab]` — a vocabulary from the model's
  own file. The file is one token per line, and the line's number IS the
  token's id.
- `[wordpiece.rs:WordPiece::encode]` — the ids of a text, with the two
  special tokens around them.
- `[wordpiece.rs:UNK]`, `[wordpiece.rs:CLS]`, `[wordpiece.rs:SEP]` — the
  special tokens.
- `[wordpiece.rs:Encoded]` — an encoded text: the ids and the token types.
- `[wordpiece.rs:WordPiece::encode_pair]` — the pair's encoding, with the
  token types 0 for the first half and 1 for the second.
- `[unigram.rs:Unigram]` — pure-Rust `no_std`+`alloc` SentencePiece Unigram
  tokenizer loaded from HuggingFace `tokenizer.json` with Metaspace (`▁`)
  pre-tokenization and Viterbi DP segmentation.

## Invariants

- `[wordpiece.rs:WordPiece::from_vocab]` — a vocabulary without the three
  special tokens is REFUSED: a vocabulary that cannot mark the beginning
  and the end of a sequence is not a vocabulary for a sentence encoder.
- `[wordpiece.rs:WordPiece::encode]` — the text is NORMALIZED before it is
  split: the case folds and the Latin-1 accents go away. The core's
  `fold_preserving` does it and keeps every byte, because the punctuation
  is about to be split off and a fold that had thrown it away would make
  the two tokenizers disagree on every text that had any.
- `[wordpiece.rs:WordPiece::encode]` — a word with no known piece becomes
  ONE unknown token, not one per character: a word the model has never
  seen is one fact about the text, not thirty.
- `[wordpiece.rs:WordPiece::encode]` — the greedy longest-match-first, and
  a piece that continues a word carries the `##`. The search never cuts a
  character in half.
- `[wordpiece.rs:WordPiece::encode]` — the truncation is the head and the
  tail, and the middle is dropped: the head carries the subject and the
  tail carries the conclusion.
## Side Effects

- None. The vocabulary is read at load time and the tokenizer is a pure
  function of the text and the vocabulary afterwards.

## Verification

- Run: `cargo test --workspace --no-fail-fast --locked`