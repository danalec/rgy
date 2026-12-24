// SPDX-License-Identifier: AGPL-3.0-only

//! Deterministic byte-scanner entity extraction (paths, symbols, URLs, emails),

use alloc::vec::Vec;

use crate::format::EntityKind;

/// One entity, with where it sits in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entity {
    pub kind: EntityKind,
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

/// Symbols following a definition keyword (`fn`, `def`, `class`, `struct`, etc.).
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
        while at < text.len() && !is_word_byte(text[at]) {
            at += 1;
        }
        let name_start = at;
        while at < text.len() && is_word_byte(text[at]) {
            at += 1;
        }
        let name = &text[name_start..at];
        // Skip keywords repeated as names (e.g. `fn fn`).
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

/// First segment of modules following `use`, `import`, `include`, `require`, or `using`.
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

/// True if `word` has a path separator and a 1-8 char alphanumeric extension.
fn looks_like_path(word: &[u8]) -> bool {
    if word.len() < 5 || word.len() > 512 {
        return false;
    }
    let separator = word.contains(&b'/') || word.contains(&b'\\');
    if !separator {
        return false;
    }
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

/// Identifier shape that also contains a digit, underscore, or uppercase letter.
fn is_identifier(word: &[u8]) -> bool {
    is_identifier_shape(word) && has_symbol_shape(word)
}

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

/// Distinguishes symbols from plain lowercase words via digit, `_`, or uppercase.
fn has_symbol_shape(word: &[u8]) -> bool {
    word.iter()
        .any(|b| b.is_ascii_digit() || *b == b'_' || b.is_ascii_uppercase())
}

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

/// Case-folds symbols while keeping underscores intact; leaves paths/URLs verbatim.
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
