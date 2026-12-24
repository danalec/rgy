// SPDX-License-Identifier: AGPL-3.0-only

//! Where the answers come from.
//!
//! The window and the terminal UI are the same program wearing different
//! clothes: a query box, a list, a selection. What they differ on is
//! *where the answer comes from*, and that is this trait.
//!
//! Two implementations, and they are the two that exist:
//!
//! * the **daemon** — the index is already warm in another process, and a
//!   keystroke is a re-rank of the previous answer rather than a walk;
//! * the **local index** — the tree is in this process, and the first
//!   answer is the walk.
//!
//! The trait is in the `no_std` crate because it is a shape, not a
//! machine: the implementations live where their machine is.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::layer::Layer;
use crate::tools::ContentBackend;

/// The answer to one query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// The paths, in the engine's order. The ranking is the product and
    /// nothing here re-sorts it.
    pub paths: Vec<String>,
    /// For each path, the character offsets of the matched characters in
    /// its **name**. Empty when the answer could not say which characters
    /// matched — a query with more than one alternative does not say which
    /// alternative a hit came from, and a span that guessed would be a lie
    /// in the place the user looks first.
    pub spans: Vec<Vec<u32>>,
    /// For each path, the line under the name.
    ///
    /// Empty for the name layer — the folder is there already — and the
    /// matched line for the content layer, which is the thing the user is
    /// actually asking about.
    pub contexts: Vec<String>,
    /// For each path, the line the context came from, or `0` when the answer
    /// has no line to point at.
    ///
    /// It is the number the content layer found the match on, and it is
    /// here for one reason: a person who asks for content wants to be taken
    /// **to** the match, not to the top of the file. The number travels with
    /// the answer instead of being parsed back out of [`Answer::context`] —
    /// the context is a sentence for a human ("12: the line (+3)") and a
    /// screen that re-parsed it would break the day the sentence changed.
    pub lines: Vec<u32>,
    /// For each path, whether it is a folder.
    ///
    /// The source knows and the path does not say: a folder's path is
    /// spelled like a file's. A row that shows a folder with a file's icon
    /// shows the wrong picture of the thing the user is about to open.
    pub folders: Vec<bool>,
    /// For each path, whether it is a cloud-backed placeholder or remote cloud mount.
    pub clouds: Vec<bool>,
    /// This answer is the first phase, and a later answer for the same
    /// question will refine it.
    ///
    /// The two phases are the name layer and the content pass over the
    /// names it chose. The first one is cheap and arrives first, and it is
    /// **not** the answer to a content question — which is why it says so:
    /// an empty first phase is "still looking", never "nothing found", and
    /// a list that shows it must not claim the total of a final answer.
    /// The caller applies it over what it already shows and applies the
    /// final answer over that ([`crate::results::Results::refine`], so the
    /// selection follows the file).
    ///
    /// `false` is every other answer: a single-phase source, a name answer
    /// that *is* the answer, and the content answer that refines a phase.
    /// It is the reading that promises one whole answer — the answer a
    /// source that does not phase has always given.
    pub partial: bool,
}

impl Answer {
    /// An answer with no results.
    pub fn empty() -> Answer {
        Answer::default()
    }

    /// How many results there are.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// Whether there are no results.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// The span of the result at `i`.
    pub fn span(&self, i: usize) -> &[u32] {
        self.spans.get(i).map(|s| s.as_slice()).unwrap_or(&[])
    }

    /// The line under the name of the result at `i`.
    pub fn context(&self, i: usize) -> &str {
        self.contexts.get(i).map(|s| s.as_str()).unwrap_or("")
    }

    /// The line the context of the result at `i` came from, `0` when the
    /// answer has no line.
    pub fn line(&self, i: usize) -> u32 {
        self.lines.get(i).copied().unwrap_or(0)
    }

    /// Whether the result at `i` is a folder.
    ///
    /// A source that does not say is a source with no folders in it.
    pub fn folder(&self, i: usize) -> bool {
        self.folders.get(i).copied().unwrap_or(false)
    }

    /// Whether the result at `i` is a cloud-backed entry.
    pub fn cloud(&self, i: usize) -> bool {
        self.clouds.get(i).copied().unwrap_or(false)
    }
}

/// The sink a source hands its first phase to.
///
/// The caller installs one ([`Source::set_first_phase`]) and applies what
/// arrives over the list it already shows. The answer carries
/// [`Answer::partial`], so the caller knows the rows are not the final
/// answer — which is what keeps an empty first phase from being read as an
/// empty result.
pub type FirstPhaseSink = Box<dyn FnMut(Answer)>;

/// Where the answers come from.
///
/// The question is a [`crate::tabs::Composed`]: the **names** in the
/// engine's words and the **content** pattern with its prefix. It is
/// composed once, by the model, from the active tab's filters and what the
/// user typed — and a source must not split or rewrite it again: the
/// preset's words are the engine's own, and rewriting them would change
/// what they mean (see [`crate::tabs`]).
pub trait Source {
    /// The answer to `query`, at most `limit` results.
    ///
    /// An **empty query is not a question**: it answers nothing. The rule
    /// is the window's — an empty field is not a question — and it is the
    /// product's, because an answer to the empty box is an answer nobody
    /// asked for: every keystroke that emptied the field would pay for it,
    /// and the daemon would rank an index to build an answer the user
    /// never asked for. The terminal draws the empty box as an empty box,
    /// and the daemon's answer to it is explicitly empty (`hits: []`,
    /// `complete: true`).
    ///
    /// A caller that owns an index in its own process may still list what
    /// it already holds for an empty box — the terminal search UI's browse
    /// view over a local index — because that sends nothing anywhere and
    /// the entries are already read. The launcher over the daemon has no
    /// such list, and it does not want one: the daemon does not walk the
    /// tree for an empty query.
    fn search_composed(&mut self, composed: &crate::tabs::Composed, limit: usize) -> Answer;

    /// The paths the user starred, before the next question.
    ///
    /// The star is the user's word about a file ([`crate::stars::Stars`]),
    /// and a source that can read a starred file the engine's own question
    /// would not return — the content layer reading it with no indexing —
    /// has to be told which paths those are **before** it answers. The
    /// paths are the platform's own spelling, the same spelling the rows
    /// carry, so a row and its star are one path.
    ///
    /// The default does nothing: a source that does not use the stars keeps
    /// quiet, exactly as a source that cannot say how big its index is
    /// keeps quiet about that. The trait is a shape, and the shape lets a
    /// source say nothing about what it does not do. The caller is the one
    /// that owns the set and the file it lives in; a source that is handed
    /// stars it does not use must not pretend it did anything with them.
    fn set_stars(&mut self, _paths: &[String]) {}

    /// Hand the first phase of an answer to `sink` as soon as it exists.
    ///
    /// The source that answers in two phases has the names in hand a whole
    /// content pass before it has the answer: the names are the scope, and
    /// the content pass reads the files they chose. The sink is told when
    /// the names arrive, and the answer it is given says it is a first
    /// phase ([`Answer::partial`]) — so a caller can put the rows on the
    /// screen at once without saying the search found nothing, and without
    /// claiming the total of an answer that is still coming.
    ///
    /// The sink is called **before** `search_composed` returns, on the
    /// same thread, and the two-phase answer is the one the call returns:
    /// the phase is never the last thing heard about a question.
    ///
    /// The default installs nothing: a source that answers in one phase
    /// has no first phase to hand over, and a caller that installs a sink
    /// on it is told nothing — which is the truth about a source that
    /// does not phase.
    fn set_first_phase(&mut self, _sink: Option<FirstPhaseSink>) {}

    /// The answer to `query`, at most `limit` results.
    ///
    /// It is the **typed text alone**: no tab, so no preset. The split is
    /// the model's and happens once, here — a source that split the text
    /// again would be a second place to be wrong, and the two would answer
    /// different questions for the same words.
    fn search(&mut self, query: &str, limit: usize) -> Answer {
        self.search_composed(&crate::tabs::compose("", query), limit)
    }

    /// How many entries the source holds, when it can say.
    ///
    /// `None` is "I do not know", and it is not zero: a source that
    /// cannot say how big its index is has no count to show, and a
    /// header that says "0" about an index of a thousand entries is a
    /// wrong fact — and a wrong fact is worse than no fact, because
    /// nobody reads a number looking for a lie.
    ///
    /// The default is `None`, so a source that cannot answer is not
    /// obliged to: the trait is a shape, and the shape lets a source
    /// keep quiet about what it does not know.
    ///
    /// The number is the source's own: a source that does not walk the
    /// tree cannot know how big an index it does not have, so it says
    /// what the machine that holds the index said.
    fn indexed(&self) -> Option<usize> {
        None
    }

    /// Asks the machine behind the source again what it has.
    ///
    /// What [`Source::indexed`] and [`Source::pack_store`] answer is what the
    /// machine said the last time it was asked, and a machine that has been
    /// working says more after a while than it said before: a panel that
    /// shows the count calls this when the user asks to see the facts again,
    /// and reads them afterwards. The call may wait for the machine, so it
    /// belongs where a question may wait — never on the thread that draws a
    /// window.
    ///
    /// The default asks nothing: a source with nothing to re-ask — a test's,
    /// or one that reads the disk on every question — is not obliged to, and
    /// a refresh that asks nothing still redraws rows that read their inputs
    /// live.
    fn refresh(&mut self) {}

    /// Which layer answered the last question: the names, or the content.
    ///
    /// `None` when nothing has answered, or when the source cannot say:
    /// the layer of an answer that never came is a layer the user did not
    /// ask about.
    ///
    /// The default is `None`, the way `indexed` is: the trait is a shape,
    /// and the shape lets a source keep quiet about what it does not know.
    fn layer(&self) -> Option<Layer> {
        None
    }

    /// What the last answer had to say about itself.
    ///
    /// The warnings are the daemon's own words: the answer stops at the
    /// limit, the content layer could not read a file, the pack store was
    /// not there. A source that has nothing to say says nothing, and the
    /// default is the empty list.
    fn warnings(&self) -> Vec<String> {
        Vec::new()
    }

    /// Which machine answered the content layer's last question.
    ///
    /// The content layer has more than one machine behind it: the daemon,
    /// whose index is warm in another process, or the `rgx` binary the
    /// launcher runs when the daemon is not there. The two answers are the
    /// same kind of answer and the user is left guessing which one it was —
    /// the window names it in the line under the field, and the terminal
    /// names it in its footer.
    ///
    /// `None` when nothing has answered, or when the source cannot say:
    /// the same rule `layer` and `indexed` follow. A source that does not
    /// answer the content layer at all has no backend to name, and a
    /// backend invented for it would be a machine that never answered.
    fn backend(&self) -> Option<ContentBackend> {
        None
    }

    /// Whether the daemon that answered has a pack store.
    ///
    /// The daemon says it has one (`--tv-dir`): its own content store, and
    /// the machine behind the answer answers the content layer from it —
    /// the store searches the corpus whole and the scope filters what it
    /// found. The files are read by a daemon with no store.
    ///
    /// It belongs to the **answer** all the same: an answer the `rgx`
    /// binary produced while the daemon was away came from no daemon at
    /// all, and a mark left over from the daemon's own answer would be a
    /// mark about an answer nobody got.
    ///
    /// The default is `false`: the mark has to be earned.
    fn pack_store(&self) -> bool {
        false
    }
}
