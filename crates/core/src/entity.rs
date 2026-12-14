// SPDX-License-Identifier: Apache-2.0

//! The entity extraction: what a text is ABOUT, as opposed to what it says.
//!
//! The lexical index answers "which text contains these words". The
//! knowledge index answers "which files are about the same thing" -- and
//! that needs the entities a text MENTIONS and the entities it DEFINES,
//! separated.
//!
//! Three kinds are extracted, and the number is a cap rather than a
//! limitation of the technique: a path, a symbol and a URL. The design
//! says three predicates, and the predicate count and the entity kinds are
//! the same decision -- each kind added is a kind of relationship the
//! index has to answer, and each one has to pay for itself.
//!
//! The extraction is deliberately cheap and DETERMINISTIC: a scanner over
//! the bytes, with no regular expressions and no allocation per byte. It
//! runs on every chunk of every file, so its cost is the index's cost.

use alloc::vec::Vec;

use crate::format::EntityKind;

/// One entity, with where it sits in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub kind: EntityKind,
    /// The entity's value, NORMALISED: the case folded for a symbol, and
    /// the bytes as they are for a path or a URL.
    pub value: Vec<u8>,
    pub start_byte: u64,
    pub end_byte: u64,
}

/// The entities a text mentions.
pub fn extract(text: &[u8]) -> Vec<Entity> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < text.len() {
        let c = text[at];
        if !is_word_byte(c) {
            at += 1;
            continue;
        }
        let start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let word = &text[start..at];
        // A word that is too long is not an entity; it is a line of
        // something else, and scanning it costs more than it is worth.
        if word.len() > 512 {
            continue;
        }
        if let Some(kind) = classify(word) {
            out.push(Entity {
                kind,
                value: normalise(kind, word),
                start_byte: start as u64,
                end_byte: at as u64,
            });
        }
    }
    out
}

/// The symbols a text DEFINES.
///
/// A definition is a definition FORM and not merely a word: `fn`, `def`,
/// `class`, `struct`, `function`, `impl`, `interface`, `type`. A word
/// that appears once is a mention; a word that follows a definition form
/// is a definition, and the difference is what makes "who references this"
/// a question with an answer.
pub fn definitions(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let forms: &[&[u8]] = &[
        b"fn",
        b"def",
        b"class",
        b"struct",
        b"function",
        b"impl",
        b"interface",
        b"enum",
        b"trait",
        b"type",
    ];
    let mut at = 0usize;
    while at < text.len() {
        let c = text[at];
        if !is_word_byte(c) {
            at += 1;
            continue;
        }
        let start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let word = &text[start..at];
        if !forms.contains(&word) {
            continue;
        }
        // The name is the NEXT word.
        while at < text.len() && !is_word_byte(text[at]) {
            at += 1;
        }
        let name_start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let name = &text[name_start..at];
        // The definition FORM is the evidence, so the name does not have to
        // look like a symbol on its own: `fn main` defines `main`, even
        // though a bare `main` in a sentence would be a word.
        //
        // But the name must not be a FORM ITSELF: `fn fn` is not a
        // definition, it is a typo, and a knowledge index full of
        // definitions named "fn" is a knowledge index full of noise.
        if !name.is_empty()
            && name.len() <= 128
            && is_identifier_shape(name)
            && !forms.contains(&name)
        {
            out.push(fold_symbol(name));
        }
    }
    out
}

/// The modules a text IMPORTS.
///
/// The forms are the languages' own: `use`, `import`, `from ... import`,
/// `#include`, `require`, `using`. The module is the word after the form,
/// and only the FIRST segment of it: `use std::collections::HashMap` names
/// the crate `std`, and the crate is the thing another file can be related
/// to.
pub fn imports(text: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let forms: &[&[u8]] = &[b"use", b"import", b"include", b"require", b"using"];
    let mut at = 0usize;
    while at < text.len() {
        let c = text[at];
        if !is_word_byte(c) {
            at += 1;
            continue;
        }
        let start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let word = &text[start..at];
        if !forms.contains(&word) {
            continue;
        }
        // The module is the next word, and it may be quoted.
        while at < text.len() && (text[at] == b' ' || text[at] == b'\t' || text[at] == b'"') {
            at += 1;
        }
        let name_start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let name = &text[name_start..at];
        if name.is_empty() {
            continue;
        }
        // Only the first segment: `std::collections` names the crate.
        let mut end = 0usize;
        while end < name.len() && name[end] != b':' && name[end] != b'.' && name[end] != b'/' {
            end += 1;
        }
        if end > 0 {
            out.push(fold_symbol(&name[..end]));
        }
    }
    out
}

/// Whether a word names an entity, and which kind.
fn classify(word: &[u8]) -> Option<EntityKind> {
    if word.len() >= 2
        && word[0] == b'h'
        && (word.starts_with(b"http://") || word.starts_with(b"https://"))
    {
        return Some(EntityKind::Url);
    }
    if word.len() >= 5 && word.contains(&b'@') {
        return Some(EntityKind::Email);
    }
    if looks_like_path(word) {
        return Some(EntityKind::Path);
    }
    if is_identifier(word) {
        return Some(EntityKind::Symbol);
    }
    None
}

/// Whether a word looks like a path.
///
/// A path has a separator AND something that looks like an extension: a
/// separator alone is a namespace, and `std::collections` is not a file.
fn looks_like_path(word: &[u8]) -> bool {
    if word.len() < 5 || word.len() > 512 {
        return false;
    }
    let separator = word.contains(&b'/') || word.contains(&b'\\');
    if !separator {
        return false;
    }
    // The last segment carries an extension.
    let last = word
        .rsplit(|b| *b == b'/' || *b == b'\\')
        .next()
        .unwrap_or(word);
    let Some(dot) = last.iter().rposition(|b| *b == b'.') else {
        return false;
    };
    let extension = &last[dot + 1..];
    !extension.is_empty()
        && extension.len() <= 8
        && extension.iter().all(|b| b.is_ascii_alphanumeric())
}

/// Whether a word is an identifier: letters, digits and underscores, and it
/// starts with a letter or an underscore.
///
/// The digits are allowed after the first character, so `sha256` and
/// `utf8` are identifiers and `256` is not.
fn is_identifier(word: &[u8]) -> bool {
    is_identifier_shape(word) && has_symbol_shape(word)
}

/// The shape every identifier has.
fn is_identifier_shape(word: &[u8]) -> bool {
    if word.is_empty() || word.len() > 128 {
        return false;
    }
    let first = word[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    word.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Whether a word looks like a SYMBOL rather than a word.
///
/// A word of only letters is usually a word, not a symbol; a symbol has a
/// shape -- a capital in it, an underscore, or a digit. The check keeps the
/// index full of symbols rather than of words, because the lexical index
/// already has the words.
fn has_symbol_shape(word: &[u8]) -> bool {
    word.iter()
        .any(|b| b.is_ascii_digit() || *b == b'_' || b.is_ascii_uppercase())
}

/// The bytes that may be part of a word.
///
/// The separators are NOT word bytes: a path is scanned as several words
/// then reassembled by the classifier, and an identifier never holds a
/// separator.
fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || b == b'_'
        || b == b'.'
        || b == b'-'
        || b == b'/'
        || b == b'\\'
        || b == b':'
        || b == b'@'
        || b == b'#'
}

/// The entity's normalised value.
///
/// A symbol is case folded and KEEPS ITS UNDERSCORES, which the lexical
/// index's folding does not: there the tokenizer splits on the underscore
/// first, so `idmap_config` is two words and never reaches the folder. An
/// entity is the WHOLE identifier, and `idmap_config` and `idmapconfig` are
/// two different symbols.
///
/// A path and a URL are not folded at all: a path's case is part of it.
fn normalise(kind: EntityKind, word: &[u8]) -> Vec<u8> {
    match kind {
        EntityKind::Symbol => fold_symbol(word),
        _ => word.to_vec(),
    }
}

/// Fold a symbol's case and keep everything else.
pub fn fold_symbol(word: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(word.len());
    for b in word {
        if b.is_ascii_uppercase() {
            out.push(b + 32);
        } else {
            out.push(*b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_is_extracted() {
        let entities = extract(b"the idmap_config maps the ids");
        assert!(
            entities
                .iter()
                .any(|e| e.kind == EntityKind::Symbol && e.value == b"idmap_config"),
            "{entities:?}"
        );
    }

    #[test]
    fn a_path_is_extracted_and_a_namespace_is_not() {
        let entities = extract(b"see crates/core/src/lib.rs and std::collections");
        let paths: Vec<&[u8]> = entities
            .iter()
            .filter(|e| e.kind == EntityKind::Path)
            .map(|e| e.value.as_slice())
            .collect();
        assert!(
            paths.contains(&b"crates/core/src/lib.rs".as_slice()),
            "{paths:?}"
        );
        assert!(
            !paths.contains(&b"std::collections".as_slice()),
            "a namespace is not a file: {paths:?}"
        );
    }

    #[test]
    fn a_url_and_an_email_are_extracted() {
        let entities = extract(b"see https://example.com/x and a@b.com");
        assert!(
            entities.iter().any(|e| e.kind == EntityKind::Url),
            "{entities:?}"
        );
        assert!(
            entities.iter().any(|e| e.kind == EntityKind::Email),
            "{entities:?}"
        );
    }

    #[test]
    fn the_entity_carries_where_it_is() {
        let text = b"alpha idmap_config omega";
        let entities = extract(text);
        let symbol = entities
            .iter()
            .find(|e| e.kind == EntityKind::Symbol && e.value == b"idmap_config")
            .expect("the symbol is there");
        assert_eq!(symbol.start_byte, 6);
        assert_eq!(symbol.end_byte, 18);
    }

    #[test]
    fn a_definition_is_a_definition_and_not_a_mention() {
        let defs = definitions(b"fn load_config() {}\nload_config is called\n");
        assert_eq!(defs, vec![b"load_config".to_vec()]);
    }

    #[test]
    fn a_definition_form_with_no_name_is_no_definition() {
        let defs = definitions(b"fn () {}\nfn\n");
        assert!(defs.is_empty(), "{defs:?}");
    }

    #[test]
    fn an_import_names_the_crate_and_not_the_path() {
        let imports = imports(b"use std::collections::HashMap;\nimport os.path\n");
        assert!(imports.contains(&b"std".to_vec()), "{imports:?}");
        assert!(imports.contains(&b"os".to_vec()), "{imports:?}");
    }

    #[test]
    fn a_plain_word_is_not_a_symbol() {
        // A word of only lower-case letters is usually a word, and the
        // index is full of words already.
        let entities = extract(b"the quick brown fox");
        assert!(
            !entities.iter().any(|e| e.kind == EntityKind::Symbol),
            "{entities:?}"
        );
    }

    #[test]
    fn the_extraction_is_deterministic() {
        let text = b"fn load() { let x = Foo::bar(); } // a/b.txt https://x.y/z";
        assert_eq!(extract(text), extract(text));
    }
}
