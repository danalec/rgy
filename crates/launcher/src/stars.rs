// SPDX-License-Identifier: AGPL-3.0-only

//! The files the user starred, and what that does to the order.
//!
//! A star is the user saying "this one, always": the file they keep coming
//! back to, the one a search should not make them hunt for. It is the
//! history's ([`crate::usage`]) stronger sibling — the history is a hint
//! that moves a result up three places, and a star is a decision that puts
//! it first.
//!
//! # The policy
//!
//! * A starred result the engine returned comes **first**, and the starred
//!   ones keep the engine's order among themselves. Everything else keeps
//!   the order it had.
//! * A starred file the question did **not** match is not in the answer at
//!   all. A search is a search: a star that showed a file nobody asked for
//!   would be a second question answering itself.
//! * The star is not a score. The engine's ranking is still the ranking
//!   under it, and a star never makes a result that is not there appear.
//!
//! # Where it lives
//!
//! The set is a value, and the file that carries it is the binary's
//! business: this crate does not touch the machine, exactly as the history
//! does not.

use alloc::collections::BTreeSet;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::source::Answer;

/// The paths the user starred, in the order they were starred.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stars {
    /// The starred paths, as the platform spells them. The same spelling
    /// the rows carry, so a row and its star are one path.
    paths: Vec<String>,
}

impl Stars {
    /// No stars: a machine where nobody has starred anything.
    pub fn new() -> Stars {
        Stars::default()
    }

    /// Whether nothing is starred.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// How many files are starred.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// The starred paths, in the order they were starred.
    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    /// Whether a path is starred.
    pub fn contains(&self, path: &str) -> bool {
        self.paths.iter().any(|starred| starred == path)
    }

    /// Borrowed set view for `O(N log S)` membership checks over large result lists.
    pub fn as_set(&self) -> BTreeSet<&str> {
        self.paths.iter().map(String::as_str).collect()
    }

    /// Star a path, and say whether it was not starred before.
    ///
    /// A path that is already starred stays where it is: the order is the
    /// order they were starred in, and a second star changes nothing.
    pub fn add(&mut self, path: &str) -> bool {
        if self.contains(path) {
            return false;
        }
        self.paths.push(path.to_string());
        true
    }

    /// Take a star away, and say whether it was there.
    pub fn remove(&mut self, path: &str) -> bool {
        let before = self.paths.len();
        self.paths.retain(|starred| starred != path);
        self.paths.len() != before
    }

    /// Star a path or take the star away, and say which it is now.
    pub fn toggle(&mut self, path: &str) -> bool {
        if self.remove(path) {
            false
        } else {
            self.add(path);
            true
        }
    }

    /// The answer with the starred results first.
    ///
    /// The four vectors of an [`Answer`] describe one list, so they are
    /// permuted together: a row whose path moved without its span would be a
    /// row that highlights the wrong characters.
    pub fn reorder(&self, mut answer: Answer) -> Answer {
        let n = answer.len();
        if self.is_empty() || n < 2 {
            return answer;
        }
        let set = self.as_set();
        let mut starred = Vec::new();
        let mut rest = Vec::with_capacity(n);
        for (index, path) in answer.paths.iter().enumerate() {
            if set.contains(path.as_str()) {
                starred.push(index);
            } else {
                rest.push(index);
            }
        }
        if starred.is_empty() || starred.len() == n {
            return answer;
        }
        starred.extend(rest);
        let mut src_paths = core::mem::take(&mut answer.paths);
        let mut src_spans = core::mem::take(&mut answer.spans);
        let mut src_contexts = core::mem::take(&mut answer.contexts);
        let src_lines = core::mem::take(&mut answer.lines);
        let src_folders = core::mem::take(&mut answer.folders);
        let src_clouds = core::mem::take(&mut answer.clouds);

        let has_spans = !src_spans.is_empty();
        let has_contexts = !src_contexts.is_empty();
        let has_lines = !src_lines.is_empty();
        let has_folders = !src_folders.is_empty();
        let has_clouds = !src_clouds.is_empty();
        let mut out = Answer {
            paths: Vec::with_capacity(n),
            spans: Vec::with_capacity(src_spans.len()),
            contexts: Vec::with_capacity(src_contexts.len()),
            lines: Vec::with_capacity(src_lines.len()),
            folders: Vec::with_capacity(src_folders.len()),
            clouds: Vec::with_capacity(src_clouds.len()),
            partial: answer.partial,
        };
        for index in starred {
            out.paths.push(core::mem::take(&mut src_paths[index]));
            if has_spans {
                out.spans.push(
                    src_spans
                        .get_mut(index)
                        .map(core::mem::take)
                        .unwrap_or_default(),
                );
            }
            if has_contexts {
                out.contexts.push(
                    src_contexts
                        .get_mut(index)
                        .map(core::mem::take)
                        .unwrap_or_default(),
                );
            }
            if has_lines {
                out.lines.push(src_lines.get(index).copied().unwrap_or(0));
            }
            if has_folders {
                out.folders
                    .push(src_folders.get(index).copied().unwrap_or(false));
            }
            if has_clouds {
                out.clouds
                    .push(src_clouds.get(index).copied().unwrap_or(false));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    fn answer(paths: &[&str]) -> Answer {
        let mut answer = Answer::empty();
        for (index, path) in paths.iter().enumerate() {
            answer.paths.push(path.to_string());
            answer.spans.push(alloc::vec![index as u32]);
            answer.contexts.push(format!("line {index}"));
            // A line number of its own, so a permutation that dropped it
            // would be visible and not hidden behind a zero.
            answer.lines.push(index as u32 + 100);
            answer.folders.push(false);
            answer.clouds.push(false);
        }
        answer
    }

    /// A star is a decision, and the decision is reversible.
    #[test]
    fn a_star_is_added_and_taken_away() {
        let mut stars = Stars::new();
        assert!(stars.is_empty());
        assert!(stars.add("C:/a/notes.txt"), "the first star is new");
        assert!(!stars.add("C:/a/notes.txt"), "the second changes nothing");
        assert_eq!(stars.len(), 1);
        assert!(stars.contains("C:/a/notes.txt"));
        assert!(!stars.toggle("C:/a/notes.txt"), "toggling takes it away");
        assert!(stars.is_empty());
        assert!(stars.toggle("C:/a/notes.txt"), "and back again");
        assert!(stars.remove("C:/a/notes.txt"));
        assert!(!stars.remove("C:/a/notes.txt"), "nothing to take away");
    }

    /// A starred result the engine returned comes first, the starred ones
    /// keep the engine's order among themselves, and the rest keep the order
    /// they had.
    #[test]
    fn the_starred_results_come_first_and_the_rest_keep_their_order() {
        let mut stars = Stars::new();
        stars.add("b");
        stars.add("d");
        let out = stars.reorder(answer(&["a", "b", "c", "d", "e"]));
        assert_eq!(out.paths, ["b", "d", "a", "c", "e"]);
        // The four vectors describe one list, so they moved together.
        assert_eq!(out.span(0), &[1], "the span of b came with b");
        assert_eq!(out.context(0), "line 1", "and so did its line");
        // The number the context came from travels with it: a row that kept
        // its sentence and lost its number is a preview that opens at the
        // top of the file.
        assert_eq!(out.line(0), 101, "b's own line, where its text came from");
        assert_eq!(out.line(2), 100, "a is still a's line");
        assert_eq!(out.span(2), &[0], "a is still a's span");
    }

    /// A starred file the question did not match is not in the answer: a
    /// search is a search.
    #[test]
    fn a_starred_file_the_question_did_not_match_is_not_shown() {
        let mut stars = Stars::new();
        stars.add("z");
        let out = stars.reorder(answer(&["a", "b"]));
        assert_eq!(out.paths, ["a", "b"], "the star changed nothing");
        assert!(!out.paths.iter().any(|path| path == "z"));
    }

    /// Nothing starred, one result, and every result starred are three
    /// answers that are already in their order.
    #[test]
    fn an_answer_that_needs_no_reordering_is_the_answer() {
        let mut stars = Stars::new();
        assert_eq!(stars.reorder(answer(&["a", "b"])).paths, ["a", "b"]);
        stars.add("a");
        assert_eq!(stars.reorder(answer(&["a"])).paths, ["a"], "one result");
        stars.add("b");
        assert_eq!(stars.reorder(answer(&["a", "b"])).paths, ["a", "b"]);
    }

    /// The order of the stars is the order they were made in, and the set
    /// carries it: a second star does not move the first.
    #[test]
    fn the_stars_keep_the_order_they_were_made_in() {
        let mut stars = Stars::new();
        stars.add("b");
        stars.add("a");
        stars.add("b");
        assert_eq!(stars.paths(), ["b", "a"]);
    }
}
