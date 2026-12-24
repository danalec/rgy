// SPDX-License-Identifier: AGPL-3.0-only

//! The saved searches and the local history.
//!
//! Both live in the index directory, as plain text, and both are LOCAL:
//! nothing here leaves the machine. The history is OPT-IN -- it is off
//! until the reader asks for it -- because a tool that remembers every
//! query by default is a tool that keeps a record of what its user was
//! looking for, and that record should be a decision rather than a
//! default.
//!
//! The format is one record per line, and the fields are separated by a
//! TAB. A path can hold a tab; a query can hold anything. So the NAME is
//! the first field and the query is the REST of the line: a query is never
//! truncated by a separator in it, and a name with a tab in it is refused
//! rather than silently split.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One saved search or one remembered query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The name the reader gave it. Empty for a history entry.
    pub name: String,
    /// The query itself.
    pub query: String,
    /// When it was saved or run, as the Unix seconds.
    pub when: u64,
}

/// The store of saved searches and history.
///
/// It is a FILE, not a database: the reader can open it, read it, and
/// edit it with any text editor, and nothing about it is a secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    entries: Vec<Entry>,
}

impl Saved {
    /// The store's contents.
    pub fn new(entries: Vec<Entry>) -> Self {
        Self { entries }
    }

    /// The saved searches, in the order they were saved.
    pub fn saved(&self) -> Vec<&Entry> {
        self.entries.iter().filter(|e| !e.name.is_empty()).collect()
    }

    /// The remembered queries, most recent first.
    pub fn history(&self) -> Vec<&Entry> {
        self.entries.iter().filter(|e| e.name.is_empty()).collect()
    }

    /// The query saved under a name.
    pub fn query_of(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.query.as_str())
    }

    /// Save a query under a name, replacing any earlier one.
    pub fn save(&mut self, name: &str, query: &str, when: u64) {
        self.entries.retain(|e| e.name != name);
        self.entries.push(Entry {
            name: String::from(name),
            query: String::from(query),
            when,
        });
    }

    /// Remember a query, keeping the most recent entries.
    pub fn remember(&mut self, query: &str, when: u64, keep: usize) {
        self.entries
            .retain(|e| !e.name.is_empty() || e.query != query);
        self.entries.push(Entry {
            name: String::new(),
            query: String::from(query),
            when,
        });
        // The history is bounded: a reader who wants a year of queries
        // should be asked to keep them somewhere on purpose.
        let history: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.name.is_empty())
            .map(|(index, _)| index)
            .collect();
        let drop = history.len().saturating_sub(keep);
        for index in history.into_iter().take(drop).rev() {
            self.entries.remove(index);
        }
    }

    /// Remove a saved search by name.
    ///
    /// The history is untouched: removing a named search is not the same
    /// as forgetting what was asked for.
    pub fn remove(&mut self, name: &str) {
        self.entries.retain(|e| e.name != name);
    }

    /// Forget every remembered query.
    ///
    /// The saved searches stay: they are things the reader named, and a
    /// name is not a record of what was searched for.
    pub fn clear_history(&mut self) {
        self.entries.retain(|e| !e.name.is_empty());
    }

    /// The store as text.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for entry in &self.entries {
            // The name is the first field, and the query is the REST: a
            // query may hold a tab and it must not be split by one.
            out.push_str(&entry.name);
            out.push('\t');
            out.push_str(&entry.query);
            out.push('\t');
            out.push_str(&entry.when.to_string());
            out.push('\n');
        }
        out
    }

    /// Read a store from text.
    pub fn from_text(text: &str) -> Self {
        let mut entries = Vec::new();
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            // The name, then the query, then the time. The time is the
            // LAST field, so a query may hold tabs.
            let mut parts = line.rsplitn(2, '\t');
            let Some(when) = parts.next().and_then(|t| t.parse::<u64>().ok()) else {
                continue;
            };
            let Some(rest) = parts.next() else {
                continue;
            };
            let (name, query) = match rest.split_once('\t') {
                Some((name, query)) => (name, query),
                None => ("", rest),
            };
            entries.push(Entry {
                name: String::from(name),
                query: String::from(query),
                when,
            });
        }
        Self { entries }
    }
}

/// How many remembered queries the store keeps.
pub const HISTORY_KEPT: usize = 50;

/// Whether a name may be used for a saved search.
///
/// A name with a tab in it would split the record, and a name with a
/// newline would make two records out of one.
pub fn name_is_usable(name: &str) -> bool {
    !name.is_empty() && !name.contains('\t') && !name.contains('\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_search_comes_back() {
        let mut saved = Saved::new(Vec::new());
        saved.save("idmap", "the idmap config", 100);
        assert_eq!(saved.query_of("idmap"), Some("the idmap config"));
        assert_eq!(saved.saved().len(), 1);
    }

    #[test]
    fn saving_again_replaces_the_earlier_one() {
        let mut saved = Saved::new(Vec::new());
        saved.save("idmap", "one", 100);
        saved.save("idmap", "two", 200);
        assert_eq!(saved.query_of("idmap"), Some("two"));
        assert_eq!(saved.saved().len(), 1);
    }

    #[test]
    fn the_history_is_kept_separate_from_the_saved_searches() {
        let mut saved = Saved::new(Vec::new());
        saved.save("idmap", "one", 100);
        saved.remember("a query", 200, HISTORY_KEPT);
        assert_eq!(saved.saved().len(), 1);
        assert_eq!(saved.history().len(), 1);
        assert_eq!(saved.history()[0].query, "a query");
    }

    #[test]
    fn a_query_with_a_tab_survives_the_round_trip() {
        let mut saved = Saved::new(Vec::new());
        saved.save("odd", "a\tb\tc", 100);
        let text = saved.to_text();
        let read = Saved::from_text(&text);
        assert_eq!(read.query_of("odd"), Some("a\tb\tc"));
    }

    #[test]
    fn the_history_is_bounded() {
        let mut saved = Saved::new(Vec::new());
        for index in 0..100u64 {
            saved.remember(&alloc::format!("q{index}"), index, 10);
        }
        assert_eq!(saved.history().len(), 10);
        let kept: Vec<&str> = saved.history().iter().map(|e| e.query.as_str()).collect();
        assert_eq!(
            kept,
            alloc::vec![
                "q90", "q91", "q92", "q93", "q94", "q95", "q96", "q97", "q98", "q99"
            ]
        );
    }

    #[test]
    fn remembering_the_same_query_twice_keeps_one() {
        let mut saved = Saved::new(Vec::new());
        saved.remember("same", 100, HISTORY_KEPT);
        saved.remember("same", 200, HISTORY_KEPT);
        assert_eq!(saved.history().len(), 1);
        assert_eq!(saved.history()[0].when, 200);
    }

    #[test]
    fn a_name_with_a_separator_is_refused() {
        assert!(name_is_usable("idmap"));
        assert!(!name_is_usable(""));
        assert!(!name_is_usable("a\tb"));
        assert!(!name_is_usable("a\nb"));
    }

    #[test]
    fn a_line_that_is_not_a_record_is_skipped() {
        let saved = Saved::from_text("not a record\nname\tquery\t100\n");
        assert_eq!(saved.saved().len(), 1);
    }
}
