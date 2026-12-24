// SPDX-License-Identifier: AGPL-3.0-only

//! Splits queries into name scope and content query at the leftmost word-boundary prefix.

use alloc::string::String;

use crate::query::Query;

/// What a content prefix asks the engine for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentMode {
    Literal,
    Regex,
    Multiline,
    DotAll,
    Symbol,
    Fuzzy,
    JsonPath,
    Fact,
    Semantic,
    Hybrid,
    Lexical,
}

/// One content prefix: the word the user types and what it asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefix {
    pub word: &'static str,
    pub mode: ContentMode,
}

/// Canonical content prefixes shared by splitting, mode detection, wire encoding, and fallback.
pub const CONTENT_PREFIXES: &[Prefix] = &[
    Prefix {
        word: "grep:",
        mode: ContentMode::Literal,
    },
    Prefix {
        word: "content:",
        mode: ContentMode::Literal,
    },
    Prefix {
        word: "regex:",
        mode: ContentMode::Regex,
    },
    Prefix {
        word: "multiline:",
        mode: ContentMode::Multiline,
    },
    Prefix {
        word: "ml:",
        mode: ContentMode::Multiline,
    },
    Prefix {
        word: "multiline-dotall:",
        mode: ContentMode::DotAll,
    },
    Prefix {
        word: "sym:",
        mode: ContentMode::Symbol,
    },
    Prefix {
        word: "fuzzy:",
        mode: ContentMode::Fuzzy,
    },
    Prefix {
        word: "fz:",
        mode: ContentMode::Fuzzy,
    },
    Prefix {
        word: "jpath:",
        mode: ContentMode::JsonPath,
    },
    Prefix {
        word: "json:",
        mode: ContentMode::JsonPath,
    },
    Prefix {
        word: "fact:",
        mode: ContentMode::Fact,
    },
    Prefix {
        word: "sem:",
        mode: ContentMode::Semantic,
    },
    Prefix {
        word: "hybrid:",
        mode: ContentMode::Hybrid,
    },
    Prefix {
        word: "lex:",
        mode: ContentMode::Lexical,
    },
];

/// Which layer a query is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    Names,
    Content,
}

/// Name and content halves of a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split<'a> {
    pub names: &'a str,
    /// Content query including its prefix (`None` for name-only; bare prefix while typing).
    pub content: Option<&'a str>,
}

impl<'a> Split<'a> {
    /// Split at the leftmost word-boundary content prefix (or on literal newlines).
    pub fn of(query: &'a str) -> Split<'a> {
        let trimmed = query.trim();
        // ASCII lowercasing preserves byte offsets.
        let lowered = trimmed.to_ascii_lowercase();
        let mut split_at: Option<usize> = None;
        for prefix in CONTENT_PREFIXES {
            let word = prefix.word;
            let mut from = 0;
            while let Some(offset) = lowered[from..].find(word) {
                let at = from + offset;
                // Require word boundary so `grepx:` is not matched as `grep:`.
                let before = at == 0 || trimmed.as_bytes()[at - 1].is_ascii_whitespace();
                if before && trimmed.is_char_boundary(at) {
                    split_at = Some(match split_at {
                        Some(current) if current <= at => current,
                        _ => at,
                    });
                    break;
                }
                from = at + word.len();
            }
        }
        match split_at {
            Some(at) => Split {
                names: trimmed[..at].trim(),
                content: Some(trimmed[at..].trim()),
            },
            None if trimmed.contains('\n') => Split {
                names: "",
                content: Some(trimmed),
            },
            None => Split {
                names: trimmed,
                content: None,
            },
        }
    }

    pub fn layer(&self) -> Layer {
        match self.content {
            None => Layer::Names,
            Some(_) => Layer::Content,
        }
    }

    pub fn is_content(&self) -> bool {
        self.content.is_some()
    }

    /// Content pattern without its prefix.
    pub fn pattern(&self) -> &'a str {
        match self.content {
            Some(content) => match content_mode(content) {
                Some((_, pattern)) => pattern,
                None => content,
            },
            None => "",
        }
    }
}

/// Pair of engine name scope and raw content query derived from a [`Split`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Halves<'a> {
    pub split: Split<'a>,
}

impl<'a> Halves<'a> {
    /// Name scope rewritten in engine syntax.
    pub fn engine(&self) -> String {
        scope_query(self.split.names)
    }

    /// Raw content query (including its prefix), if any.
    pub fn content(&self) -> Option<&'a str> {
        self.split.content
    }

    pub fn layer(&self) -> Layer {
        self.split.layer()
    }

    pub fn is_content(&self) -> bool {
        self.split.is_content()
    }

    /// Content pattern without its prefix.
    pub fn pattern(&self) -> &'a str {
        self.split.pattern()
    }
}

/// Match a case-insensitive content prefix; preserves pattern casing.
fn prefix_of(content: &str) -> Option<(Prefix, &str)> {
    let trimmed = content.trim();
    let lowered = trimmed.to_ascii_lowercase();
    for prefix in CONTENT_PREFIXES {
        if lowered.starts_with(prefix.word) {
            return Some((*prefix, trimmed[prefix.word.len()..].trim()));
        }
    }
    None
}

/// Parse the [`ContentMode`] and trailing pattern of a content query.
pub fn content_mode(content: &str) -> Option<(ContentMode, &str)> {
    prefix_of(content).map(|(prefix, pattern)| (prefix.mode, pattern))
}

/// Canonicalize prefix casing and quote multi-word patterns so the engine reads one unit.
pub fn engine_content(content: &str) -> String {
    let Some((prefix, pattern)) = prefix_of(content) else {
        if content.contains('\n') {
            return alloc::format!(
                "grep:{}",
                quoted_pattern(content.trim(), ContentMode::Literal)
            );
        }
        return String::from(content);
    };
    let mut out = match prefix.mode {
        ContentMode::Fuzzy => String::from("fuzzy:"),
        ContentMode::JsonPath => String::from("jpath:"),
        ContentMode::Fact => String::from("fact:"),
        _ => String::from(prefix.word),
    };
    out.push_str(&quoted_pattern(pattern, prefix.mode));
    out
}

/// Extract the first engine token (unquoted) from a rewritten content query.
pub fn engine_pattern(content: &str) -> &str {
    match prefix_of(content) {
        Some((_, pattern)) => first_word(pattern),
        None => content.trim(),
    }
}

/// Quote multi-word patterns as one wire unit; preserves existing quotes and stops before `|` outside regex/multiline modes so alternation stays outside the
fn quoted_pattern(pattern: &str, mode: ContentMode) -> String {
    if pattern.is_empty() || pattern.contains('"') {
        return String::from(pattern);
    }
    if !pattern.chars().any(char::is_whitespace) {
        return String::from(pattern);
    }
    let (head, tail) = match mode {
        ContentMode::Regex | ContentMode::Multiline | ContentMode::DotAll => (pattern, ""),
        _ => match pattern.split_once('|') {
            Some((before, _)) => {
                let head = before.trim_end();
                let at = head.len();
                (head, &pattern[at..])
            }
            None => (pattern, ""),
        },
    };
    if !head.chars().any(char::is_whitespace) {
        return String::from(pattern);
    }
    let mut out = String::with_capacity(pattern.len() + 2);
    out.push('"');
    out.push_str(head);
    out.push('"');
    out.push_str(tail);
    out
}

/// First whitespace-delimited token (keeping quoted runs intact, stripping outer quotes).
fn first_word(text: &str) -> &str {
    let mut quoted = false;
    let mut end = text.len();
    for (at, ch) in text.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                end = at;
                break;
            }
            _ => {}
        }
    }
    let word = text[..end].trim();
    let word = word.strip_prefix('"').unwrap_or(word);
    word.strip_suffix('"').unwrap_or(word)
}

/// Rewrite the name scope via [`Query::engine_text`] (e.g. `pic:` -> `type:image`).
pub fn scope_query(names: &str) -> String {
    let mut query = Query::new();
    query.set_text(String::from(names));
    query.engine_text()
}

/// Interactive search layer cycled cleanly with `Alt+M` or `>mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMode {
    #[default]
    Names,
    Content,
    Semantic,
    Hybrid,
}

impl SearchMode {
    /// All modes in cycling order.
    pub const ALL: &'static [SearchMode] = &[
        SearchMode::Names,
        SearchMode::Content,
        SearchMode::Semantic,
        SearchMode::Hybrid,
    ];

    /// Canonical settings-file name (`names`, `grep`, `semantic`, `hybrid`).
    pub const fn name(self) -> &'static str {
        match self {
            SearchMode::Names => "names",
            SearchMode::Content => "grep",
            SearchMode::Semantic => "semantic",
            SearchMode::Hybrid => "hybrid",
        }
    }

    /// Parse a case-insensitive mode name.
    pub fn named(word: &str) -> Option<SearchMode> {
        match word.trim().to_ascii_lowercase().as_str() {
            "names" | "name" | "auto" | "global" | "" => Some(SearchMode::Names),
            "grep" | "content" => Some(SearchMode::Content),
            "semantic" | "sem" => Some(SearchMode::Semantic),
            "hybrid" | "hyb" => Some(SearchMode::Hybrid),
            _ => None,
        }
    }

    /// The next mode in the cycle (`Names -> Content -> Semantic -> Hybrid -> Names`).
    pub const fn next(self) -> SearchMode {
        match self {
            SearchMode::Names => SearchMode::Content,
            SearchMode::Content => SearchMode::Semantic,
            SearchMode::Semantic => SearchMode::Hybrid,
            SearchMode::Hybrid => SearchMode::Names,
        }
    }

    /// The query prefix representing this mode, if any.
    pub const fn prefix(self) -> &'static str {
        match self {
            SearchMode::Names => "",
            SearchMode::Content => "grep:",
            SearchMode::Semantic => "sem:",
            SearchMode::Hybrid => "hybrid:",
        }
    }

    /// Short uppercase badge label for compact UI display.
    pub const fn badge(self) -> &'static str {
        match self {
            SearchMode::Names => "NAMES",
            SearchMode::Content => "GREP",
            SearchMode::Semantic => "SEM",
            SearchMode::Hybrid => "HYBRID",
        }
    }

    /// Infer the active mode from a raw query string.
    pub fn of_query(query: &str) -> SearchMode {
        for word in query.split_whitespace() {
            if let Some((mode, _)) = content_mode(word) {
                return match mode {
                    ContentMode::Literal
                    | ContentMode::Regex
                    | ContentMode::Multiline
                    | ContentMode::DotAll
                    | ContentMode::Symbol => SearchMode::Content,
                    ContentMode::Semantic => SearchMode::Semantic,
                    ContentMode::Hybrid | ContentMode::Lexical => SearchMode::Hybrid,
                    ContentMode::Fuzzy | ContentMode::JsonPath | ContentMode::Fact => {
                        SearchMode::Content
                    }
                };
            }
        }
        if Split::of(query).content.is_some() {
            return SearchMode::Content;
        }
        SearchMode::Names
    }

    /// Rewrite a query to carry this mode's prefix (or strip content prefixes for `Names`), preserving any leading name-layer scope filters (e.g.
    pub fn apply_to_query(self, query: &str) -> String {
        let trimmed = query.trim();
        if trimmed.starts_with('>') || trimmed.starts_with('/') {
            return String::from(trimmed);
        }
        let mut scope: alloc::vec::Vec<&str> = alloc::vec::Vec::new();
        let mut body: alloc::vec::Vec<&str> = alloc::vec::Vec::new();
        for word in trimmed.split_whitespace() {
            if let Some((_, rest)) = content_mode(word) {
                if !rest.is_empty() {
                    body.push(rest);
                }
            } else if is_scope_filter_word(word) && body.is_empty() {
                scope.push(word);
            } else {
                body.push(word);
            }
        }
        let prefix = self.prefix();
        let mut out = scope.join(" ");
        let terms = body.join(" ");
        if prefix.is_empty() {
            if !terms.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&terms);
            }
            return out;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(prefix);
        out.push_str(&terms);
        out
    }
}

pub(crate) fn is_scope_filter_word(word: &str) -> bool {
    let Some((prefix, _)) = word.split_once(':') else {
        return false;
    };
    matches!(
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
            | "mtime"
            | "re"
            | "cloud"
            | "attr"
            | "depth"
            | "sort"
            | "links"
            | "symlinks"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn a_plain_query_is_all_names() {
        let split = Split::of("invoice");
        assert_eq!(split.layer(), Layer::Names);
        assert_eq!(split.names, "invoice");
        assert_eq!(split.content, None);
    }

    #[test]
    fn a_prefix_with_nothing_before_it_is_the_whole_tree() {
        let split = Split::of("grep:total");
        assert_eq!(split.layer(), Layer::Content);
        assert_eq!(split.names, "");
        assert_eq!(split.pattern(), "total");
        assert_eq!(split.content, Some("grep:total"));
    }

    #[test]
    fn what_comes_before_the_prefix_is_the_scope() {
        let split = Split::of("invoice grep:total");
        assert_eq!(split.layer(), Layer::Content);
        assert_eq!(split.names, "invoice");
        assert_eq!(split.pattern(), "total");
        assert_eq!(split.content, Some("grep:total"));
    }

    #[test]
    fn the_content_prefixes_are_the_engines_own() {
        assert_eq!(Split::of("regex:^inv").pattern(), "^inv");
        assert_eq!(Split::of("sym:foo").pattern(), "foo");
        assert_eq!(Split::of("content:total").pattern(), "total");
        assert_eq!(Split::of("invoice regex:^inv").names, "invoice");
    }

    #[test]
    fn search_mode_apply_to_query_preserves_scope_filters_and_commands() {
        assert_eq!(
            SearchMode::Content.apply_to_query("ext:rs main"),
            "ext:rs grep:main"
        );
        assert_eq!(
            SearchMode::Semantic.apply_to_query("ext:rs grep:main"),
            "ext:rs sem:main"
        );
        assert_eq!(
            SearchMode::Names.apply_to_query("ext:rs sem:main"),
            "ext:rs main"
        );
        assert_eq!(SearchMode::Content.apply_to_query(">mode"), ">mode");
        assert_eq!(SearchMode::Content.apply_to_query("/mode"), "/mode");
    }

    #[test]
    fn both_spellings_of_the_prefix_are_the_same_layer() {
        assert_eq!(Split::of("content:total").pattern(), "total");
        assert_eq!(Split::of("invoice content:total").names, "invoice");
    }

    #[test]
    fn the_prefix_is_read_the_way_a_person_types_it() {
        assert_eq!(Split::of("Grep:total").pattern(), "total");
        assert_eq!(Split::of("CONTENT:total").pattern(), "total");
    }

    #[test]
    fn a_prefix_with_nothing_after_it_is_a_question_not_asked_yet() {
        let split = Split::of("grep:");
        assert_eq!(split.layer(), Layer::Content);
        assert_eq!(split.pattern(), "");
        assert_eq!(split.names, "");
    }

    #[test]
    fn the_space_around_the_prefix_is_not_part_of_it() {
        let split = Split::of("  invoice   grep:  total  ");
        assert_eq!(split.names, "invoice");
        assert_eq!(split.pattern(), "total");
    }

    #[test]
    fn the_split_is_at_the_leftmost_prefix() {
        let split = Split::of("sym:foo grep:bar");
        assert_eq!(split.layer(), Layer::Content);
        assert_eq!(split.names, "", "nothing is in front of the prefix");
        assert_eq!(split.content, Some("sym:foo grep:bar"));
        assert_eq!(split.pattern(), "foo grep:bar");
    }

    #[test]
    fn the_order_of_the_words_does_not_choose_the_prefix() {
        let split = Split::of("grep:bar sym:foo");
        assert_eq!(split.names, "");
        assert_eq!(split.content, Some("grep:bar sym:foo"));
        assert_eq!(split.pattern(), "bar sym:foo");
    }

    #[test]
    fn a_prefix_on_the_right_is_part_of_the_pattern() {
        let split = Split::of("invoice grep:total sym:foo");
        assert_eq!(split.names, "invoice");
        assert_eq!(split.content, Some("grep:total sym:foo"));
    }

    #[test]
    fn the_leftmost_prefix_is_read_the_way_a_person_types_it() {
        let split = Split::of("Sym:foo Grep:bar");
        assert_eq!(split.names, "");
        assert_eq!(split.content, Some("Sym:foo Grep:bar"));
        assert_eq!(split.pattern(), "foo Grep:bar");
    }

    #[test]
    fn a_word_that_merely_starts_like_the_prefix_is_not_the_prefix() {
        let split = Split::of("grepx:total");
        assert_eq!(split.layer(), Layer::Names);
        assert_eq!(split.names, "grepx:total");
        let split = Split::of("contents:total");
        assert_eq!(split.layer(), Layer::Names);
    }

    #[test]
    fn the_short_filters_stay_in_the_name_part() {
        let split = Split::of("pic: grep:total");
        assert_eq!(split.names, "pic:");
        assert_eq!(split.pattern(), "total");
    }

    #[test]
    fn an_accented_first_character_does_not_panic() {
        let split = Split::of("ção");
        assert_eq!(split.layer(), Layer::Names);
        assert_eq!(split.names, "ção");
    }

    #[test]
    fn the_two_halves_are_the_engine_and_the_content() {
        let halves = Halves {
            split: Split::of("pic: invoice grep:total"),
        };
        assert_eq!(halves.engine(), "type:image invoice");
        assert_eq!(halves.content(), Some("grep:total"));
        assert_eq!(halves.layer(), Layer::Content);
        assert!(halves.is_content());
        assert_eq!(halves.pattern(), "total");
    }

    #[test]
    fn the_scope_is_the_engines_query() {
        assert_eq!(scope_query("pic:"), "type:image".to_string());
        assert_eq!(scope_query("doc: invoice"), "type:doc invoice".to_string());
        assert_eq!(scope_query("folder:2024"), "type:dir 2024".to_string());
        assert_eq!(scope_query("invoice"), "invoice".to_string());
    }

    #[test]
    fn the_scope_of_a_content_query_is_a_query_the_engine_accepts() {
        let split = Split::of("pic: grep:total");
        assert_eq!(split.names, "pic:");
        assert_eq!(scope_query(split.names), "type:image");
    }

    #[test]
    fn every_content_prefix_has_a_mode() {
        for prefix in CONTENT_PREFIXES {
            assert!(
                content_mode(prefix.word).is_some(),
                "{} has no mode",
                prefix.word
            );
        }
    }

    #[test]
    fn the_content_prefixes_and_what_they_ask_for() {
        assert_eq!(
            content_mode("grep:total"),
            Some((ContentMode::Literal, "total"))
        );
        assert_eq!(
            content_mode("content:total"),
            Some((ContentMode::Literal, "total"))
        );
        assert_eq!(
            content_mode("regex:^inv"),
            Some((ContentMode::Regex, "^inv"))
        );
        assert_eq!(content_mode("sym:foo"), Some((ContentMode::Symbol, "foo")));
    }

    #[test]
    fn grep_and_content_are_the_same_mode() {
        assert_eq!(
            content_mode("grep:total").map(|(mode, _)| mode),
            Some(ContentMode::Literal)
        );
        assert_eq!(
            content_mode("content:total").map(|(mode, _)| mode),
            content_mode("grep:total").map(|(mode, _)| mode)
        );
    }

    #[test]
    fn a_symbol_is_a_mode_of_its_own() {
        assert_eq!(
            content_mode("sym:total"),
            Some((ContentMode::Symbol, "total"))
        );
    }

    #[test]
    fn the_mode_is_read_the_way_a_person_types_it() {
        assert_eq!(
            content_mode("Grep:total"),
            Some((ContentMode::Literal, "total"))
        );
        assert_eq!(
            content_mode("CONTENT:total"),
            Some((ContentMode::Literal, "total"))
        );
        assert_eq!(
            content_mode("REGEX:^inv"),
            Some((ContentMode::Regex, "^inv"))
        );
        assert_eq!(content_mode("Sym:foo"), Some((ContentMode::Symbol, "foo")));
        assert_eq!(
            content_mode(r"multiline:alpha\nbeta"),
            Some((ContentMode::Multiline, r"alpha\nbeta"))
        );
        assert_eq!(
            content_mode(r"ml:alpha\nbeta"),
            Some((ContentMode::Multiline, r"alpha\nbeta"))
        );
        assert_eq!(
            content_mode("multiline-dotall:alpha.*beta"),
            Some((ContentMode::DotAll, "alpha.*beta"))
        );
        let split = Split::of("in:src multiline:alpha.*beta");
        assert_eq!(split.names, "in:src");
        assert_eq!(split.content, Some("multiline:alpha.*beta"));
        assert_eq!(
            SearchMode::of_query("multiline-dotall:alpha.*beta"),
            SearchMode::Content
        );
        assert_eq!(
            content_mode("grep:Total"),
            Some((ContentMode::Literal, "Total"))
        );
    }

    #[test]
    fn a_word_that_merely_starts_like_a_prefix_is_not_one() {
        assert_eq!(content_mode("grepx:total"), None);
        assert_eq!(content_mode("contents:total"), None);
        assert_eq!(content_mode("invoice"), None);
        assert_eq!(content_mode(""), None);
    }

    #[test]
    fn the_pattern_agrees_with_the_mode() {
        for (query, names, pattern) in [
            ("grep:total", "", "total"),
            ("content:total", "", "total"),
            ("regex:^inv", "", "^inv"),
            ("sym:foo", "", "foo"),
            ("Grep:Total", "", "Total"),
            ("invoice grep:total", "invoice", "total"),
        ] {
            let split = Split::of(query);
            assert_eq!(split.names, names, "{query}");
            let content = split.content.expect("the query carries a prefix");
            let (_, from_the_mode) = content_mode(content).expect("the content carries a mode");
            assert_eq!(split.pattern(), pattern, "{query}");
            assert_eq!(split.pattern(), from_the_mode, "{query}");
        }
    }

    #[test]
    fn the_prefix_on_the_wire_is_the_engines_own() {
        assert_eq!(engine_content("Grep:total"), "grep:total");
        assert_eq!(engine_content("grep:total"), "grep:total");
        assert_eq!(engine_content("Grep:total"), engine_content("grep:total"));
        assert_eq!(engine_content("CONTENT:total"), "content:total");
        assert_eq!(engine_content("REGEX:^inv"), "regex:^inv");
        assert_eq!(engine_content("Sym:foo"), "sym:foo");
        assert_eq!(engine_content("invoice"), "invoice");
    }

    #[test]
    fn the_pattern_goes_on_the_wire_as_one_unit() {
        assert_eq!(engine_content("grep:total due"), "grep:\"total due\"");
        assert_eq!(engine_content("grep:\"total due\""), "grep:\"total due\"");
        assert_eq!(
            engine_content("grep:\"total due\" extra"),
            "grep:\"total due\" extra"
        );
        assert_eq!(engine_content("grep:total"), "grep:total");
        assert_eq!(engine_content("grep:Total due"), "grep:\"Total due\"");
    }

    #[test]
    fn the_pattern_the_engine_reads_is_the_whole_phrase() {
        assert_eq!(engine_pattern("grep:\"total due\""), "total due");
        assert_eq!(engine_pattern("grep:total due"), "total");
        assert_eq!(engine_pattern("grep:total"), "total");
        assert_eq!(engine_pattern("grep:\"Total due\""), "Total due");
    }

    #[test]
    fn the_daemon_and_the_byte_grep_read_the_same_rewritten_string() {
        let rewritten = engine_content("grep:total due");
        assert_eq!(rewritten, "grep:\"total due\"");
        assert_eq!(engine_pattern(&rewritten), "total due");
    }

    #[test]
    fn the_alternative_separator_keeps_its_own_meaning() {
        assert_eq!(
            engine_content("grep:total due | doc:x"),
            "grep:\"total due\" | doc:x"
        );
        assert_eq!(engine_content("regex:a|b"), "regex:a|b");
        assert_eq!(engine_content("regex:a b|c"), "regex:\"a b|c\"");
    }

    #[test]
    fn search_mode_cycles_and_rewrites_queries() {
        let mut mode = SearchMode::of_query("report 2026");
        assert_eq!(mode, SearchMode::Names);
        assert_eq!(mode.badge(), "NAMES");

        mode = mode.next();
        assert_eq!(mode, SearchMode::Content);
        let q = mode.apply_to_query("report");
        assert_eq!(q, "grep:report");
        assert_eq!(SearchMode::of_query(&q), SearchMode::Content);

        mode = mode.next();
        assert_eq!(mode, SearchMode::Semantic);
        let q = mode.apply_to_query(&q);
        assert_eq!(q, "sem:report");
        assert_eq!(SearchMode::of_query(&q), SearchMode::Semantic);

        mode = mode.next();
        assert_eq!(mode, SearchMode::Hybrid);
        let q = mode.apply_to_query(&q);
        assert_eq!(q, "hybrid:report");
        assert_eq!(SearchMode::of_query(&q), SearchMode::Hybrid);

        mode = mode.next();
        assert_eq!(mode, SearchMode::Names);
        assert_eq!(mode.apply_to_query(&q), "report");
        assert_eq!(SearchMode::Content.apply_to_query(""), "grep:");
    }

    #[test]
    fn literal_newlines_auto_activate_and_quote_multiline_content_queries() {
        let bare = Split::of("alpha\nbeta");
        assert_eq!(bare.names, "");
        assert_eq!(bare.content, Some("alpha\nbeta"));
        assert_eq!(engine_content("alpha\nbeta"), "grep:\"alpha\nbeta\"");
        assert_eq!(SearchMode::of_query("alpha\nbeta"), SearchMode::Content);

        let ml = Split::of("in:src multiline:alpha\nbeta");
        assert_eq!(ml.names, "in:src");
        assert_eq!(ml.content, Some("multiline:alpha\nbeta"));
        assert_eq!(
            engine_content("multiline:alpha\nbeta"),
            "multiline:\"alpha\nbeta\""
        );
        assert_eq!(engine_content("regex:alpha\nbeta"), "regex:\"alpha\nbeta\"");
        assert_eq!(engine_content("grep:alpha\nbeta"), "grep:\"alpha\nbeta\"");
    }

    #[test]
    fn fuzzy_jpath_and_fact_prefixes_split_and_canonicalize() {
        let fz = Split::of("in:src fz:autenticacao");
        assert_eq!(fz.names, "in:src");
        assert_eq!(fz.content, Some("fz:autenticacao"));
        assert_eq!(engine_content("fz:autenticacao"), "fuzzy:autenticacao");

        let jp = Split::of("jpath:$.users[*].role admin");
        assert_eq!(jp.content, Some("jpath:$.users[*].role admin"));
        assert_eq!(
            engine_content("jpath:$.users[*].role admin"),
            "jpath:\"$.users[*].role admin\""
        );

        let fc = Split::of("fact:ext:json -- token");
        assert_eq!(fc.content, Some("fact:ext:json -- token"));
        assert_eq!(
            engine_content("fact:ext:json -- token"),
            "fact:\"ext:json -- token\""
        );
    }
}
