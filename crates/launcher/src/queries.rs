// SPDX-License-Identifier: AGPL-3.0-only

//! The queries the user used before.
//!
//! A launcher is typed into a hundred times a day, and a good part of
//! what is typed into it was typed into it yesterday: the same report,
//! the same folder, the same filter. The daemon remembers what was
//! **opened** (`crate::usage`) and ranks by it; this remembers what was
//! **asked**, so that the field can be filled from it with two keys.
//!
//! The rule is the shell's, because it is the one every user already
//! knows:
//!
//! - a query is kept when its answer was **used** — a result of it was
//!   opened — and not when it was merely typed; a field that remembers
//!   every half word is a history nobody can walk;
//!
//! - the newest is the last, and a query asked again moves to the end:
//!   there is one of each, and `Ctrl+Up` never walks through the same
//!   line five times;
//!
//! - `Ctrl+Up` walks back through the queries, `Ctrl+Down` walks forward,
//!   and past the newest the field goes back to **what the user was
//!   typing** when the walk began: the half-typed query is not lost for
//!   having looked at the history;
//!
//! - the walk ends the moment the field stops showing the entry the walk
//!   put there: a letter typed over a recalled query is a new query, and
//!   the next `Ctrl+Up` starts from it.
//!
//! The file the queries live in is the binary's business (`mru` keeps it
//! beside the usage history). This module is the list and the walk, and it
//! touches no machine.

use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

use crate::commands;

/// How many queries the history keeps.
///
/// Two hundred is more than a month of distinct searches for anybody, and
/// it is a file of a few kilobytes: the whole of it is read when the
/// launcher starts and written when a query is used.
pub const MAX_QUERIES: usize = 200;

/// The longest query the history keeps, in characters.
///
/// A longer line is a paste and not a query anybody recalls: it would not
/// fit the field, and it would push two hundred real ones out.
pub const MAX_CHARS: usize = 200;

/// The queries the user used, the oldest first, and the walk through them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Queries {
    /// The queries, the oldest first: the newest is the last.
    entries: Vec<String>,
    /// Where the walk is.
    ///
    /// Zero is off the end: nothing is recalled. One is the newest query,
    /// two the one before it.
    at: usize,
    /// What the field held when the walk began.
    ///
    /// It is what the field goes back to when the walk comes past the
    /// newest, and it is empty when there is no walk.
    draft: String,
}

impl Queries {
    /// A history with nothing in it.
    pub fn new() -> Queries {
        Queries {
            entries: Vec::new(),
            at: 0,
            draft: String::new(),
        }
    }

    /// The queries, the oldest first.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// How many queries there are.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no query was ever kept.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether a query is one the history keeps.
    ///
    /// Nothing, a `>`-line and a paste are not. A command line is the
    /// launcher's own and never a question: recalling `>copy` into the
    /// field would run a command on whatever row is selected.
    pub fn keeps(query: &str) -> bool {
        let query = query.trim();
        !query.is_empty()
            && query.chars().count() <= MAX_CHARS
            && !query.chars().any(char::is_control)
            && !commands::is_command(query)
    }

    /// Add a query the user used, as the newest.
    ///
    /// A query that is already the newest is not moved: it is already
    /// where it would go. One that is further back is taken out of there
    /// first, so the list holds one of each. The oldest is forgotten when
    /// the list is full.
    ///
    /// False when nothing changed: the query is not one the history
    /// keeps, or it was already the newest. The caller writes the file
    /// only when something did.
    pub fn record(&mut self, query: &str) -> bool {
        if !Self::keeps(query) {
            return false;
        }
        let query = query.trim();
        if self.entries.last().is_some_and(|last| last == query) {
            return false;
        }
        self.entries.retain(|kept| kept != query);
        self.entries.push(query.to_string());
        if self.entries.len() > MAX_QUERIES {
            self.entries.remove(0);
        }
        // The walk is over: the list changed under it.
        self.at = 0;
        self.draft.clear();
        true
    }

    /// The queries a store gave, as the list.
    ///
    /// The store is read once, when the launcher starts. Its lines are
    /// taken in the order they are written — the oldest first — and each
    /// goes through [`Queries::record`], so a file with two of one query
    /// or a line that is not a query is the list any other way would have
    /// been.
    pub fn load<'a>(lines: impl IntoIterator<Item = &'a str>) -> Queries {
        let mut queries = Queries::new();
        for line in lines {
            queries.record(line);
        }
        queries
    }

    /// Whether a walk is under way.
    pub fn walking(&self) -> bool {
        self.at > 0
    }

    /// The query before the one on the field (`Ctrl+Up`), or `None` when
    /// there is none older.
    ///
    /// `field` is what the field holds now. A walk that is under way and a
    /// field that no longer shows the entry the walk put there is a walk
    /// the user ended by typing: it starts again from the field.
    pub fn older(&mut self, field: &str) -> Option<String> {
        self.settle(field);
        if self.at == 0 {
            // The walk begins: the field is what it goes back to.
            self.draft.clear();
            self.draft.push_str(field);
        }
        let next = self.at + 1;
        if next > self.entries.len() {
            return None;
        }
        self.at = next;
        Some(self.entries[self.entries.len() - next].clone())
    }

    /// The query after the one on the field (`Ctrl+Down`).
    ///
    /// Past the newest the field goes back to what it held when the walk
    /// began, and the walk ends. `None` when there is no walk: the newest
    /// is the field's own, and there is nothing newer to recall.
    pub fn newer(&mut self, field: &str) -> Option<String> {
        self.settle(field);
        match self.at {
            0 => None,
            1 => {
                self.at = 0;
                Some(core::mem::take(&mut self.draft))
            }
            _ => {
                self.at -= 1;
                Some(self.entries[self.entries.len() - self.at].clone())
            }
        }
    }

    /// End the walk when the field has moved on from it.
    fn settle(&mut self, field: &str) {
        let recalled = self
            .entries
            .get(self.entries.len().saturating_sub(self.at))
            .map(String::as_str);
        if self.at > 0 && recalled != Some(field) {
            self.at = 0;
            self.draft.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The queries as the words the tests spell them with.
    fn said(history: &Queries) -> Vec<&str> {
        history.entries().iter().map(String::as_str).collect()
    }

    fn walked(queries: &[&str], draft: &str, keys: &[bool]) -> Vec<String> {
        // `true` in `keys` is Ctrl+Up and `false` is Ctrl+Down. The field
        // is whatever the last key recalled, the way the window's is.
        let mut history = Queries::load(queries.iter().copied());
        let mut field = draft.to_string();
        let mut seen = Vec::new();
        for older in keys {
            let recalled = if *older {
                history.older(&field)
            } else {
                history.newer(&field)
            };
            if let Some(text) = recalled {
                field = text;
            }
            seen.push(field.clone());
        }
        seen
    }

    /// A query is kept when it is used, once, as the newest.
    #[test]
    fn a_query_is_kept_once_as_the_newest() {
        let mut history = Queries::new();
        assert!(history.is_empty());
        assert!(history.record("invoice"));
        assert!(history.record("pic: holiday"));
        assert!(
            history.record("invoice"),
            "a query asked again is the newest"
        );
        assert_eq!(said(&history), ["pic: holiday", "invoice"]);
        assert!(!history.record("invoice"), "and it is already there");
        assert_eq!(history.len(), 2);
    }

    /// Nothing, a command line and a paste are not kept.
    #[test]
    fn nothing_a_command_and_a_paste_are_not_kept() {
        let mut history = Queries::new();
        assert!(!history.record(""), "nothing");
        assert!(!history.record("   "), "spaces are nothing");
        assert!(!history.record(">copy"), "a command is not a question");
        assert!(!history.record(">"), "nor a prefix being typed");
        assert!(
            !history.record("a\nb"),
            "a line break is two lines in the store"
        );
        assert!(
            !history.record(&"x".repeat(MAX_CHARS + 1)),
            "a paste is not a query anybody recalls"
        );
        assert!(history.is_empty());
        // And the longest query that fits is kept, whole.
        assert!(history.record(&"x".repeat(MAX_CHARS)));
        assert_eq!(history.len(), 1);
        // The blank around a query is not part of it.
        assert!(history.record("  invoice  "));
        assert_eq!(history.entries()[1], "invoice");
    }

    /// The oldest is forgotten when the history is full.
    #[test]
    fn the_oldest_is_forgotten_when_the_history_is_full() {
        let mut history = Queries::new();
        for i in 0..MAX_QUERIES + 3 {
            assert!(history.record(&alloc::format!("query {i}")));
        }
        assert_eq!(history.len(), MAX_QUERIES);
        assert_eq!(history.entries()[0], "query 3", "the first three went");
        assert_eq!(
            history.entries().last().map(String::as_str),
            Some(&*alloc::format!("query {}", MAX_QUERIES + 2))
        );
    }

    /// Ctrl+Up walks back through the queries, the newest first.
    #[test]
    fn ctrl_up_walks_back_through_the_queries() {
        let seen = walked(&["one", "two", "three"], "", &[true, true, true, true]);
        assert_eq!(
            seen,
            ["three", "two", "one", "one"],
            "and it stops at the oldest"
        );
    }

    /// Ctrl+Down comes back, and past the newest the field is what the
    /// user was typing when the walk began.
    #[test]
    fn past_the_newest_the_field_is_what_the_user_was_typing() {
        let seen = walked(
            &["one", "two", "three"],
            "inv",
            &[true, true, true, false, false, false, false],
        );
        assert_eq!(seen, ["three", "two", "one", "two", "three", "inv", "inv"]);
    }

    /// With no walk under way Ctrl+Down does nothing.
    #[test]
    fn ctrl_down_does_nothing_without_a_walk() {
        let mut history = Queries::load(["one"]);
        assert_eq!(history.newer("one"), None, "the field is its own");
        assert!(!history.walking());
    }

    /// A letter typed over a recalled query ends the walk, and the next
    /// Ctrl+Up starts from what the field holds now.
    #[test]
    fn typing_over_a_recalled_query_ends_the_walk() {
        let mut history = Queries::load(["one", "two"]);
        assert_eq!(history.older("inv").as_deref(), Some("two"));
        assert!(history.walking());
        // The user types over it.
        assert_eq!(
            history.older("tw").as_deref(),
            Some("two"),
            "the walk starts again at the newest"
        );
        assert_eq!(
            history.newer("two").as_deref(),
            Some("tw"),
            "and the draft is what was typed"
        );
        assert!(!history.walking());
    }

    /// A query used while a walk is under way ends the walk.
    #[test]
    fn a_query_used_ends_the_walk() {
        let mut history = Queries::load(["one", "two"]);
        assert_eq!(history.older("").as_deref(), Some("two"));
        assert!(history.record("three"));
        assert!(!history.walking());
        assert_eq!(
            history.newer("three"),
            None,
            "there is no walk to come back along"
        );
    }

    /// An empty history recalls nothing and keeps the field as it is.
    #[test]
    fn an_empty_history_recalls_nothing() {
        let mut history = Queries::new();
        assert_eq!(history.older("inv"), None);
        assert!(!history.walking());
    }

    /// A draft that is the newest query still walks on from it: the first
    /// Ctrl+Up changes nothing on the screen, and the second gives the one
    /// before.
    ///
    /// The walk is the list's and the text is the field's: a key that
    /// recalls the very text that is on the field is a key that moved the
    /// walk and nothing else.
    #[test]
    fn a_draft_that_is_the_newest_still_walks_on() {
        let mut history = Queries::load(["one", "two"]);
        assert_eq!(history.older("two").as_deref(), Some("two"));
        assert_eq!(history.older("two").as_deref(), Some("one"));
    }

    /// A store is read in its own order, and a line that is not a query
    /// is not one.
    ///
    /// The store's own header is the binary's to take off (`mru`); what
    /// is handed here is what the store says, oldest first.
    #[test]
    fn a_store_is_read_oldest_first_and_skips_what_is_not_a_query() {
        let history = Queries::load(["one", "", ">copy", "two", "one"]);
        assert_eq!(
            said(&history),
            ["two", "one"],
            "the second `one` moved to the end"
        );
    }
}
