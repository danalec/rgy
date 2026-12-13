// SPDX-License-Identifier: Apache-2.0

//! Lightweight `#![no_std]` syntax and search-match highlighting for file previews.
//!
//! Splits a single preview line into styled runs ([`TokenKind`]) so both the
//! TUI and GUI renderers colorize comments, strings, numbers, keywords, and
//! search-term matches consistently without pulling heavy regex or parser crates.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Semantic visual category of a highlighted preview token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    Plain,
    Keyword,
    StringLit,
    Comment,
    Number,
    Match,
}

/// Partition `line` into ordered `(text, TokenKind)` slices.
///
/// Case-insensitive matches of `query` (when non-empty) take priority and are
/// marked [`TokenKind::Match`]. Language-aware syntax tokens cover common code,
/// config, and markup extensions when `ext` matches.
pub fn highlight_line(
    line: &str,
    ext: Option<&str>,
    query: Option<&str>,
) -> Vec<(String, TokenKind)> {
    if line.is_empty() {
        return Vec::new();
    }
    let ext_low = ext.map(str::to_ascii_lowercase);
    let syntax = syntax_classify(line, ext_low.as_deref());
    let needle = query.and_then(extract_needle);
    let Some(needle) = needle else {
        return coalesce(syntax);
    };
    let matches = find_ci_ranges(line, needle);
    if matches.is_empty() {
        return coalesce(syntax);
    }

    // Apply Match priority on top of per-byte TokenKind array.
    let mut kinds = Vec::with_capacity(line.len());
    for (seg, kind) in syntax {
        for _ in 0..seg.len() {
            kinds.push(kind);
        }
    }
    for (start, end) in matches {
        for k in &mut kinds[start..end] {
            *k = TokenKind::Match;
        }
    }
    let mut out = Vec::new();
    let mut run_start = 0usize;
    for (idx, _) in line.char_indices() {
        if idx > run_start && kinds[idx] != kinds[run_start] {
            out.push((String::from(&line[run_start..idx]), kinds[run_start]));
            run_start = idx;
        }
    }
    if run_start < line.len() {
        out.push((String::from(&line[run_start..]), kinds[run_start]));
    }
    out
}

fn coalesce(runs: Vec<(&str, TokenKind)>) -> Vec<(String, TokenKind)> {
    let mut out: Vec<(String, TokenKind)> = Vec::new();
    for (seg, kind) in runs {
        if seg.is_empty() {
            continue;
        }
        if let Some((last_text, last_kind)) = out.last_mut()
            && *last_kind == kind
        {
            last_text.push_str(seg);
        } else {
            out.push((String::from(seg), kind));
        }
    }
    out
}

fn find_ci_ranges(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Vec::new();
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let hay = haystack.as_bytes();
        let ndl = needle.as_bytes();
        let mut ranges = Vec::new();
        let mut from = 0usize;
        while from + ndl.len() <= hay.len() {
            if hay[from..from + ndl.len()].eq_ignore_ascii_case(ndl) {
                let end = from + ndl.len();
                ranges.push((from, end));
                from = end;
            } else {
                from += 1;
            }
        }
        return ranges;
    }
    // Compare case-insensitively on valid UTF-8 boundaries when byte lengths
    // match (fallback for non-ASCII).
    let lower_hay = haystack.to_lowercase();
    let lower_ndl = needle.to_lowercase();
    if lower_hay.len() != haystack.len() || lower_ndl.is_empty() {
        // Non-ASCII byte-length-changing case fold (rare, e.g. İ): skip byte
        // index overlay rather than slicing mid-codepoint.
        return Vec::new();
    }
    let mut ranges = Vec::new();
    let mut from = 0usize;
    while let Some(pos) = lower_hay[from..].find(&lower_ndl) {
        let start = from + pos;
        let end = start + lower_ndl.len();
        if haystack.is_char_boundary(start) && haystack.is_char_boundary(end) {
            ranges.push((start, end));
        }
        from = end;
    }
    ranges
}

#[derive(Clone, Copy)]
enum CommentStyle {
    Slash,
    Hash,
    Dash,
    None,
}

fn comment_style(ext_lower: Option<&str>) -> CommentStyle {
    match ext_lower.unwrap_or("") {
        "rs" | "c" | "h" | "cc" | "cpp" | "hpp" | "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs"
        | "go" | "java" | "kt" | "swift" | "cs" | "zig" | "jsonc" | "css" | "scss" => {
            CommentStyle::Slash
        }
        "py" | "sh" | "bash" | "zsh" | "fish" | "ps1" | "toml" | "yaml" | "yml" | "rb" | "r"
        | "pl" | "cfg" | "ini" | "conf" | "env" => CommentStyle::Hash,
        "sql" | "lua" | "hs" | "vhdl" => CommentStyle::Dash,
        _ => CommentStyle::None,
    }
}

fn is_code_ext(ext_lower: Option<&str>) -> bool {
    matches!(
        ext_lower.unwrap_or(""),
        "rs" | "c"
            | "h"
            | "cc"
            | "cpp"
            | "hpp"
            | "js"
            | "jsx"
            | "ts"
            | "tsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "cs"
            | "sh"
            | "bash"
            | "ps1"
            | "sql"
            | "lua"
            | "rb"
            | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "jsonc"
    )
}

fn is_keyword(word: &str, is_code: bool) -> bool {
    if !is_code {
        return false;
    }
    matches!(
        word,
        "fn" | "let"
            | "mut"
            | "pub"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "mod"
            | "use"
            | "match"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "break"
            | "continue"
            | "async"
            | "await"
            | "const"
            | "static"
            | "type"
            | "where"
            | "def"
            | "class"
            | "import"
            | "from"
            | "export"
            | "function"
            | "var"
            | "func"
            | "package"
            | "select"
            | "SELECT"
            | "FROM"
            | "WHERE"
            | "JOIN"
            | "ORDER"
            | "GROUP"
            | "INSERT"
            | "UPDATE"
            | "DELETE"
            | "CREATE"
            | "true"
            | "false"
            | "null"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "self"
            | "Self"
    )
}

/// Extract the meaningful content/search pattern from a query string for preview highlighting.
pub fn extract_needle(query: &str) -> Option<&str> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let split = crate::layer::Split::of(trimmed);
    if split.content.is_some() {
        let pat = split.pattern().trim();
        let unquoted = pat
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(pat);
        if !unquoted.is_empty() {
            return Some(unquoted);
        }
    }
    // Fall back to the first non-filter bare word in name queries (e.g., `"ext:rs foo"` -> `"foo"`).
    for word in split.names.split_whitespace() {
        if let Some((prefix, _)) = word.split_once(':')
            && matches!(
                prefix.to_ascii_lowercase().as_str(),
                "file"
                    | "folder"
                    | "doc"
                    | "pic"
                    | "video"
                    | "audio"
                    | "star"
                    | "ext"
                    | "in"
                    | "dir"
                    | "type"
                    | "kind"
                    | "size"
                    | "modified"
                    | "sort"
                    | "links"
                    | "symlinks"
            )
        {
            continue;
        }
        return Some(word);
    }
    None
}

fn syntax_classify<'a>(line: &'a str, ext_lower: Option<&str>) -> Vec<(&'a str, TokenKind)> {
    let style = comment_style(ext_lower);
    let is_code = is_code_ext(ext_lower);
    let is_rust = ext_lower == Some("rs");
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        // Comments consume remainder of line.
        let is_comment = match style {
            CommentStyle::Slash => bytes[i..].starts_with(b"//"),
            CommentStyle::Hash => bytes[i] == b'#',
            CommentStyle::Dash => bytes[i..].starts_with(b"--"),
            CommentStyle::None => false,
        };
        if is_comment {
            out.push((&line[i..], TokenKind::Comment));
            break;
        }

        // String / char literals (code files only; Rust avoids treating `'lifetime` as an unclosed string).
        if is_code && bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push((&line[start..i], TokenKind::StringLit));
            continue;
        }
        if is_code && bytes[i] == b'\'' {
            if is_rust {
                // Only highlight closed Rust char/byte literals (not `'a` / `'static` lifetimes).
                let mut j = i + 1;
                let limit = (i + 12).min(bytes.len());
                let mut closed = None;
                while j < limit {
                    if bytes[j] == b'\\' && j + 1 < limit {
                        j += 2;
                        continue;
                    }
                    if bytes[j] == b'\'' && j > i + 1 {
                        closed = Some(j + 1);
                        break;
                    }
                    if bytes[j].is_ascii_whitespace() {
                        break;
                    }
                    j += 1;
                }
                if let Some(end) = closed {
                    out.push((&line[i..end], TokenKind::StringLit));
                    i = end;
                    continue;
                }
            } else {
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push((&line[start..i], TokenKind::StringLit));
                continue;
            }
        }

        // Numeric literals (code files only)
        if is_code
            && bytes[i].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
        {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_'))
            {
                i += 1;
            }
            out.push((&line[start..i], TokenKind::Number));
            continue;
        }

        // Identifiers / keywords
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if is_keyword(word, is_code) {
                TokenKind::Keyword
            } else {
                TokenKind::Plain
            };
            out.push((word, kind));
            continue;
        }

        // Advance one UTF-8 character as Plain.
        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        out.push((&line[i..i + ch_len], TokenKind::Plain));
        i += ch_len;
    }

    if out.is_empty() {
        vec![(line, TokenKind::Plain)]
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_rust_tokens_and_query_match_priority() {
        let runs = highlight_line("let count = 42; // hello world", Some("rs"), Some("World"));
        assert!(
            runs.iter()
                .any(|(t, k)| t == "let" && *k == TokenKind::Keyword)
        );
        assert!(
            runs.iter()
                .any(|(t, k)| t == "42" && *k == TokenKind::Number)
        );
        assert!(
            runs.iter()
                .any(|(t, k)| t == "world" && *k == TokenKind::Match)
        );
        assert!(
            runs.iter()
                .any(|(t, k)| t.contains("// hello") && *k == TokenKind::Comment)
        );
    }

    #[test]
    fn highlights_strings_and_utf8_safely() {
        let runs = highlight_line("msg = \"olá mundo\"", Some("py"), Some("olá"));
        assert!(
            runs.iter()
                .any(|(t, k)| t == "olá" && *k == TokenKind::Match)
        );
        assert!(
            runs.iter()
                .any(|(t, k)| t.contains("mundo") && *k == TokenKind::StringLit)
        );
    }

    #[test]
    fn plain_text_only_highlights_query_matches() {
        let runs = highlight_line("fn is not a keyword in txt", Some("txt"), Some("keyword"));
        assert!(!runs.iter().any(|(_, k)| *k == TokenKind::Keyword));
        assert!(
            runs.iter()
                .any(|(t, k)| t == "keyword" && *k == TokenKind::Match)
        );
        // Plain text apostrophes & Rust lifetimes must not trigger StringLit.
        let prose = highlight_line("don't highlight 42 as string", Some("txt"), None);
        assert!(prose.iter().all(|(_, k)| *k == TokenKind::Plain));
        let rs_life = highlight_line("fn foo<'a>(x: &'a str, c: 'z') {}", Some("rs"), None);
        assert!(
            rs_life
                .iter()
                .any(|(t, k)| t == "'z'" && *k == TokenKind::StringLit),
            "{rs_life:?}"
        );
        assert!(
            !rs_life
                .iter()
                .any(|(t, k)| t.contains("str") && *k == TokenKind::StringLit),
            "lifetime 'a must not swallow line as string: {rs_life:?}"
        );
        let filtered = highlight_line("hello world", Some("rs"), Some("ext:rs grep:world"));
        assert!(
            filtered
                .iter()
                .any(|(t, k)| t == "world" && *k == TokenKind::Match),
            "{filtered:?}"
        );
    }
}
