// SPDX-License-Identifier: AGPL-3.0-only
#![cfg_attr(not(feature = "std"), allow(dead_code))]

//! Mutable overlay over a frozen base `Index`: a dead-entry bitset plus an

use crate::hmap::Map;
use crate::name_index::enc_size;
use crate::name_index::{Index, name_mask};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use rgy_discovery::ignore::{IgnoreScope, WalkOptions, is_excluded_rel};
use rgy_discovery::walk;
pub use rgy_discovery::walk::FLAG_CLOUD;
use rgy_discovery::walk::{FLAG_MOUNT, KIND_DIR, Listing, NONE, RawEnt};

/// One entry of the overlay.
#[derive(Clone, Copy)]
pub struct OEnt {
    pub kind: u8,
    pub size: u64,
    pub mtime: u32,
    /// `name_index::name_mask` of the entry's name, so a search can reject most of the overlay with one AND.
    pub mask: u64,
    /// The location prior of the nearest folder the base knows.
    pub prior: i8,
    slot: u32,
}

impl OEnt {
    /// `path` may be the whole path or just the name; the mask is taken from the last component either way.
    pub fn new(path: &[u8], kind: u8, size: u64, mtime: u32) -> OEnt {
        let name = &path[path.iter().rposition(|&b| b == b'/').map_or(0, |p| p + 1)..];
        OEnt { kind, size, mtime, mask: name_mask(name), prior: 0, slot: 0 }
    }
}

/// The overlay laid out for searching: every entry's name mask in one array to scan, its path and value in the same slot.
#[derive(Default)]
pub struct Flat {
    pub masks: Vec<u64>,
    pub items: Vec<(Vec<u8>, OEnt)>,
    free: Vec<u32>,
}

impl Flat {
    fn set(&mut self, path: &[u8], e: OEnt) {
        let s = e.slot as usize;
        if s == self.masks.len() {
            self.masks.push(0);
            self.items.push((Vec::new(), e));
        }
        self.masks[s] = e.mask;
        if self.items[s].0 != path {
            self.items[s].0 = path.to_vec();
        }
        self.items[s].1 = e;
    }

    fn clear(&mut self, e: OEnt) {
        let s = e.slot as usize;
        self.masks[s] = 0;
        self.items[s].0 = Vec::new();
        self.free.push(e.slot);
    }
}

/// The index as it is right now.
pub struct Live {
    pub base: Index,
    /// The base entries that are gone, one bit per entry.
    dead: Vec<u64>,
    pub dead_count: usize,
    pub over: BTreeMap<Vec<u8>, OEnt>,
    pub flat: Flat,
    pub event_id: u64,
    pub revision: u64,
    pub names_cache: crate::name_query::NameCache,
    pub synced_at: u32,
    priors: BTreeMap<Vec<u8>, i8>,
    root: Vec<u8>,
    walk_options: WalkOptions,
    root_scope: Option<Arc<IgnoreScope>>,
}

/// What [`Live::fetch`] read from the disk for one folder update.
pub struct Fetched {
    path: Vec<u8>,
    recursive: bool,
    blocked: bool,
    attrs: Option<OEnt>,
    listing: Option<Listing>,
    scans: Map<Vec<u8>, Vec<Listing>>,
}

/// What an update did.
pub enum Applied {
    Done,
    Rebuild,
}

impl Live {
    /// Live index rooted at `/` (use [`Live::with_root`] for subtrees).
    pub fn new(base: Index) -> Live {
        Live::with_root(base, b"/")
    }

    /// Live index over a snapshot of `root`, mapping between root-relative base paths and openable overlay paths.
    pub fn with_root(base: Index, root: &[u8]) -> Live {
        base.prefault();
        let words = base.n.div_ceil(64);
        let event_id = base.event_id;
        let synced_at = base.synced_at;
        Live {
            base,
            dead: vec![0; words],
            dead_count: 0,
            over: BTreeMap::new(),
            flat: Flat::default(),
            event_id,
            revision: 0,
            names_cache: Default::default(),
            synced_at,
            priors: BTreeMap::new(),
            root: normalize(root),
            walk_options: WalkOptions::default(),
            root_scope: None,
        }
    }

    /// Attach walk exclusions (`.gitignore`/`.rgyignore`/profile/`--exclude`) so live updates and rescans honour them.
    pub fn set_walk_options(&mut self, options: WalkOptions) {
        self.root_scope = options.root_ignore_scope();
        self.walk_options = options;
    }

    /// Active walk exclusion options attached to this live index.
    pub fn walk_options(&self) -> &WalkOptions {
        &self.walk_options
    }

    /// Whether `on_disk` (or any ancestor below `self.root`) is excluded by `walk_options`.
    pub fn is_path_excluded(&self, on_disk: &[u8], is_dir: bool) -> bool {
        if !self.walk_options.is_active() {
            return false;
        }
        let norm = normalize(on_disk);
        let Some(bp) = self.base_path(&norm) else {
            return false;
        };
        let rel = bp.strip_prefix(b"/").unwrap_or(&bp);
        is_excluded_rel(&self.walk_options, self.root_scope.as_deref(), rel, is_dir)
    }

    fn rel_of(&self, normalized_on_disk: &[u8]) -> Option<Vec<u8>> {
        let bp = self.base_path(normalized_on_disk)?;
        Some(bp.strip_prefix(b"/").unwrap_or(&bp).to_vec())
    }

    fn child_is_dir(&self, parent_path: &[u8], base_dir: Option<u32>, name: &[u8]) -> bool {
        if !self.over.is_empty() {
            let child = join(parent_path, name);
            if let Some(o) = self.over.get(&child) {
                return o.kind & 3 == KIND_DIR;
            }
        }
        let Some(d) = base_dir else {
            return false;
        };
        let r = self.base.children(d);
        let (mut lo, mut hi) = (r.start, r.end);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.base.name(mid) < name {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let found = (lo < r.end && self.base.name(lo) == name).then_some(lo);
        found.is_some_and(|c| !self.is_dead(c as u32) && self.base.kind()[c] & 3 == KIND_DIR)
    }

    /// Convert an on-disk path into the base's root-relative path, or `None` outside `root`.
    fn base_path(&self, on_disk: &[u8]) -> Option<Vec<u8>> {
        if self.root == b"/" {
            return Some(on_disk.to_vec());
        }
        let rest = strip_tree_prefix(on_disk, self.root.as_slice())?;
        if rest.is_empty() {
            // The root itself: the tree's own path is "/".
            return Some(b"/".to_vec());
        }
        let rel = if self.root.ends_with(b"/") {
            rest
        } else {
            match rest.split_first() {
                Some((b'/', tail)) => tail,
                // A sibling spelling ("/a/b2" under "/a"): not under the root.
                _ => return None,
            }
        };
        let mut p = Vec::with_capacity(rel.len() + 1);
        p.push(b'/');
        p.extend_from_slice(rel);
        Some(p)
    }

    /// The disk root this live index covers.
    pub fn root(&self) -> &[u8] {
        &self.root
    }

    /// The on-disk path of a base path: [`Live::base_path`] backwards.
    pub(crate) fn openable(&self, base_path: &[u8]) -> Vec<u8> {
        if self.root == b"/" {
            return base_path.to_vec();
        }
        let rel = base_path.strip_prefix(b"/").unwrap_or(base_path);
        let mut p = self.root.clone();
        if !p.is_empty() && !p.ends_with(b"/") && !rel.is_empty() {
            p.push(b'/');
        }
        p.extend_from_slice(rel);
        p
    }

    /// Is this base entry gone?
    #[inline]
    pub fn is_dead(&self, i: u32) -> bool {
        self.dead[i as usize >> 6] & (1 << (i & 63)) != 0
    }

    /// Validate `base` and reject live entries orphaned beneath a dead ancestor folder.
    pub fn validate_forest(&self) -> Result<(), crate::name_index::ForestFault> {
        self.base.validate_forest()?;
        let de = self.base.dir_entry();
        let dp = self.base.dir_parent();
        let mut orphan = vec![false; self.base.d];
        for k in 1..self.base.d {
            let p = dp[k] as usize;
            let e = de[k] as usize;
            let dead = e < self.base.n && self.is_dead(e as u32);
            if dead || orphan[p] {
                orphan[k] = true;
                if !dead {
                    for child in self.base.children(k as u32) {
                        if child < self.base.n && !self.is_dead(child as u32) {
                            return Err(crate::name_index::ForestFault::DeadAncestor { entry: child as u32, folder: k as u32 });
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Mark a base entry gone.
    fn kill(&mut self, i: u32) {
        let w = &mut self.dead[i as usize >> 6];
        if *w & (1 << (i & 63)) == 0 {
            *w |= 1 << (i & 63);
            self.dead_count += 1;
        }
    }

    /// Mark a base entry and everything under it gone.
    fn kill_subtree(&mut self, e: u32) {
        self.kill(e);
        if let Some(d) = self.base.dir_of(e) {
            let (a, b) = (self.base.dir_start()[d as usize], self.base.dir_end()[d as usize]);
            for i in a..b {
                self.kill(i);
            }
        }
    }

    /// Insert into the overlay, inheriting the nearest known base folder's prior.
    pub(crate) fn put(&mut self, path: Vec<u8>, mut e: OEnt) {
        let cut = path.iter().rposition(|&b| b == b'/').unwrap_or(0);
        e.prior = match self.priors.get(&path[..cut]) {
            Some(&p) => p,
            None => {
                let mut up = &path[..cut];
                let mut prior = 0;
                while !up.is_empty() {
                    let bp = self.base_path(up);
                    if let Some(d) = bp.and_then(|bp| self.base.lookup(&bp)).and_then(|e| self.base.dir_of(e)) {
                        prior = self.base.dir_prior()[d as usize];
                        break;
                    }
                    up = &up[..up.iter().rposition(|&b| b == b'/').unwrap_or(0)];
                }
                self.priors.insert(path[..cut].to_vec(), prior);
                prior
            }
        };
        e.slot = match self.over.get(&path) {
            Some(old) => old.slot,
            None => self.flat.free.pop().unwrap_or(self.flat.masks.len() as u32),
        };
        self.flat.set(&path, e);
        self.over.insert(path, e);
    }

    /// Forget a path and everything under it in the overlay.
    fn drop_over_subtree(&mut self, path: &[u8]) {
        if let Some(o) = self.over.remove(path) {
            self.flat.clear(o);
        }
        self.priors.remove(path);
        let (lo, hi) = subtree_bounds(path);
        let keys: Vec<Vec<u8>> = self.over.range(lo.clone()..hi.clone()).map(|(k, _)| k.clone()).collect();
        for k in keys {
            if let Some(o) = self.over.remove(&k) {
                self.flat.clear(o);
            }
        }
        let stale_priors: Vec<Vec<u8>> = self.priors.range(lo..hi).map(|(k, _)| k.clone()).collect();
        for k in stale_priors {
            self.priors.remove(&k);
        }
    }

    fn base_alive(&self, path: &[u8]) -> Option<u32> {
        let bp = self.base_path(path)?;
        self.base.lookup(&bp).filter(|&e| !self.is_dead(e))
    }

    /// A path is gone: kill what the base holds of it, drop what the overlay holds of it, and remember the folder for the content index.
    fn remove_path(&mut self, path: &[u8]) {
        if let Some(e) = self.base_alive(path) {
            self.kill_subtree(e);
        }
        self.drop_over_subtree(path);
    }

    /// Bring one folder, or with `recursive` its whole subtree, in line with the disk.
    pub fn apply_dir(&mut self, path: &[u8], recursive: bool) -> Applied {
        let f = self.fetch(path, recursive);
        self.apply(f)
    }

    /// The disk half of [`Live::apply_dir`]: list the folder (or stat it) and read ahead the subtree of any folder that will be new to the index.
    pub fn fetch(&self, path: &[u8], recursive: bool) -> Fetched {
        let p = normalize(path);
        let mut f = Fetched { path: p, recursive, blocked: false, attrs: None, listing: None, scans: Map::new() };
        // Not even an lstat inside folders we may not touch or that walk_options exclude.
        if walk::blocked(&f.path) || (self.walk_options.is_active() && self.is_path_excluded(&f.path, true)) {
            f.blocked = true;
            return f;
        }
        let rel = if self.walk_options.is_active() { self.rel_of(&f.path) } else { None };
        if recursive {
            if f.path != b"/" {
                f.attrs = lstat(&f.path);
                if f.attrs.is_some_and(|a| a.kind & 3 == KIND_DIR && a.kind & FLAG_MOUNT == 0) {
                    let scan = if self.walk_options.is_active() {
                        walk::scan_subtree_with_options(&f.path, rel.as_deref().unwrap_or(&[]), 4, &self.walk_options, self.root_scope.as_ref())
                    } else {
                        walk::scan(&f.path, 4)
                    };
                    f.scans.insert(f.path.clone(), scan);
                }
            }
            return f;
        }
        let listing = if self.walk_options.is_active() {
            walk::list_one_with_scope(&f.path, rel.as_deref().unwrap_or(&[]), &self.walk_options, self.root_scope.as_ref())
        } else {
            walk::list_one(&f.path)
        };
        let Some(listing) = listing else {
            f.attrs = lstat(&f.path);
            return f;
        };
        // Avoid allocating a HashMap on every folder: only look up children that are actually directories.
        let mut base_dir_loaded = false;
        let mut base_dir: Option<u32> = None;
        for r in &listing.ents {
            if r.kind & 3 != KIND_DIR || r.kind & FLAG_MOUNT != 0 {
                continue;
            }
            if !base_dir_loaded {
                base_dir_loaded = true;
                base_dir = self.base_alive(&f.path).and_then(|e| self.base.dir_of(e));
            }
            let name = &listing.names[r.name_off as usize..][..r.name_len as usize];
            if !self.child_is_dir(&f.path, base_dir, name) {
                let child = join(&f.path, name);
                let ls = if self.walk_options.is_active() {
                    let child_rel = match rel.as_deref() {
                        Some(parent_rel) if !parent_rel.is_empty() => join(parent_rel, name),
                        _ => name.to_vec(),
                    };
                    walk::scan_subtree_with_options(&child, &child_rel, 4, &self.walk_options, self.root_scope.as_ref())
                } else {
                    walk::scan(&child, 4)
                };
                f.scans.insert(child, ls);
            }
        }
        f.listing = Some(listing);
        f
    }

    /// The children this index holds for a folder: the base's children by name, and the overlay's children that the base does not have.
    fn current_children(&self, p: &[u8]) -> Map<Vec<u8>, Option<u32>> {
        let mut cur: Map<Vec<u8>, Option<u32>> = Map::new();
        if let Some(d) = self.base_alive(p).and_then(|e| self.base.dir_of(e)) {
            for c in self.base.children(d) {
                if !self.is_dead(c as u32) {
                    cur.insert(self.base.name(c).to_vec(), Some(c as u32));
                }
            }
        }
        if !self.over.is_empty() {
            let (lo, hi) = subtree_bounds(p);
            let plen = lo.len();
            for k in self.over.range(lo..hi).map(|(k, _)| k) {
                if !k[plen..].contains(&b'/') {
                    cur.insert(k[plen..].to_vec(), None);
                }
            }
        }
        cur
    }

    /// The memory half of [`Live::apply_dir`]: diff what was read into what is here.
    pub fn apply(&mut self, mut f: Fetched) -> Applied {
        self.revision += 1;
        if f.blocked {
            return Applied::Done;
        }
        let p = core::mem::take(&mut f.path);
        if f.recursive {
            if p == b"/" {
                return Applied::Rebuild;
            }
            self.remove_path(&p);
            if let Some(attrs) = f.attrs {
                let scan = f.scans.remove(&p);
                self.add_new(p, attrs, scan);
            }
            return Applied::Done;
        }
        let Some(listing) = f.listing else {
            if f.attrs.is_none() {
                self.remove_path(&p);
            }
            return Applied::Done;
        };
        let mut cur = self.current_children(&p);
        for r in &listing.ents {
            let name = &listing.names[r.name_off as usize..][..r.name_len as usize];
            let child = join(&p, name);
            let now = OEnt::new(name, r.kind, r.size, r.mtime);
            match cur.remove(name) {
                // New to the index.
                None => {
                    let scan = f.scans.remove(&child);
                    self.add_new(child, now, scan)
                }
                // The base holds it.
                Some(Some(c)) => {
                    let c = c as usize;
                    let was_kind = self.base.kind()[c];
                    if was_kind & 3 != now.kind & 3 {
                        self.kill_subtree(c as u32);
                        let scan = f.scans.remove(&child);
                        self.add_new(child, now, scan);
                    } else if now.kind & 3 != KIND_DIR && (self.base.size_raw()[c] != enc_size(now.size) || self.base.mtime()[c] != now.mtime) {
                        self.kill(c as u32);
                        self.put(child, now);
                    }
                }
                // The overlay holds it.
                Some(None) => {
                    let old = self.over[&child];
                    if old.kind & 3 != now.kind & 3 {
                        self.drop_over_subtree(&child);
                        let scan = f.scans.remove(&child);
                        self.add_new(child, now, scan);
                    } else if (old.kind, old.size, old.mtime) != (now.kind, now.size, now.mtime) {
                        self.put(child, now);
                    }
                }
            }
        }
        // What is here and no longer on the disk.
        for (_name, c) in cur.into_entries() {
            let child = join(&p, &_name);
            match c {
                Some(c) => self.kill_subtree(c),
                None => self.drop_over_subtree(&child),
            }
        }
        Applied::Done
    }

    /// Apply a batch of watch events. `FILE_ATTRIBUTE_DIRECTORY` selects directory-granular re-listing (fsevents) vs parent re-listing (USN).
    pub fn apply_events(&mut self, events: &[rgy_discovery::UsnRecord]) {
        self.revision += 1;
        for d in self.event_dirs(events) {
            self.apply_dir(&d, false);
        }
    }

    /// Collect sorted, deduplicated in-tree directory paths touched by `events`.
    pub fn event_dirs(&self, events: &[rgy_discovery::UsnRecord]) -> Vec<Vec<u8>> {
        let mut dirs: Vec<Vec<u8>> = Vec::new();
        let check_excl = self.walk_options.is_active();
        for e in events {
            let p: Vec<u8> = e.name.as_bytes().iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect();
            if !self.in_tree(&p) {
                continue;
            }
            let is_dir = e.file_attributes & rgy_discovery::FILE_ATTRIBUTE_DIRECTORY != 0;
            if check_excl && self.is_path_excluded(&p, is_dir) {
                continue;
            }
            if is_dir {
                dirs.push(normalize(&p));
            } else {
                let cut = p.iter().rposition(|&b| b == b'/').unwrap_or(0);
                let min_keep = if p.len() >= 3 && p[1] == b':' && p[2] == b'/' && p[0].is_ascii_alphabetic() { 3 } else { 1 };
                let parent = p[..cut.max(min_keep)].to_vec();
                if check_excl && self.is_path_excluded(&parent, true) {
                    continue;
                }
                dirs.push(parent);
            }
        }
        dirs.sort();
        dirs.dedup();
        dirs
    }

    /// The read-side half of [`Live::apply_events`]: reads directory listings and new subtrees from disk without taking `&mut self`.
    pub fn fetch_events(&self, events: &[rgy_discovery::UsnRecord]) -> Vec<Fetched> {
        let dirs = self.event_dirs(events);
        let mut out = Vec::with_capacity(dirs.len());
        for d in dirs {
            out.push(self.fetch(&d, false));
        }
        out
    }

    /// The write-side half of [`Live::apply_events`]: applies pre-fetched events strictly in memory.
    pub fn apply_fetched_events(&mut self, fetched: Vec<Fetched>) {
        self.revision += 1;
        for f in fetched {
            self.apply(f);
        }
    }

    fn in_tree(&self, path: &[u8]) -> bool {
        if self.root == b"/" {
            return true;
        }
        match strip_tree_prefix(path, self.root.as_slice()) {
            Some(rest) => rest.is_empty() || self.root.ends_with(b"/") || rest.starts_with(b"/"),
            None => false,
        }
    }

    /// Consume a watch feed continuously; shared-lock daemons should apply one batch per lock.
    pub fn run_watch_feed(&mut self, watch: &mut dyn rgy_discovery::Watch, root: &[u8]) -> Result<(), String> {
        loop {
            match watch.next_batch()? {
                rgy_discovery::ChangeBatch::Events(events) => self.apply_events(&events),
                rgy_discovery::ChangeBatch::Rescan => {
                    self.apply_dir(root, true);
                }
            }
        }
    }

    /// Add an entry and, if it is a folder, its subtree.
    fn add_new(&mut self, path: Vec<u8>, e: OEnt, scan: Option<Vec<Listing>>) {
        let is_dir = e.kind & 3 == KIND_DIR && e.kind & FLAG_MOUNT == 0;
        self.put(path.clone(), e);
        if !is_dir {
            return;
        }
        let ls = scan.unwrap_or_else(|| {
            if self.walk_options.is_active() {
                let rel = self.rel_of(&path);
                walk::scan_subtree_with_options(&path, rel.as_deref().unwrap_or(&[]), 4, &self.walk_options, self.root_scope.as_ref())
            } else {
                walk::scan(&path, 4)
            }
        });
        for_each_path(&ls, &path, |p, r| {
            let e = OEnt::new(&p, r.kind, r.size, r.mtime);
            self.put(p, e);
        });
    }

    /// The folders whose listing may have changed since a wall-clock second:
    pub fn changed_dirs(&self, since: u32) -> Vec<Vec<u8>> {
        let idx = &self.base;
        let de = idx.dir_entry();
        let check = |p: &[u8]| !walk::blocked(p) && lstat(p).is_some_and(|o| o.mtime >= since);
        let mut out: Vec<Vec<u8>> = rgy_par::map_collect_with(idx.d.saturating_sub(1), 1024, |ki| {
            let k = ki + 1;
            if self.is_dead(de[k]) {
                return None;
            }
            let mut buf = Vec::new();
            idx.path(de[k] as usize, &mut buf);
            let on_disk = self.openable(&buf);
            check(&on_disk).then_some(on_disk)
        })
        .into_iter()
        .flatten()
        .collect();
        out.extend(self.over.iter().filter(|(p, o)| o.kind & 3 == KIND_DIR && o.kind & FLAG_MOUNT == 0 && check(p)).map(|(p, _)| p.clone()));
        let root = self.openable(b"/");
        if lstat(&root).is_some_and(|o| o.mtime >= since) {
            out.push(root);
        }
        out.sort();
        out
    }

    /// Everything alive, as listings for [`Index::build`].
    pub fn to_listings(&self) -> Vec<Listing> {
        // Translate overlay keys into root-relative base space before grouping by parent.
        let mut by_parent: Vec<Overlay> = Vec::new();
        for (k, v) in &self.over {
            let Some(bp) = self.base_path(k) else { continue };
            let cut = bp.iter().rposition(|&b| b == b'/').unwrap_or(0);
            let parent: Vec<u8> = if cut == 0 { b"/".to_vec() } else { bp[..cut].to_vec() };
            let name = bp[cut + 1..].to_vec();
            by_parent.push((parent, name, *v));
        }
        by_parent.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Vec::new();
        // (the base folder id if the base still has it, the path, the listing id)
        let mut stack: Vec<(Option<u32>, Vec<u8>, u32)> = vec![(Some(0), b"/".to_vec(), 0)];
        let mut next = 1u32;
        while let Some((bd, path, id)) = stack.pop() {
            let mut l = Listing { id, names: Vec::new(), ents: Vec::new() };
            let mut push = |l: &mut Listing, name: &[u8], kind: u8, size: u64, mtime: u32, child_path: Option<Vec<u8>>, bdir: Option<u32>| {
                let child = match child_path {
                    Some(cp) => {
                        let c = next;
                        next += 1;
                        stack.push((bdir, cp, c));
                        c
                    }
                    None => NONE,
                };
                l.ents.push(RawEnt { name_off: l.names.len() as u32, name_len: name.len() as u16, kind, size, mtime, child });
                l.names.extend_from_slice(name);
            };
            if let Some(d) = bd {
                for c in self.base.children(d) {
                    if self.is_dead(c as u32) {
                        continue;
                    }
                    let name = self.base.name(c);
                    let k = self.base.kind()[c];
                    let sub = self.base.dir_of(c as u32);
                    let cp = sub.map(|_| {
                        let mut p = Vec::new();
                        self.base.path(c, &mut p);
                        p
                    });
                    push(&mut l, name, k, self.base.size_of(c), self.base.mtime()[c], cp, sub);
                }
            }
            if let Some(kids) = overlay_children(&by_parent, &path) {
                for &(_, ref name, o) in kids {
                    let descend = o.kind & 3 == KIND_DIR && o.kind & FLAG_MOUNT == 0;
                    push(&mut l, name, o.kind, o.size, o.mtime, descend.then(|| join(&path, name)), None);
                }
            }
            out.push(l);
        }
        out
    }
}

type Overlay = (Vec<u8>, Vec<u8>, OEnt);

fn overlay_children<'a>(by_parent: &'a [Overlay], path: &[u8]) -> Option<&'a [Overlay]> {
    let start = by_parent.partition_point(|e| e.0.as_slice() < path);
    let end = by_parent.partition_point(|e| e.0.as_slice() <= path);
    (start < end).then(|| &by_parent[start..end])
}

pub fn for_each_path(ls: &[Listing], root: &[u8], mut f: impl FnMut(Vec<u8>, &RawEnt)) {
    let n = ls.iter().map(|l| l.id as usize + 1).max().unwrap_or(0);
    let mut by_id: Vec<Option<&Listing>> = vec![None; n];
    for l in ls {
        by_id[l.id as usize] = Some(l);
    }
    let mut stack = vec![(0u32, root.to_vec())];
    while let Some((id, path)) = stack.pop() {
        let Some(l) = by_id.get(id as usize).copied().flatten() else { continue };
        for r in &l.ents {
            let p = join(&path, &l.names[r.name_off as usize..][..r.name_len as usize]);
            if r.child != NONE {
                stack.push((r.child, p.clone()));
            }
            f(p, r);
        }
    }
}

/// Normalize separators to `/` and strip trailing slashes (preserving drive root `C:/`).
pub(crate) fn normalize(path: &[u8]) -> Vec<u8> {
    let mut p: Vec<u8> = path.iter().map(|&b| if b == b'\\' { b'/' } else { b }).collect();
    while p.len() > 1 && p.last() == Some(&b'/') {
        if p.len() == 3 && p[1] == b':' && p[0].is_ascii_alphabetic() {
            break;
        }
        p.pop();
    }
    p
}

fn strip_tree_prefix<'a>(path: &'a [u8], root: &[u8]) -> Option<&'a [u8]> {
    if path.len() < root.len() {
        return None;
    }
    let (head, tail) = path.split_at(root.len());
    #[cfg(windows)]
    let matches = head.eq_ignore_ascii_case(root);
    #[cfg(not(windows))]
    let matches = head == root;
    if matches { Some(tail) } else { None }
}

pub fn join(dir: &[u8], name: &[u8]) -> Vec<u8> {
    rgy_discovery::path::join(dir, name)
}

/// The key range holding everything strictly under a path.
fn subtree_bounds(path: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let lo = join(path, b"");
    let mut hi = lo.clone();
    *hi.last_mut().unwrap() += 1; // '/' + 1 == '0'
    (lo, hi)
}

/// Stat without following symlinks.
pub fn lstat(path: &[u8]) -> Option<OEnt> {
    let s = rgy_discovery::dir::stat(path)?;
    Some(OEnt::new(path, s.kind, s.size, s.mtime))
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use crate::name_index::Index;
    use crate::name_query::{Hit, Query, Searcher};
    use alloc::format;
    use alloc::vec;
    use rgy_discovery::{PortableSource, Source};
    extern crate std;

    fn tree(tag: &str) -> (std::path::PathBuf, Vec<u8>) {
        let dir = std::env::temp_dir().join(format!("rgy_live_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("only.txt"), b"hello\n").unwrap();
        let root = dir.to_string_lossy().into_owned().into_bytes();
        (dir, root)
    }

    fn base(root: &[u8]) -> Index {
        let src = PortableSource::new(root.to_vec(), 2);
        Index::build(src.enumerate().unwrap(), 0, 1, b"/")
    }

    fn live(root: &[u8]) -> Live {
        Live::with_root(base(root), root)
    }

    fn hits(live: &Live, query: &str) -> Vec<Hit> {
        let s = Searcher { live };
        s.search_uncapped(&Query::parse(query, "").expect("parses"))
    }

    fn folder_changed(root: &[u8]) -> Vec<rgy_discovery::UsnRecord> {
        vec![rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 1,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: String::from_utf8(root.to_vec()).unwrap(),
        }]
    }

    #[test]
    fn a_re_listed_folder_answers_each_file_once() {
        let (dir, root) = tree("dup");
        let mut live = live(&root);
        assert_eq!(hits(&live, "only").len(), 1, "the snapshot answers the file once");

        live.apply_events(&folder_changed(&root));

        assert_eq!(hits(&live, "only").len(), 1, "the re-listed file is answered once, not twice");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_file_stops_being_answered() {
        let (dir, root) = tree("gone");
        let mut live = live(&root);
        assert_eq!(hits(&live, "only").len(), 1);

        std::fs::remove_file(dir.join("only.txt")).unwrap();
        live.apply_events(&folder_changed(&root));

        assert_eq!(hits(&live, "only").len(), 0, "the deleted file is not answered");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_in_another_tree_is_not_applied() {
        let (dir, root) = tree("other");
        let mut live = live(&root);
        std::fs::write(dir.join("only.txt"), b"hello\n").unwrap();

        let outside = std::env::temp_dir().join(format!("rgy_elsewhere_{}", std::process::id()));
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("other.txt"), b"other\n").unwrap();
        let name = outside.to_string_lossy().into_owned();

        live.apply_events(&[rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 1,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: rgy_discovery::FILE_ATTRIBUTE_DIRECTORY,
            name: name.clone(),
        }]);

        assert!(live.over.is_empty(), "another tree's change was applied: {:?}", live.over.keys().collect::<Vec<_>>());
        let _ = std::fs::remove_dir_all(&outside);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_overlay_survives_the_rebuild() {
        let (dir, root) = tree("rebuild");
        let mut live = live(&root);
        live.apply_events(&folder_changed(&root));

        let rebuilt = Index::build(live.to_listings(), 0, 1, b"/");
        let live2 = Live::with_root(rebuilt, &root);
        assert_eq!(hits(&live2, "only").len(), 1, "the file is still there after the rebuild");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_live_forest_is_checked() {
        let dir = std::env::temp_dir().join(format!("rgy_forest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/inner.txt"), b"hi\n").unwrap();
        let root = dir.to_string_lossy().into_owned().into_bytes();
        let live = live(&root);
        assert_eq!(live.validate_forest(), Ok(()), "a live set over a real tree is a forest: {:?}", live.validate_forest());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn walk_options_filter_live_events_and_new_subtrees() {
        let dir = std::env::temp_dir().join(format!("rgy_live_excl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("AppData/Local/Temp/pw1")).unwrap();
        std::fs::write(dir.join("src/keep.rs"), b"fn main() {}\n").unwrap();
        std::fs::write(dir.join("AppData/Local/Temp/pw1/cache"), b"junk").unwrap();
        let root = dir.to_string_lossy().into_owned().into_bytes();

        let opts = rgy_discovery::ignore::WalkOptions {
            profile: rgy_discovery::ignore::ExclusionProfile::Dev,
            excludes: alloc::vec![b"AppData/Local/Temp/".to_vec()],
            ..Default::default()
        };
        let src = PortableSource::with_options(root.clone(), 2, opts.clone());
        let mut live = Live::with_root(Index::build(src.enumerate().unwrap(), 0, 1, b"/"), &root);
        live.set_walk_options(opts);

        // Events strictly inside an excluded folder are dropped before any disk listing.
        let temp_ev = vec![rgy_discovery::UsnRecord {
            file_reference: 0,
            parent_reference: 0,
            usn: 1,
            reason: rgy_discovery::USN_REASON_FILE_CREATE,
            file_attributes: 0,
            name: dir.join("AppData/Local/Temp/pw1/new_cache").to_string_lossy().into_owned(),
        }];
        assert!(live.event_dirs(&temp_ev).is_empty());

        // Refreshing a parent folder does not re-add excluded `node_modules` or `Temp`.
        std::fs::create_dir_all(dir.join("src/node_modules/pkg")).unwrap();
        std::fs::write(dir.join("src/node_modules/pkg/index.js"), b"x").unwrap();
        std::fs::write(dir.join("src/new.rs"), b"pub fn f() {}\n").unwrap();
        live.apply_dir(&dir.join("src").to_string_lossy().into_owned().into_bytes(), false);

        assert!(live.over.keys().any(|k| k.ends_with(b"src/new.rs")));
        assert!(!live.over.keys().any(|k| k.windows(12).any(|w| w == b"node_modules")));
        assert!(!live.is_path_excluded(&dir.join("src/new.rs").to_string_lossy().into_owned().into_bytes(), false));
        assert!(live.is_path_excluded(&dir.join("AppData/Local/Temp/pw1").to_string_lossy().into_owned().into_bytes(), true));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
