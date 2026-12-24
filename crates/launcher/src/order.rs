// SPDX-License-Identifier: AGPL-3.0-only

//! The order the list is shown in.
//!
//! The engine ranks by score, and it can be asked for another order with its
//! own `sort:` filter — `score`, `name`, `mtime|modified|date` and
//! `none|index`. **Those four are the whole of it**: the index the engine
//! answers from carries no size order and no creation date, so a menu that
//! offered them would offer an order the engine cannot give.
//!
//! The order is a **preference** and not a filter the user types: it is the
//! launcher's own, the settings file carries it, and it joins the question
//! **last** — so it wins over a `sort:` a tab's preset carries, which is
//! what "the order I chose" means.

/// The order the list is shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// The engine's own ranking: the best match first. The default, and the
    /// only one that adds nothing to the question — a tab whose preset
    /// carries its own `sort:` is left alone.
    #[default]
    Score,
    /// The name, A to Z.
    Name,
    /// The most recently modified first.
    Modified,
    /// The order the index lists them in: no ranking at all.
    Index,
}

impl Sort {
    /// Every order, in the order the menu offers them.
    pub const ALL: &'static [Sort] = &[Sort::Score, Sort::Name, Sort::Modified, Sort::Index];

    /// The word the engine reads for this order, when it is not the default.
    ///
    /// `None` for [`Sort::Score`]: the default adds nothing, so a tab whose
    /// preset carries its own `sort:` is left as it is.
    pub fn word(self) -> Option<&'static str> {
        match self {
            Sort::Score => None,
            Sort::Name => Some("sort:name"),
            Sort::Modified => Some("sort:mtime"),
            Sort::Index => Some("sort:index"),
        }
    }

    /// The word the file names it by.
    pub fn name(self) -> &'static str {
        match self {
            Sort::Score => "score",
            Sort::Name => "name",
            Sort::Modified => "modified",
            Sort::Index => "index",
        }
    }

    /// The order a word names, if it names one.
    ///
    /// A word nobody knows is not an order: the file keeps the one it had,
    /// the way every other value nobody can read keeps its default.
    pub fn named(word: &str) -> Option<Sort> {
        let word = word.trim();
        Self::ALL.iter().copied().find(|sort| sort.name() == word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words are the engine's own `sort:` vocabulary, and the default
    /// adds nothing to the question.
    #[test]
    fn the_words_are_the_engine_s_and_the_default_adds_nothing() {
        assert_eq!(
            Sort::Score.word(),
            None,
            "the default leaves a tab's own order alone"
        );
        assert_eq!(Sort::Name.word(), Some("sort:name"));
        assert_eq!(Sort::Modified.word(), Some("sort:mtime"));
        assert_eq!(Sort::Index.word(), Some("sort:index"));
    }

    /// The file's words are read back, and a word nobody knows names none.
    #[test]
    fn the_file_s_words_are_read_back() {
        for sort in Sort::ALL {
            assert_eq!(Sort::named(sort.name()), Some(*sort));
        }
        assert_eq!(Sort::named(" size "), None, "there is no size order");
        assert_eq!(Sort::named("creation"), None, "and no creation date");
        assert_eq!(Sort::default(), Sort::Score);
    }

    /// Every order has a word of its own.
    #[test]
    fn every_order_has_a_word_of_its_own() {
        for sort in Sort::ALL {
            for other in Sort::ALL {
                if sort != other {
                    assert_ne!(sort.name(), other.name(), "{sort:?} and {other:?}");
                }
            }
        }
    }
}
