// SPDX-License-Identifier: AGPL-3.0-only

//! Incremental search session that caches a complete result set per `(id, revision)`

use crate::name_query::{CloudMode, Hit, NameKey, Query, Searcher, SortBy, SymlinkMode};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Random-access re-rank vs linear scan cost ratio (~18 ns vs ~0.3 ns per entry).
const RERANK_VISIT_RATIO: u64 = 60;

pub struct Session {
    id: u64,
    last: crate::sync::Mutex<Option<Last>>,
    reranked: core::sync::atomic::AtomicBool,
}

struct Last {
    #[cfg_attr(not(feature = "std"), allow(dead_code))]
    at: u64,
    revision: u64,
    key: SessionKey,
    facets: Facets,
    answer: Option<Vec<Hit>>,
    entries: Vec<(u32, u32)>,
    complete: bool,
}

impl Session {
    pub fn new(id: u64) -> Session {
        Session { id, last: crate::sync::Mutex::new(None), reranked: core::sync::atomic::AtomicBool::new(false) }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn clear(&self) {
        *self.last.lock().unwrap() = None;
    }

    pub fn is_empty(&self) -> bool {
        self.last.lock().unwrap().is_none()
    }

    pub fn len(&self) -> usize {
        self.last.lock().unwrap().as_ref().map_or(0, |l| l.entries.len())
    }

    pub fn revision(&self) -> Option<u64> {
        self.last.lock().unwrap().as_ref().map(|l| l.revision)
    }

    pub fn is_complete(&self) -> bool {
        self.last.lock().unwrap().as_ref().is_some_and(|l| l.complete)
    }

    pub fn last_reranked(&self) -> bool {
        self.reranked.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// Search using the cached result set when narrowing is exact; refused queries fail closed.
    pub fn search(&self, searcher: &Searcher<'_>, q: &Query) -> Vec<Hit> {
        // `q.never` is not part of `SessionKey`, so refuse before checking the cache.
        if q.never {
            return self.fail_closed(searcher, q);
        }
        let revision = searcher.live.revision;
        match self.rerank(searcher, q, revision) {
            Some(hits) => {
                self.reranked.store(true, core::sync::atomic::Ordering::Relaxed);
                self.fill(searcher, q, revision, &hits, true);
                hits
            }
            None => {
                self.reranked.store(false, core::sync::atomic::Ordering::Relaxed);
                let cap = (q.sort == SortBy::Score && q.limit < usize::MAX && q.symlinks != SymlinkMode::Dedup).then_some(q.limit);
                let (base, over) = searcher.search_split_capped(q, cap);
                let complete = base.len() + over.len() < q.limit;
                let mut hits = base;
                hits.extend(over);
                // Store after sort/cap so replay matches fresh search order and length.
                let hits = self.sort_and_cap(searcher, q, hits);
                self.fill(searcher, q, revision, &hits, complete);
                hits
            }
        }
    }

    fn fail_closed(&self, searcher: &Searcher<'_>, q: &Query) -> Vec<Hit> {
        self.clear();
        self.reranked.store(false, core::sync::atomic::Ordering::Relaxed);
        searcher.search(q)
    }

    fn rerank(&self, searcher: &Searcher<'_>, q: &Query, revision: u64) -> Option<Vec<Hit>> {
        let entries = {
            let last = self.last.lock().unwrap();
            let last = last.as_ref()?;
            if last.revision != revision || !last.complete {
                return None;
            }
            if !SessionKey::of(q).narrows(&last.key) {
                return None;
            }
            let (lo, hi) = searcher.scope_range(q).unwrap_or((1, searcher.live.base.n));
            if (last.entries.len() as u64).saturating_mul(RERANK_VISIT_RATIO) > (hi - lo) as u64 {
                return None;
            }
            last.entries.clone()
        };
        let mut hits = searcher.rerank_entries(q, &entries);
        hits.extend(searcher.search_overlay(q));
        Some(self.sort_and_cap(searcher, q, hits))
    }

    fn fill(&self, searcher: &Searcher<'_>, q: &Query, revision: u64, hits: &[Hit], complete: bool) {
        let mut entries = Vec::with_capacity(hits.len());
        for h in hits {
            if h.idx == u32::MAX {
                // Overlay entries are rescanned on every query.
                continue;
            }
            let name = searcher.live.base.ent_name()[h.idx as usize];
            entries.push((h.idx, name));
        }
        *self.last.lock().unwrap() = Some(Last {
            at: crate::name_query::now_millis(),
            revision,
            key: SessionKey::of(q),
            facets: Facets::of(q),
            answer: Some(hits.to_vec()),
            entries,
            complete,
        });
    }

    fn sort_and_cap(&self, searcher: &Searcher<'_>, q: &Query, mut hits: Vec<Hit>) -> Vec<Hit> {
        searcher.sort_hits_public(&mut hits, q.sort);
        if q.symlinks == SymlinkMode::Dedup {
            searcher.dedup_symlinks(hits, q.limit)
        } else {
            hits.truncate(q.limit);
            hits
        }
    }

    #[cfg(feature = "std")]
    pub fn trim_if_idle(&self, idle: core::time::Duration) {
        let mut g = self.last.lock().unwrap();
        // Use `>=` so a zero threshold drops immediately on a millisecond clock.
        if g.as_ref().is_some_and(|s| crate::name_query::now_millis().saturating_sub(s.at) >= idle.as_millis() as u64) {
            *g = None;
        }
    }

    #[cfg(not(feature = "std"))]
    pub fn trim_if_idle(&self, _idle: core::time::Duration) {}

    #[cfg(feature = "std")]
    pub fn idle_for(&self, idle: core::time::Duration) -> bool {
        let g = self.last.lock().unwrap();
        g.as_ref().is_none_or(|s| crate::name_query::now_millis().saturating_sub(s.at) >= idle.as_millis() as u64)
    }

    #[cfg(not(feature = "std"))]
    pub fn idle_for(&self, _idle: core::time::Duration) -> bool {
        false
    }

    pub fn facets(&self) -> Facets {
        self.last.lock().unwrap().as_ref().map_or(Facets::default(), |l| l.facets.clone())
    }

    /// Replay the cached answer when the entire query and revision match; refused queries fail closed.
    pub fn search_replaying_facets(&self, searcher: &Searcher<'_>, q: &Query) -> Vec<Hit> {
        if q.never {
            return self.fail_closed(searcher, q);
        }
        let key = SessionKey::of(q);
        if let Some(last) = self.last.lock().unwrap().as_ref()
            && last.key == key
            && last.revision == searcher.live.revision
            && let Some(hits) = &last.answer
        {
            self.reranked.store(true, core::sync::atomic::Ordering::Relaxed);
            return hits.clone();
        }
        self.reranked.store(false, core::sync::atomic::Ordering::Relaxed);
        self.search(searcher, q)
    }
}

/// Query filters excluding the search text.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Facets {
    kind: Option<u8>,
    link: bool,
    symlinks: SymlinkMode,
    cloud: CloudMode,
    apps: bool,
    exts: Vec<Vec<u8>>,
    scope: Option<Vec<u8>>,
    size: (u64, u64),
    size_set: bool,
    mtime: (u32, u32),
    name_re: Option<String>,
    path_re: Option<String>,
    globs: Vec<(bool, Vec<u8>)>,
}

impl Facets {
    pub fn of(q: &Query) -> Facets {
        Facets {
            kind: q.kind,
            link: q.link,
            symlinks: q.symlinks,
            cloud: q.cloud,
            apps: q.apps,
            exts: q.exts.clone(),
            scope: q.scope.clone(),
            size: q.size,
            size_set: q.size_set,
            mtime: q.mtime,
            name_re: q.name_re.as_ref().map(|r| r.pattern().to_string()),
            path_re: q.path_re.as_ref().map(|r| r.pattern().to_string()),
            globs: q.globs.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && !self.link
            && self.symlinks == SymlinkMode::Show
            && self.cloud == CloudMode::Show
            && !self.apps
            && self.exts.is_empty()
            && self.scope.is_none()
            && !self.size_set
            && self.mtime == (0, u32::MAX)
            && self.name_re.is_none()
            && self.path_re.is_none()
            && self.globs.is_empty()
    }
}

/// Name key plus entry-level filters compared across session queries.
#[derive(PartialEq)]
pub struct SessionKey {
    names: NameKey,
    filters: Filters,
}

#[derive(PartialEq)]
struct Filters {
    kind: Option<u8>,
    link: bool,
    symlinks: SymlinkMode,
    cloud: CloudMode,
    apps: bool,
    size: (u64, u64),
    size_set: bool,
    mtime: (u32, u32),
    globs: Vec<(bool, Vec<u8>)>,
    path_re: Option<String>,
    scope: Option<Vec<u8>>,
    sort: SortBy,
    limit: usize,
}

impl SessionKey {
    fn of(q: &Query) -> SessionKey {
        SessionKey {
            names: NameKey::of(q, None),
            filters: Filters {
                kind: q.kind,
                link: q.link,
                symlinks: q.symlinks,
                cloud: q.cloud,
                apps: q.apps,
                size: q.size,
                size_set: q.size_set,
                mtime: q.mtime,
                globs: q.globs.clone(),
                path_re: q.path_re.as_ref().map(|r| r.pattern().to_string()),
                scope: q.scope.clone(),
                sort: q.sort,
                limit: q.limit,
            },
        }
    }

    /// Can only match entries `prev` matched: the same filters, and the tokens narrowed the way the name table's key narrows them.
    fn narrows(&self, prev: &SessionKey) -> bool {
        self.filters == prev.filters && self.names.narrows(&prev.names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::Live;
    use crate::name_index::Index;
    use alloc::format;
    use alloc::vec;
    use rgy_discovery::walk::{KIND_FILE, KIND_LINK, Listing, NONE, RawEnt};

    fn live(n: usize) -> Live {
        let mut names = Vec::new();
        let mut ents = Vec::new();
        for i in 0..n {
            let name = format!("entry_{i:06}.txt");
            let off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            ents.push(RawEnt { name_off: off, name_len: name.len() as u16, kind: KIND_FILE, size: 10, mtime: 1_700_000_000, child: NONE });
        }
        for name in ["invoice.pdf", "invoice.txt"] {
            let off = names.len() as u32;
            names.extend_from_slice(name.as_bytes());
            ents.push(RawEnt { name_off: off, name_len: name.len() as u16, kind: KIND_FILE, size: 10, mtime: 1_700_000_000, child: NONE });
        }
        let off = names.len() as u32;
        names.extend_from_slice(b"entry_link");
        ents.push(RawEnt { name_off: off, name_len: 10, kind: KIND_LINK, size: 10, mtime: 1_700_000_000, child: NONE });
        Live::new(Index::build(vec![Listing { id: 0, names, ents }], 0, 1_700_000_000, b"/"))
    }

    fn q(s: &str) -> Query {
        Query::parse(s, "").expect("parses")
    }

    fn paths(hits: &[Hit]) -> Vec<u32> {
        let mut v: Vec<u32> = hits.iter().map(|h| h.idx).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn a_reranked_answer_is_the_answer_a_fresh_search_gives() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let queries = ["entry", "entry_0", "entry_00", "entry_000", "invoice", "invoice.p", "entry_00 ext:txt", "entry_00 type:link"];
        for w in queries {
            let fresh = searcher.search(&q(w));
            let reranked = session.search(&searcher, &q(w));
            assert_eq!(paths(&reranked), paths(&fresh), "the session changed the answer of {w:?}: {:?} vs {:?}", paths(&reranked), paths(&fresh));
        }
    }

    #[test]
    fn a_widening_query_is_answered_fresh() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search(&searcher, &q("entry_00"));
        let fresh = searcher.search(&q("entry_0"));
        let got = session.search(&searcher, &q("entry_0"));
        assert_eq!(paths(&got), paths(&fresh), "a widening query is answered fresh: {:?} vs {:?}", paths(&got), paths(&fresh));
    }

    #[test]
    fn a_changed_filter_is_answered_fresh() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search(&searcher, &q("entry"));
        let fresh = searcher.search(&q("entry ext:pdf"));
        let got = session.search(&searcher, &q("entry ext:pdf"));
        assert_eq!(paths(&got), paths(&fresh), "a new filter is answered fresh: {:?} vs {:?}", paths(&got), paths(&fresh));
    }

    #[test]
    fn a_session_can_be_cleared() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(7);
        assert_eq!(session.id(), 7, "the session keeps its identity");
        session.search(&searcher, &q("entry"));
        assert!(!session.is_empty(), "a search fills the session");
        assert!(!session.is_empty(), "the session holds the entries it matched");
        session.clear();
        assert!(session.is_empty(), "a cleared session holds nothing");
        let hits = session.search(&searcher, &q("entry"));
        assert!(!hits.is_empty(), "a cleared session still answers");
    }

    #[test]
    fn a_narrowing_query_is_re_ranked_and_not_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search(&searcher, &q("invoice"));
        assert!(session.is_complete(), "a query with few hits has a complete result set");
        session.search(&searcher, &q("invoice.p"));
        assert!(session.last_reranked(), "the narrowing query was re-ranked");
    }

    #[test]
    fn a_query_that_hit_its_cap_cannot_be_re_ranked() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let mut wide = q("entry");
        wide.limit = 5;
        let hits = session.search(&searcher, &wide);
        assert_eq!(hits.len(), 5, "the cap took five");
        assert!(!session.is_complete(), "a capped search has no complete result set");
        session.search(&searcher, &q("entry_0"));
        assert!(!session.last_reranked(), "a capped query cannot be re-ranked");
    }

    #[test]
    fn an_unchanged_query_replays_the_previous_answer() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let first = session.search_replaying_facets(&searcher, &q("entry ext:txt"));
        assert!(!first.is_empty(), "the search answered");
        let second = session.search_replaying_facets(&searcher, &q("entry ext:txt"));
        assert!(session.last_reranked(), "the query did not change, so the answer was replayed");
        assert_eq!(paths(&second), paths(&first), "the replay answers the same as the search");
    }

    #[test]
    fn a_session_is_dropped_when_the_overlay_moves() {
        let mut live = live(200);
        let session = Session::new(1);
        let query = q("entry");
        {
            let searcher = Searcher { live: &live };
            let first = session.search_replaying_facets(&searcher, &query);
            assert!(!first.is_empty(), "the search answers something");
        }
        live.apply_events(&[]);
        let searcher = Searcher { live: &live };
        let _after = session.search_replaying_facets(&searcher, &query);
        assert!(!session.last_reranked(), "the session was answered from a result set the overlay moved past");
    }

    #[test]
    fn a_query_whose_text_changed_is_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search_replaying_facets(&searcher, &q("entry ext:txt"));
        let got = session.search_replaying_facets(&searcher, &q("invoice ext:txt"));
        assert!(!session.last_reranked(), "the text changed, so the search ran again");
        let fresh = searcher.search(&q("invoice ext:txt"));
        assert_eq!(paths(&got), paths(&fresh), "the answer is the fresh one: {:?} vs {:?}", paths(&got), paths(&fresh));
    }

    #[test]
    fn a_changed_facet_selection_is_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search_replaying_facets(&searcher, &q("entry ext:txt"));
        session.search_replaying_facets(&searcher, &q("entry ext:pdf"));
        assert!(!session.last_reranked(), "the selection changed, so the search ran again");
    }

    #[test]
    fn a_replayed_answer_is_the_answer_a_fresh_search_gives() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let query = q("entry");
        let fresh = searcher.search(&query);
        let first = session.search(&searcher, &query);
        let replayed = session.search_replaying_facets(&searcher, &query);
        assert_eq!(first.len(), fresh.len(), "the session answers what a fresh search gives");
        assert_eq!(replayed.len(), fresh.len(), "the replay keeps the length of the answer");
        let order: Vec<u32> = fresh.iter().map(|h| h.idx).collect();
        let replay_order: Vec<u32> = replayed.iter().map(|h| h.idx).collect();
        assert_eq!(order, replay_order, "the replay keeps the order of the answer");
    }

    #[test]
    fn a_changed_scope_is_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search_replaying_facets(&searcher, &q("entry"));
        session.search_replaying_facets(&searcher, &q("entry in:sub2"));
        assert!(!session.last_reranked(), "the scope changed, so the search ran again");
    }

    #[test]
    fn a_changed_order_is_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search_replaying_facets(&searcher, &q("entry"));
        session.search_replaying_facets(&searcher, &q("entry sort:mtime"));
        assert!(!session.last_reranked(), "the order changed, so the search ran again");
    }

    #[test]
    fn a_changed_cap_is_searched_again() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search_replaying_facets(&searcher, &q("entry"));
        session.search_replaying_facets(&searcher, &q("entry limit:5"));
        assert!(!session.last_reranked(), "the cap changed, so the search ran again");
    }

    #[test]
    fn the_selection_is_the_filters_and_not_the_text() {
        let a = Facets::of(&q("entry ext:txt"));
        let b = Facets::of(&q("invoice ext:txt"));
        assert_eq!(a, b, "the text is not part of the selection");
        let c = Facets::of(&q("entry ext:pdf"));
        assert_ne!(a, c, "a different filter is a different selection");
        assert!(!a.is_empty(), "the selection has a filter in it");
        assert!(Facets::of(&q("entry")).is_empty(), "a query with no filters has an empty selection");
    }

    #[test]
    fn a_query_that_fails_closed_answers_nothing_on_the_session_path() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let bad = q("invoice type:banana");
        assert!(bad.never, "the query failed closed");
        let cold = Session::new(1);
        assert_eq!(paths(&cold.search(&searcher, &bad)), paths(&searcher.search(&bad)), "an empty session refuses the query too");
        let session = Session::new(2);
        let first = session.search(&searcher, &q("invoice"));
        assert!(!first.is_empty(), "the session answered something");
        let got = session.search(&searcher, &bad);
        let fresh = searcher.search(&bad);
        assert!(fresh.is_empty(), "the fresh path answers nothing");
        assert_eq!(paths(&got), paths(&fresh), "the session path answers what the fresh path gives: {:?} vs {:?}", paths(&got), paths(&fresh));
    }

    #[test]
    fn a_refused_query_is_not_answered_from_the_previous_result_set() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search(&searcher, &q("invoice"));
        assert!(session.is_complete(), "the result set is complete");
        session.search(&searcher, &q("invoice.p"));
        assert!(session.last_reranked(), "the narrowing query was re-ranked");
        let bad = q("invoice.p type:banana");
        assert!(bad.never, "the query failed closed");
        let got = session.search(&searcher, &bad);
        assert!(got.is_empty(), "a refused query is not answered from the previous result set");
        assert!(!session.last_reranked(), "the answer came from neither the session nor the index");
    }

    #[test]
    fn a_refused_query_is_not_answered_by_a_replay() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let first = session.search_replaying_facets(&searcher, &q("invoice.p ext:pdf"));
        assert!(!first.is_empty(), "the search answered something");
        let bad = q("invoice.p ext:pdf type:banana");
        assert!(bad.never, "the query failed closed");
        let got = session.search_replaying_facets(&searcher, &bad);
        let fresh = searcher.search(&bad);
        assert!(fresh.is_empty(), "the fresh path answers nothing");
        assert_eq!(paths(&got), paths(&fresh), "the session path answers what the fresh path gives: {:?} vs {:?}", paths(&got), paths(&fresh));
        assert!(got.is_empty(), "a refused query is not answered by a replay");
    }

    #[test]
    fn a_refused_query_leaves_the_session_empty_and_the_next_query_answers() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        session.search(&searcher, &q("invoice"));
        assert!(!session.is_empty(), "the session holds its result set");
        session.search(&searcher, &q("invoice type:banana"));
        assert!(session.is_empty(), "a refused query leaves the session holding nothing");
        assert_eq!(session.len(), 0, "a refused query leaves no entries behind");
        let got = session.search(&searcher, &q("invoice"));
        let fresh = searcher.search(&q("invoice"));
        assert!(!got.is_empty(), "the session still answers");
        assert_eq!(paths(&got), paths(&fresh), "the answer is the fresh one: {:?} vs {:?}", paths(&got), paths(&fresh));
    }

    #[test]
    fn overlay_entries_survive_incremental_rerank() {
        let mut live = live(200);
        live.put(b"/invoice_fresh.txt".to_vec(), crate::live::OEnt::new(b"/invoice_fresh.txt", KIND_FILE, 10, 1_700_000_000));
        let searcher = Searcher { live: &live };
        let session = Session::new(1);
        let first = session.search(&searcher, &q("invoice"));
        assert!(first.iter().any(|h| h.over.as_deref() == Some(b"/invoice_fresh.txt")));
        let second = session.search(&searcher, &q("invoice_f"));
        assert!(session.last_reranked(), "the narrowing query was re-ranked");
        assert_eq!(second.iter().filter_map(|h| h.over.as_deref()).collect::<Vec<_>>(), vec![b"/invoice_fresh.txt".as_slice()]);
    }

    #[test]
    fn session_respects_links_filter_switches() {
        let live = live(200);
        let searcher = Searcher { live: &live };
        let session = Session::new(2);
        let with_links = session.search(&searcher, &q("entry links:show"));
        assert!(with_links.iter().any(|h| h.idx != u32::MAX && live.base.kind()[h.idx as usize] & 3 == KIND_LINK));

        // Changing `links:show` -> `links:hide` changes Filters, so the session must re-run fresh.
        let hidden = session.search(&searcher, &q("entry links:hide"));
        assert!(!session.last_reranked());
        assert!(!hidden.iter().any(|h| h.idx != u32::MAX && live.base.kind()[h.idx as usize] & 3 == KIND_LINK));
        assert_eq!(paths(&hidden), paths(&searcher.search(&q("entry links:hide"))));
    }
}
