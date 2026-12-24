// SPDX-License-Identifier: AGPL-3.0-only

//! Change sources, over the core's `ChangeSource` trait.
//!
//! A change source answers one question: *what changed under this root?*
//! — and the answer is a stream of [`ChangeEvent`]s, each with the
//! platform's own **sequence number**. The sequence is what orders the
//! events: a wall clock must never decide what is fresh, and a clock that
//! jumps backwards must not be able to reorder the index.
//!
//! # The sources, and what each one is
//!
//! * [`PollingSource`] — the **correctness floor**. It walks the tree and
//!   compares a metadata signature against what it remembers, so it always
//!   finds a change and it costs a walk to do it. Every other source is an
//!   optimisation over this one: an event-driven source that says nothing
//!   must still be checked against it, because "the feed was quiet" and
//!   "nothing happened" are not the same statement.
//! * [`InotifySource`] — the Linux event source, over `inotify(7)`, with
//!   the calls declared by hand.
//! * [`FseventsSource`] — a stub for macOS.
//! * [`UsnSource`] — a stub for Windows.
//!
//! The two stubs are stubs **on purpose**. A CoreFoundation binding and a
//! USN journal binding cannot be written and then *tested* here, and an
//! untested binding is a source of wrong answers rather than of no
//! answers. What each of them would do is written down instead — see
//! [`UsnSource`], which carries the exact journal calls the design names.
//!
//! # The change vocabulary is the discovery seam's
//!
//! The USN record shape and the reason bits belong to `rgy-discovery`,
//! which already owns them so that `name-core` can apply live updates
//! without depending on a platform backend. This crate converts those
//! records into the core's events and does not invent a second vocabulary.

#[cfg(feature = "std")]
use alloc::vec::Vec;

use rgy_core::traits::{ChangeEvent, ChangeKind, PathBytes};

#[cfg(feature = "std")]
use rgy_core::traits::{ChangeSink, ChangeSource};

#[cfg(feature = "std")]
use crate::adapters::error::PlatformError;

// ---- the USN conversion ----------------------------------------------------

/// The event a USN record stands for.
///
/// The reason bits are the record's own `reason` field — a `u32` of flags —
/// and the record's `usn` is a `u64`: the two are different numbers with
/// different jobs, and reading the flags out of the USN (by truncating it
/// to 32 bits) is a bug that reads as "every record is a modification".
///
/// The path is the record's **name**: a USN record carries the name of the
/// file and the reference number of its parent, not the parent's path. A
/// caller that knows the parent spells the whole path with
/// [`event_from_usn_in`].
pub fn event_from_usn(record: &rgy_discovery::UsnRecord) -> ChangeEvent {
    event_from_usn_at(record, 0)
}

/// The event a USN record stands for, with the time it was observed.
///
/// `observed_ns` is for diagnostics only. The ordering is `seq`, the
/// record's own USN.
pub fn event_from_usn_at(record: &rgy_discovery::UsnRecord, observed_ns: u64) -> ChangeEvent {
    let reason = record.reason;
    let kind = if reason & rgy_discovery::USN_REASON_FILE_DELETE != 0 {
        ChangeKind::Deleted
    } else if reason
        & (rgy_discovery::USN_REASON_RENAME_OLD_NAME | rgy_discovery::USN_REASON_RENAME_NEW_NAME)
        != 0
    {
        ChangeKind::Renamed
    } else if reason & rgy_discovery::USN_REASON_FILE_CREATE != 0 {
        ChangeKind::Created
    } else {
        ChangeKind::Modified
    };
    ChangeEvent {
        kind,
        path: PathBytes(record.name.as_bytes().to_vec()),
        old_path: None,
        // The record carries the MFT file reference number, and the volume
        // is not in it: the volume has to come from the handle the journal
        // was read from.
        file_id: Some(record.file_reference),
        // The USN is the sequence: it is what orders the events, and it is
        // a u64, and it is not the reason bits.
        seq: record.usn,
        observed_ns,
    }
}

/// The event a USN record stands for, with the path of the parent folder.
///
/// The name in the record is the name of the file; the path of the file is
/// the parent's path and the name joined. The join is the discovery
/// seam's, and `/` is the separator the tree speaks everywhere.
pub fn event_from_usn_in(record: &rgy_discovery::UsnRecord, parent: &[u8]) -> ChangeEvent {
    let mut event = event_from_usn_at(record, 0);
    event.path = PathBytes(rgy_discovery::path::join(parent, record.name.as_bytes()));
    event
}

// ---- the polling source ----------------------------------------------------

/// The change source that walks the tree and compares signatures.
///
/// This is the correctness floor: it finds every change, at the cost of a
/// walk. The event-driven sources are optimisations over it, and a change
/// they miss is a change this one still finds.
///
/// # What it compares
///
/// The **metadata signature** — the size, the modification time, the change
/// time, the mode and the identity of the file — is the decision key of
/// the design (§6.3). A file whose signature did not move is not
/// re-hashed and not re-extracted: the bytes are the same bytes.
///
/// # What it reports
///
/// A path that was not there before is **created**; a path whose
/// signature moved is **modified**; a path that was there and is not any
/// more is **deleted**. Each change is reported **once**: the state is
/// updated as the event is delivered, so the next poll says nothing about
/// it.
#[cfg(feature = "std")]
pub struct PollingSource {
    root: std::path::PathBuf,
    /// What is known about every file under the root.
    state: std::collections::BTreeMap<Vec<u8>, EntryState>,
    /// The paths of the last walk, and nothing else.
    ///
    /// The state is the tree as the source last DELIVERED it, and a poll
    /// that runs out of budget delivers only part of it. The walk itself
    /// is never partial -- it visits every file -- so the paths it saw
    /// are kept apart, and a caller can ask what the tree no longer
    /// holds.
    seen_paths: std::collections::BTreeSet<Vec<u8>>,
    /// The sequence number of the last event handed out.
    seq: u64,
    /// Whether the next poll is a full sweep.
    needs_sweep: bool,
    /// Optional profile-based walk exclusions (`ExclusionProfile::Dev`, etc.).
    walk_options: rgy_discovery::ignore::WalkOptions,
    /// Skip OS/system directories and swap files when scanning from a drive/root.
    skip_os_dirs: bool,
    /// Skip common unindexable binary, media, model, and archive extensions.
    skip_binary_exts: bool,
    /// Skip empty files and files larger than this byte cap (read from directory listing).
    max_file_bytes: Option<u64>,
    /// Normalized absolute directory paths to exclude (e.g. `index_root`).
    excluded_paths: Vec<Vec<u8>>,
}

/// What the source remembers about one file.
#[cfg(feature = "std")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EntryState {
    metadata: rgy_core::traits::FileMetadata,
    signature: u64,
}

#[cfg(feature = "std")]
impl PollingSource {
    /// A source over a root, with nothing remembered about it.
    ///
    /// The first poll reports every file under the root as **created**:
    /// the source has not seen the tree, so everything in it is new to it.
    /// A caller that already has an index wants the other behaviour, and
    /// [`PollingSource::prime`] gives it: the tree is recorded without an
    /// event, and only what changes afterwards is reported.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self {
            root: root.into(),
            state: std::collections::BTreeMap::new(),
            seen_paths: std::collections::BTreeSet::new(),
            seq: 0,
            needs_sweep: false,
            walk_options: rgy_discovery::ignore::WalkOptions::default(),
            skip_os_dirs: false,
            skip_binary_exts: false,
            max_file_bytes: None,
            excluded_paths: Vec::new(),
        }
    }

    /// Attach discovery exclusion profile options to directory traversal.
    pub fn with_walk_options(mut self, options: rgy_discovery::ignore::WalkOptions) -> Self {
        self.walk_options = options;
        self
    }

    /// Skip OS/system directories and swap files (recommended when syncing from `/` or `C:\`).
    pub fn with_skip_os_dirs(mut self, skip: bool) -> Self {
        self.skip_os_dirs = skip;
        self
    }

    /// Skip common unindexable binary, media, model, and archive extensions before stating.
    pub fn with_skip_binary_exts(mut self, skip: bool) -> Self {
        self.skip_binary_exts = skip;
        self
    }

    /// Skip empty files (`size == 0`) and files larger than `max` bytes before stating.
    pub fn with_max_file_bytes(mut self, max: u64) -> Self {
        self.max_file_bytes = Some(max);
        self
    }

    /// Exclude a specific directory subtree (such as the index store itself) from walking.
    pub fn with_excluded_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        let p = path.into();
        let raw_norm = normalize_sep_bytes(trim_trailing_seps(p.as_os_str().as_encoded_bytes()));
        let canon_norm = normalize_exclude_bytes(&p);
        for candidate in [raw_norm, canon_norm] {
            if !candidate.is_empty() && !self.matches_excluded(&candidate) {
                self.excluded_paths.push(candidate);
            }
        }
        self
    }

    /// The root the source watches.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Record the tree as it is now, without reporting anything.
    ///
    /// The number of files recorded is the answer: a caller that has just
    /// built an index calls this, and from then on only the changes are
    /// reported.
    pub fn prime(&mut self) -> Result<usize, PlatformError> {
        let mut seen = std::collections::BTreeMap::new();
        self.walk(&mut seen)?;
        self.state = seen;
        Ok(self.state.len())
    }

    /// Whether the feed lost its history and the tree has to be swept.
    ///
    /// A polling source never loses its history — it *is* the history —
    /// so this is always false. It is here because a caller that has to
    /// choose between the event sources and this one asks the same
    /// question of all of them.
    pub fn needs_rescan(&self) -> bool {
        self.needs_sweep
    }

    /// The files that are GONE, given what the index holds.
    ///
    /// The source's history is a process's memory: it starts empty on
    /// every run, so between two runs it cannot notice that a file
    /// vanished. The INDEX knows — it holds the path of every file it
    /// indexed — so the caller hands those paths over and the source
    /// answers with the ones the tree no longer holds.
    ///
    /// The answer is the file's IDENTITY and its path: the identity is
    /// the one the index stored, and the deletion has to carry it, or the
    /// index drops a file nobody named and keeps the one that is gone.
    ///
    /// The walk is never partial, so the answer is never a guess: it is
    /// the difference between two complete readings of the tree.
    pub fn vanished(&self, known: &[(u64, Vec<u8>)]) -> Vec<(u64, Vec<u8>)> {
        known
            .iter()
            .filter(|(_, path)| !self.seen_paths.contains(path.as_slice()))
            .cloned()
            .collect()
    }

    /// The files under the root, and what is known about each.
    ///
    /// The listing is the discovery seam's (`rgy-discovery`'s directory
    /// reader): the tree has one answer to "what is in this folder", and
    /// a second one here would be a second answer. The metadata is the
    /// platform's own reading, because the signature needs the identity
    /// and the nanosecond times, and the seam's listing does not carry
    /// them.
    fn walk(
        &self,
        out: &mut std::collections::BTreeMap<Vec<u8>, EntryState>,
    ) -> Result<(), PlatformError> {
        self.walk_visit(|path| {
            // The platform's own reading of the file, the same one the
            // filesystem gives: the identity is part of it.
            let Ok(metadata) = crate::adapters::fs::stat_of(&path) else {
                // An entry whose metadata cannot be read is not an
                // entry.
                return;
            };
            let signature = signature_of(&metadata);
            out.insert(
                path,
                EntryState {
                    metadata,
                    signature,
                },
            );
        });
        Ok(())
    }

    /// Stream candidate file paths under `root` in batches without calling `stat_of`
    /// or retaining `BTreeMap` / `BTreeSet` / `Pending` snapshots in memory.
    pub fn walk_paths_batched(
        &self,
        batch_size: usize,
        mut on_batch: impl FnMut(Vec<Vec<u8>>),
    ) -> Result<usize, PlatformError> {
        let cap = batch_size.max(1);
        let mut batch = Vec::with_capacity(cap);
        let mut total = 0usize;
        self.walk_visit(|path| {
            total += 1;
            batch.push(path);
            if batch.len() >= cap {
                on_batch(core::mem::take(&mut batch));
                batch = Vec::with_capacity(cap);
            }
        });
        if !batch.is_empty() {
            on_batch(batch);
        }
        Ok(total)
    }

    fn walk_visit(&self, mut on_file: impl FnMut(Vec<u8>)) {
        let root_alias = if self.excluded_paths.is_empty() {
            None
        } else {
            let raw_root = normalize_sep_bytes(trim_trailing_seps(&path_bytes(&self.root)));
            let canon_root = normalize_exclude_bytes(&self.root);
            if !raw_root.is_empty()
                && !canon_root.is_empty()
                && !paths_equal(&raw_root, &canon_root)
            {
                Some((raw_root, canon_root))
            } else {
                None
            }
        };
        let alias = root_alias
            .as_ref()
            .map(|(raw, canon)| (raw.as_slice(), canon.as_slice()));
        let mut stack = vec![path_bytes(&self.root)];
        while let Some(dir) = stack.pop() {
            let Some(list) = rgy_discovery::dir::list_dir(&dir) else {
                // A folder that cannot be read is left out of the tree,
                // the way the seam leaves it out: it is not there as far
                // as the walk is concerned.
                continue;
            };
            for (name, stat) in list.names.iter().zip(list.stats.iter()) {
                let path = rgy_discovery::path::join(&dir, name);
                let is_dir = stat.kind == rgy_discovery::walk::KIND_DIR;
                if is_dir {
                    if self.walk_options.profile.excludes_dir(name)
                        || (self.skip_os_dirs && (name.starts_with(b".") || is_os_dir(name)))
                        || self.is_excluded_path(&path, alias)
                    {
                        continue;
                    }
                    stack.push(path);
                    continue;
                }
                if self.walk_options.no_symlinks && stat.kind & 3 == rgy_discovery::walk::KIND_LINK
                {
                    continue;
                }
                if self.walk_options.profile.excludes_file(name) {
                    continue;
                }
                if self.skip_os_dirs && stat.kind != rgy_discovery::walk::KIND_FILE {
                    continue;
                }
                if self.skip_os_dirs && is_os_swap_file(name) {
                    continue;
                }
                if let Some(max) = self.max_file_bytes
                    && (stat.size == 0 || stat.size > max)
                {
                    continue;
                }
                if self.skip_binary_exts && is_unindexable_binary_ext(name) {
                    continue;
                }
                on_file(path);
            }
        }
    }

    fn matches_excluded(&self, norm: &[u8]) -> bool {
        self.excluded_paths
            .iter()
            .any(|excl| paths_equal(norm, excl))
    }

    fn is_excluded_path(&self, path: &[u8], root_alias: Option<(&[u8], &[u8])>) -> bool {
        if self.excluded_paths.is_empty() {
            return false;
        }
        let norm = normalize_sep_bytes(trim_trailing_seps(path));
        if self.matches_excluded(&norm) {
            return true;
        }
        if let Some((raw_root, canon_root)) = root_alias
            && norm.len() >= raw_root.len()
            && paths_equal(&norm[..raw_root.len()], raw_root)
            && (norm.len() == raw_root.len()
                || norm[raw_root.len()] == b'/'
                || raw_root.ends_with(b"/"))
        {
            let suffix = norm[raw_root.len()..]
                .strip_prefix(b"/")
                .unwrap_or(&norm[raw_root.len()..]);
            let mut aliased = Vec::with_capacity(canon_root.len() + 1 + suffix.len());
            aliased.extend_from_slice(canon_root);
            if !suffix.is_empty() {
                if !canon_root.ends_with(b"/") {
                    aliased.push(b'/');
                }
                aliased.extend_from_slice(suffix);
            }
            if self.matches_excluded(&aliased) {
                return true;
            }
        }
        false
    }

    /// The next sequence number.
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// The digest of the remembered state.
    fn state_digest(&self) -> u64 {
        let mut h = rgy_core::hash::FnvHasher::default();
        use core::hash::Hasher;
        for (path, entry) in &self.state {
            h.write(&(path.len() as u64).to_le_bytes());
            h.write(path);
            h.write(&entry.signature.to_le_bytes());
        }
        rgy_core::hash::mix64(h.finish())
    }
}

#[cfg(feature = "std")]
impl ChangeSource for PollingSource {
    type Error = PlatformError;

    fn poll(&mut self, budget: usize, out: &mut dyn ChangeSink) -> Result<usize, Self::Error> {
        let mut seen = std::collections::BTreeMap::new();
        self.walk(&mut seen)?;
        // The paths the walk saw: the tree as it is NOW, whatever the
        // budget lets this poll deliver. A caller that asks what is gone
        // compares the index's paths against these.
        self.seen_paths = seen.keys().cloned().collect();

        // The differences, in one list, sorted by path so that the order
        // of two polls of the same tree is the same.
        let sweeping = self.needs_sweep;
        let mut pending: Vec<Pending> = Vec::new();
        for (path, entry) in &seen {
            match self.state.get(path) {
                None => pending.push(Pending::Upsert {
                    path: path.clone(),
                    entry: *entry,
                    kind: ChangeKind::Created,
                }),
                Some(old) if old.signature != entry.signature => {
                    pending.push(Pending::Upsert {
                        path: path.clone(),
                        entry: *entry,
                        kind: ChangeKind::Modified,
                    });
                }
                Some(_) if sweeping => {
                    // A sweep reports everything, changed or not: the
                    // caller is rebuilding its picture of the tree.
                    pending.push(Pending::Upsert {
                        path: path.clone(),
                        entry: *entry,
                        kind: ChangeKind::Created,
                    });
                }
                Some(_) => {}
            }
        }
        for (path, entry) in &self.state {
            if !seen.contains_key(path) {
                pending.push(Pending::Delete {
                    path: path.clone(),
                    entry: *entry,
                });
            }
        }
        pending.sort_by(|a, b| a.path().cmp(b.path()));

        let mut count = 0usize;
        let mut exhausted = false;
        for item in pending {
            if count >= budget {
                exhausted = true;
                break;
            }
            let event = match &item {
                Pending::Upsert { path, entry, kind } => ChangeEvent {
                    kind: *kind,
                    path: PathBytes(path.clone()),
                    old_path: None,
                    file_id: Some(crate::adapters::ids::file_id_of(&entry.metadata, path)),
                    seq: self.next_seq(),
                    observed_ns: 0,
                },
                Pending::Delete { path, entry } => ChangeEvent {
                    kind: ChangeKind::Deleted,
                    path: PathBytes(path.clone()),
                    old_path: None,
                    file_id: Some(crate::adapters::ids::file_id_of(&entry.metadata, path)),
                    seq: self.next_seq(),
                    observed_ns: 0,
                },
            };
            out.push(event)?;
            // The state moves with the event: what was reported is what is
            // now known, and the next poll has nothing to say about it.
            match item {
                Pending::Upsert { path, entry, .. } => {
                    self.state.insert(path, entry);
                }
                Pending::Delete { path, .. } => {
                    self.state.remove(&path);
                }
            }
            count += 1;
        }
        // The sweep is over when every change was delivered. A poll that
        // ran out of budget leaves it standing, so the rest of the tree is
        // still to come.
        if !exhausted {
            self.needs_sweep = false;
        }
        Ok(count)
    }

    /// The resume token.
    ///
    /// A polling source cannot be resumed: the state it would need is one
    /// entry per file, and the token is at most 64 bytes. The token is
    /// therefore a **witness** — it says "this source had a state, and
    /// that state is gone" — and restoring one makes the next poll a full
    /// sweep.
    fn checkpoint(&self, out: &mut [u8]) -> usize {
        const MAGIC: &[u8; 8] = b"RGYPL01\0";
        const LEN: usize = 24;
        if out.len() < LEN {
            return 0;
        }
        out[..8].copy_from_slice(MAGIC);
        out[8..16].copy_from_slice(&(self.state.len() as u64).to_le_bytes());
        out[16..24].copy_from_slice(&self.state_digest().to_le_bytes());
        LEN
    }

    /// Restore a resume token.
    ///
    /// An empty token is nothing to restore. A token that is not one of
    /// ours is refused. A token of ours says the state is gone, and the
    /// next poll is a full sweep.
    fn restore(&mut self, token: &[u8]) -> Result<(), Self::Error> {
        const MAGIC: &[u8; 8] = b"RGYPL01\0";
        const LEN: usize = 24;
        if token.is_empty() {
            return Ok(());
        }
        if token.len() < LEN || &token[..8] != MAGIC {
            return Err(PlatformError::new(
                "the resume token is not a polling source's",
            ));
        }
        self.needs_sweep = true;
        Ok(())
    }
}

/// One change, waiting to be delivered.
#[cfg(feature = "std")]
enum Pending {
    Upsert {
        path: Vec<u8>,
        entry: EntryState,
        kind: ChangeKind,
    },
    Delete {
        path: Vec<u8>,
        entry: EntryState,
    },
}

#[cfg(feature = "std")]
impl Pending {
    fn path(&self) -> &[u8] {
        match self {
            Self::Upsert { path, .. } | Self::Delete { path, .. } => path,
        }
    }
}

/// The signature of a file's metadata — the decision key of the design.
///
/// The identity is part of it: a file that was replaced by another file
/// with the same size and the same time is a different file, and the
/// signature has to say so.
pub fn signature_of(meta: &rgy_core::traits::FileMetadata) -> u64 {
    rgy_core::hash::metadata_signature(
        meta.size,
        meta.mtime_ns,
        meta.ctime_ns,
        meta.mode,
        meta.volume_id,
        meta.file_number,
    )
}

/// The bytes of a path, as the tree spells them.
#[cfg(feature = "std")]
fn path_bytes(path: &std::path::Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

// ---- the inotify source ----------------------------------------------------

/// The Linux change source: `inotify(7)`.
///
/// The calls are declared by hand — `inotify_init1`, `inotify_add_watch`
/// and `read` — the way `crates/discovery/src/file.rs` declares the file
/// layer. There is no crate to bring them in from.
///
/// # The limits, and what the source does about them
///
/// The kernel queues at most `max_queued_events` events (16 384 by
/// default) and drops the rest when the queue overflows. The overflow is
/// reported by the kernel as `IN_Q_OVERFLOW`, and it is the one event that
/// means **the feed lost history**: the tree has to be swept, because
/// there is no way to know what was missed. [`InotifySource::needs_rescan`]
/// says so.
///
/// The watch count is the number of **directories**, not of files: one
/// watch per directory, and a directory created under the tree is watched
/// as it appears.
#[cfg(all(feature = "std", target_os = "linux"))]
pub struct InotifySource {
    fd: core::ffi::c_int,
    root: std::path::PathBuf,
    watches: std::collections::HashMap<core::ffi::c_int, Watched>,
    /// The moves that have not been paired yet: the cookie names them.
    pending_moves: std::collections::HashMap<u32, std::path::PathBuf>,
    buffer: Vec<u8>,
    /// The bytes that were read from the kernel and not delivered yet.
    leftover: Vec<u8>,
    overflowed: bool,
    seq: u64,
}

/// One watched directory.
#[cfg(all(feature = "std", target_os = "linux"))]
#[derive(Debug, Clone)]
struct Watched {
    path: std::path::PathBuf,
    bytes: Vec<u8>,
}

#[cfg(all(feature = "std", target_os = "linux"))]
impl InotifySource {
    /// A source over a root, with a watch on every directory under it.
    ///
    /// The watch on every directory is what the design asks for: inotify
    /// watches directories, not trees.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Result<Self, PlatformError> {
        use crate::adapters::watch::inotify_sys as sys;
        let root = root.into();
        let fd = unsafe { sys::inotify_init1(sys::IN_CLOEXEC | sys::IN_NONBLOCK) };
        if fd < 0 {
            return Err(PlatformError::new(
                "the platform refused the inotify descriptor",
            ));
        }
        let mut source = Self {
            fd,
            root: root.clone(),
            watches: std::collections::HashMap::new(),
            pending_moves: std::collections::HashMap::new(),
            buffer: vec![0u8; sys::BUFFER_BYTES],
            leftover: Vec::new(),
            overflowed: false,
            seq: 0,
        };
        // The root's watch is the one that has to succeed: without it the
        // source would see nothing at all.
        if source.add_watch(&root).is_none() {
            return Err(PlatformError::new(
                "the platform refused the watch on the root",
            ));
        }
        source.watch_tree(&root);
        Ok(source)
    }

    /// The root the source watches.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Whether the feed lost its history and the tree has to be swept.
    pub fn needs_rescan(&self) -> bool {
        self.overflowed
    }

    /// A watch on every directory under `dir`.
    ///
    /// A directory the platform refuses is left unwatched: the source
    /// still sees the tree around it, and a folder that cannot be watched
    /// is one the tree's own walk would also have to leave out.
    fn watch_tree(&mut self, dir: &std::path::Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // A folder is a folder, and a link is a link: the type is read
            // without following it, so a link to a folder is not descended
            // into.
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                self.add_watch(&path);
                self.watch_tree(&path);
            }
        }
    }

    /// A watch on one directory.
    fn add_watch(&mut self, dir: &std::path::Path) -> Option<core::ffi::c_int> {
        use crate::adapters::watch::inotify_sys as sys;
        let bytes = path_bytes(dir);
        let c = rgy_discovery::path::cstring(&bytes)?;
        let wd = unsafe {
            sys::inotify_add_watch(self.fd, rgy_discovery::path::as_c_ptr(&c), sys::WATCH_MASK)
        };
        if wd < 0 {
            return None;
        }
        self.watches.insert(
            wd,
            Watched {
                path: dir.to_path_buf(),
                bytes,
            },
        );
        Some(wd)
    }

    /// The next sequence number.
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
}

#[cfg(all(feature = "std", target_os = "linux"))]
#[cfg(all(feature = "std", target_os = "linux"))]
impl ChangeSource for InotifySource {
    type Error = PlatformError;

    fn poll(&mut self, budget: usize, out: &mut dyn ChangeSink) -> Result<usize, Self::Error> {
        use crate::adapters::watch::inotify_sys as sys;

        let mut count = 0usize;
        // The bytes that were read but not delivered last time come
        // first: the kernel's queue is drained by the read, so a byte that
        // was read and not handed out is gone unless it is kept.
        let mut pending: Vec<u8> = std::mem::take(&mut self.leftover);
        loop {
            let (used, emitted, stopped) = self.deliver(&pending, budget - count, out)?;
            count += emitted;
            if stopped {
                // The rest of the bytes is still to come.
                self.leftover = pending[used..].to_vec();
                break;
            }
            let read = unsafe {
                sys::read(
                    self.fd,
                    self.buffer.as_mut_ptr().cast::<core::ffi::c_void>(),
                    self.buffer.len(),
                )
            };
            if read < 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::WouldBlock {
                    // Nothing has happened: the descriptor is non-blocking,
                    // and this is what it says when there is nothing to
                    // read. The queue is empty, so a move whose other half
                    // never came is a file that left the tree.
                    self.flush_moves(budget - count, out, &mut count)?;
                    break;
                }
                return Err(PlatformError::new(err.to_string()));
            }
            let read = read as usize;
            if read == 0 {
                break;
            }
            pending.drain(..used);
            pending.extend_from_slice(&self.buffer[..read]);
        }
        Ok(count)
    }

    /// The resume token.
    ///
    /// There is none: inotify keeps no position to resume from, and the
    /// events it has queued are gone when the process ends. The tree has
    /// to be swept instead — which is what the discovery seam says about
    /// inotify too.
    fn checkpoint(&self, _out: &mut [u8]) -> usize {
        0
    }

    /// Restore a resume token.
    ///
    /// There is nothing to restore, and asking for it is not an error: a
    /// source that has no history simply has no token.
    fn restore(&mut self, _token: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }
}

#[cfg(all(feature = "std", target_os = "linux"))]
impl InotifySource {
    /// Deliver the events in `bytes`.
    ///
    /// Three answers: the bytes that were consumed, the events that were
    /// handed out, and whether the budget ran out. A caller that stops in
    /// the middle of the bytes has to keep the rest: the kernel's queue is
    /// drained by the read, so the bytes that were read and not delivered
    /// are gone unless they are kept.
    fn deliver(
        &mut self,
        bytes: &[u8],
        budget: usize,
        out: &mut dyn ChangeSink,
    ) -> Result<(usize, usize, bool), PlatformError> {
        use crate::adapters::watch::inotify_sys as sys;

        let mut count = 0usize;
        let mut offset = 0usize;
        let mut stopped = false;
        while offset + sys::EVENT_HEADER <= bytes.len() {
            let wd = i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or_default());
            let mask =
                u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap_or_default());
            let cookie = u32::from_le_bytes(
                bytes[offset + 8..offset + 12]
                    .try_into()
                    .unwrap_or_default(),
            );
            let len = u32::from_le_bytes(
                bytes[offset + 12..offset + 16]
                    .try_into()
                    .unwrap_or_default(),
            ) as usize;

            // The name follows the header, and its length is the header's
            // own: the name is padded, and the padding is not a name.
            let name_start = offset + sys::EVENT_HEADER;
            let name_end = name_start.saturating_add(len).min(bytes.len());
            let name = if name_start <= name_end {
                let raw = &bytes[name_start..name_end];
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                &raw[..end]
            } else {
                &[][..]
            };
            // The start of the next event.
            let next = name_start.saturating_add(len);

            if mask & sys::IN_Q_OVERFLOW != 0 {
                // The kernel dropped events: the history is gone, and the
                // tree has to be swept.
                self.overflowed = true;
                offset = next;
                continue;
            }
            if mask & sys::IN_IGNORED != 0 {
                // The kernel removed the watch: the directory is gone.
                self.watches.remove(&wd);
                offset = next;
                continue;
            }
            let Some(watched) = self.watches.get(&wd).cloned() else {
                offset = next;
                continue;
            };
            if mask & (sys::IN_DELETE_SELF | sys::IN_MOVE_SELF) != 0 {
                self.watches.remove(&wd);
                offset = next;
                continue;
            }
            if name.is_empty() {
                // An event about the watch itself, with no name: nothing
                // to report.
                offset = next;
                continue;
            }

            // This one is to be delivered, and the budget is spent: it
            // stays in the buffer, and the next poll delivers it.
            if count >= budget {
                stopped = true;
                break;
            }

            let child_bytes = rgy_discovery::path::join(&watched.bytes, name);
            let path = watched.path.join(name_path(name));

            if mask & sys::IN_MOVED_FROM != 0 {
                // The other half of the pair may still come: the cookie
                // names it.
                self.pending_moves.insert(cookie, path);
                offset = next;
                continue;
            }

            if mask & sys::IN_MOVED_TO != 0 {
                if let Some(old) = self.pending_moves.remove(&cookie) {
                    let event = ChangeEvent {
                        kind: ChangeKind::Renamed,
                        path: PathBytes(child_bytes),
                        old_path: Some(PathBytes(path_bytes(&old))),
                        file_id: None,
                        seq: self.next_seq(),
                        observed_ns: 0,
                    };
                    out.push(event)?;
                    count += 1;
                } else {
                    // Moved in from outside the tree: from here it is a
                    // new file.
                    let event = ChangeEvent {
                        kind: ChangeKind::Created,
                        path: PathBytes(child_bytes),
                        old_path: None,
                        file_id: None,
                        seq: self.next_seq(),
                        observed_ns: 0,
                    };
                    out.push(event)?;
                    count += 1;
                }
                if mask & sys::IN_ISDIR != 0 {
                    // A folder that arrived is a folder that has to be
                    // watched.
                    self.add_watch(&path);
                    self.watch_tree(&path);
                }
                offset = next;
                continue;
            }

            let kind = if mask & sys::IN_CREATE != 0 {
                ChangeKind::Created
            } else if mask & sys::IN_DELETE != 0 {
                ChangeKind::Deleted
            } else if mask & sys::IN_ATTRIB != 0 {
                ChangeKind::Attributes
            } else if mask & (sys::IN_MODIFY | sys::IN_CLOSE_WRITE) != 0 {
                ChangeKind::Modified
            } else {
                offset = next;
                continue;
            };

            if mask & sys::IN_CREATE != 0 && mask & sys::IN_ISDIR != 0 {
                self.add_watch(&path);
                self.watch_tree(&path);
            }

            let event = ChangeEvent {
                kind,
                path: PathBytes(child_bytes),
                old_path: None,
                // inotify does not say which file it is talking about: it
                // says which directory, and by what name. The identity has
                // to be read from the filesystem.
                file_id: None,
                seq: self.next_seq(),
                observed_ns: 0,
            };
            out.push(event)?;
            count += 1;
            offset = next;
        }
        Ok((offset, count, stopped))
    }

    /// The moves whose other half never came: the files that left the
    /// tree.
    ///
    /// The queue is empty when this is called, so a move that is still
    /// waiting for its other half has been waiting for a whole empty
    /// queue: it is not coming.
    fn flush_moves(
        &mut self,
        budget: usize,
        out: &mut dyn ChangeSink,
        count: &mut usize,
    ) -> Result<(), PlatformError> {
        let leftovers: Vec<u32> = self.pending_moves.keys().copied().collect();
        for cookie in leftovers {
            if *count >= budget {
                break;
            }
            let Some(old) = self.pending_moves.remove(&cookie) else {
                continue;
            };
            let event = ChangeEvent {
                kind: ChangeKind::Deleted,
                path: PathBytes(path_bytes(&old)),
                old_path: None,
                file_id: None,
                seq: self.next_seq(),
                observed_ns: 0,
            };
            out.push(event)?;
            *count += 1;
        }
        Ok(())
    }
}
/// The name of an entry, as the platform spells it.
///
/// The kernel hands the name over as bytes, and a unix name is not
/// necessarily text: the bytes are the name.
#[cfg(all(feature = "std", target_os = "linux"))]
fn name_path(name: &[u8]) -> std::path::PathBuf {
    use std::os::unix::ffi::OsStrExt;
    std::path::PathBuf::from(std::ffi::OsStr::from_bytes(name))
}

/// The descriptor is the source's, and it goes with the source.
#[cfg(all(feature = "std", target_os = "linux"))]
impl Drop for InotifySource {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                crate::adapters::watch::inotify_sys::close(self.fd);
            }
        }
    }
}

/// The `inotify(7)` calls, declared by hand.
#[cfg(all(feature = "std", target_os = "linux"))]
pub mod inotify_sys {
    use core::ffi::{c_char, c_int, c_void};

    /// The descriptor does not outlive the process.
    pub const IN_CLOEXEC: c_int = 0o200_0000;
    /// The descriptor never blocks: a read with nothing to read says so
    /// instead of waiting.
    pub const IN_NONBLOCK: c_int = 0o4000;

    /// The file was modified.
    pub const IN_MODIFY: u32 = 0x0000_0002;
    /// The metadata changed.
    pub const IN_ATTRIB: u32 = 0x0000_0004;
    /// The file was written to and closed.
    pub const IN_CLOSE_WRITE: u32 = 0x0000_0008;
    /// The file moved out of the watched directory.
    pub const IN_MOVED_FROM: u32 = 0x0000_0040;
    /// The file moved into the watched directory.
    pub const IN_MOVED_TO: u32 = 0x0000_0080;
    /// A file was created in the watched directory.
    pub const IN_CREATE: u32 = 0x0000_0100;
    /// A file was deleted from the watched directory.
    pub const IN_DELETE: u32 = 0x0000_0200;
    /// The watched directory itself was deleted.
    pub const IN_DELETE_SELF: u32 = 0x0000_0400;
    /// The watched directory itself was moved.
    pub const IN_MOVE_SELF: u32 = 0x0000_0800;
    /// The event queue overflowed: events were lost.
    pub const IN_Q_OVERFLOW: u32 = 0x0000_4000;
    /// The watch was removed.
    pub const IN_IGNORED: u32 = 0x0000_8000;
    /// The event is about a directory.
    pub const IN_ISDIR: u32 = 0x4000_0000;

    /// What the source asks for.
    ///
    /// The mask of the design (§6.2): the file's own events, the
    /// directory's own events, and the two halves of a move.
    pub const WATCH_MASK: u32 = IN_MODIFY
        | IN_ATTRIB
        | IN_CLOSE_WRITE
        | IN_MOVED_FROM
        | IN_MOVED_TO
        | IN_CREATE
        | IN_DELETE
        | IN_DELETE_SELF
        | IN_MOVE_SELF;

    /// The size of one event's header.
    ///
    /// `struct inotify_event { int wd; uint32_t mask; uint32_t cookie;
    /// uint32_t len; }` — four 32-bit fields, and the name follows the
    /// header in the same buffer.
    pub const EVENT_HEADER: usize = 16;

    /// The size of the buffer the events are read into.
    pub const BUFFER_BYTES: usize = 64 * 1024;

    /// What the kernel writes for one event.
    ///
    /// The struct is the platform's, and the platform writes the header
    /// whole; the name that follows it is `len` bytes long and is not
    /// part of the struct.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct InotifyEvent {
        pub wd: c_int,
        pub mask: u32,
        pub cookie: u32,
        pub len: u32,
    }

    const _: () = assert!(core::mem::size_of::<InotifyEvent>() == EVENT_HEADER);

    unsafe extern "C" {
        pub fn inotify_init1(flags: c_int) -> c_int;
        pub fn inotify_add_watch(fd: c_int, pathname: *const c_char, mask: u32) -> c_int;
        pub fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        pub fn close(fd: c_int) -> c_int;
    }
}

// ---- the macOS source ------------------------------------------------------

/// The macOS change source: `FSEvents`.
///
/// **This is a stub.** The macOS change source is FSEvents, and FSEvents
/// is a CoreFoundation object reached through a run loop and a dispatch
/// queue. A binding for it cannot be written here and then *tested* — the
/// host that runs this crate's tests is not macOS — and an untested
/// binding is a source of wrong answers rather than of no answers.
///
/// What the source would do, from the design (§6.2):
///
/// * `FSEventStreamCreate(NULL, callback, &context, paths, sinceWhen,
///   latency, kFSEventStreamCreateFlagFileEvents | kFSEventStreamCreateFlagNoDefer
///   | kFSEventStreamCreateFlagWatchRoot)`;
/// * `FSEventStreamSetDispatchQueue` to hand the events to a queue;
/// * `FSEventStreamGetLatestEventId` for the position, persisted so that
///   the next run resumes with `sinceWhen`;
/// * the flags `kFSEventStreamEventFlagItemCreated`,
///   `ItemRemoved`, `ItemRenamed`, `ItemModified`, `ItemInodeMetaMod`,
///   `MustScanSubDirs`, `RootChanged`, `Mount` and `Unmount`;
/// * `latency` of one second (a quarter of a second for an interactive
///   scope) and `NoDefer`, so that the platform does not coalesce the
///   events a second time.
///
/// `MustScanSubDirs` is the flag that matters for correctness: it says the
/// tree has to be swept, because the platform lost events. The history in
/// `/.fseventsd` is what makes `sinceWhen` resumable across a reboot; a
/// network volume or a FAT volume emits nothing at all, and those are
/// polled instead.
#[cfg(all(feature = "std", target_os = "macos"))]
#[derive(Debug, Clone)]
pub struct FseventsSource {
    root: std::path::PathBuf,
}

#[cfg(all(feature = "std", target_os = "macos"))]
impl FseventsSource {
    /// A source over a root.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root the source watches.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Whether the feed lost its history and the tree has to be swept.
    pub fn needs_rescan(&self) -> bool {
        false
    }
}

#[cfg(all(feature = "std", target_os = "macos"))]
impl ChangeSource for FseventsSource {
    type Error = PlatformError;

    fn poll(&mut self, _budget: usize, _out: &mut dyn ChangeSink) -> Result<usize, Self::Error> {
        Err(PlatformError::unsupported(
            "the FSEvents change source is not implemented on this platform",
        ))
    }

    fn checkpoint(&self, _out: &mut [u8]) -> usize {
        0
    }

    fn restore(&mut self, _token: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }
}

// ---- the Windows source ----------------------------------------------------

/// The Windows change source: the NTFS USN journal.
///
/// **This is a stub.** The Windows change source is the USN journal, and
/// the journal cannot be read here and then *tested* — the host that runs
/// this crate's tests does not have an NTFS volume to read a journal from,
/// and a binding that was never run is a source of wrong answers rather
/// than of no answers.
///
/// # The contract, written down
///
/// This is what the source would do, from the design (§6.2), so that the
/// contract is a thing a reader can check rather than a thing somebody
/// remembers:
///
/// 1. **Open the volume.**
///    `CreateFileW(L"\\\\.\\C:", GENERIC_READ, FILE_SHARE_READ |
///    FILE_SHARE_WRITE, NULL, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS,
///    NULL)`. The handle is on the *volume*, not on a folder, and it
///    needs the administrator's `SeManageVolumePrivilege`: the daemon is a
///    per-user logon task, so `ERROR_ACCESS_DENIED` (5) is an **expected
///    degradation** and is never a prompt.
/// 2. **Ask where the journal is.**
///    `DeviceIoControl(handle, FSCTL_QUERY_USN_JOURNAL /* 0x900f4 */,
///    NULL, 0, &USN_JOURNAL_DATA_V0, sizeof, &read, NULL)`, which answers
///    `UsnJournalID`, `FirstUsn`, `NextUsn`, `LowestValidUsn`, `MaxUsn`,
///    `MaximumSize` and `AllocationDelta`.
/// 3. **Read the journal.**
///    `DeviceIoControl(handle, FSCTL_READ_USN_JOURNAL /* 0x900bb */,
///    &READ_USN_JOURNAL_DATA_V0, sizeof, buffer, size, &read, NULL)` with
///    `StartUsn`, `ReasonMask`, `ReturnOnlyOnClose`, `Timeout`,
///    `BytesToWaitFor` and `UsnJournalID`. The reason mask is
///    `FILE_CREATE | FILE_DELETE | DATA_OVERWRITE | DATA_EXTEND |
///    DATA_TRUNCATION | RENAME_OLD_NAME | RENAME_NEW_NAME |
///    BASIC_INFO_CHANGE | CLOSE (0x80000000)`.
/// 4. **Read the records.** `USN_RECORD_V2` carries a 64-bit file
///    reference number and its parent's; `USN_RECORD_V3` carries a
///    128-bit `FILE_ID_128` instead. The name is UTF-16LE at
///    `FileNameOffset` long `FileNameLength` bytes.
/// 5. **Sweep when the journal wrapped.** The manifest carries
///    `(UsnJournalID, NextUsn)`. If the journal id changed — the journal
///    was deleted and recreated — or if the saved `StartUsn` is below
///    `LowestValidUsn`, the history is gone: a **metadata sweep** is
///    scheduled (`FSCTL_ENUM_USN_DATA` /* 0x900b3 */ with
///    `MFT_ENUM_DATA_V1`), which compares hashes and never re-extracts
///    unchanged bytes.
/// 6. **Fall back.** `ReadDirectoryChangesW` with
///    `FILE_NOTIFY_CHANGE_FILE_NAME | DIR_NAME | SIZE | LAST_WRITE |
///    ATTRIBUTES` needs no elevation and misses nothing under the watched
///    roots; it is what the daemon uses when the journal handle is
///    refused.
#[cfg(all(feature = "std", target_os = "windows"))]
#[derive(Debug, Clone)]
pub struct UsnSource {
    root: std::path::PathBuf,
}

#[cfg(all(feature = "std", target_os = "windows"))]
impl UsnSource {
    /// A source over a root.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The root the source watches.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Whether the feed lost its history and the tree has to be swept.
    pub fn needs_rescan(&self) -> bool {
        false
    }
}

#[cfg(all(feature = "std", target_os = "windows"))]
impl ChangeSource for UsnSource {
    type Error = PlatformError;

    fn poll(&mut self, _budget: usize, _out: &mut dyn ChangeSink) -> Result<usize, Self::Error> {
        Err(PlatformError::unsupported(
            "the USN journal change source is not implemented on this platform",
        ))
    }

    fn checkpoint(&self, _out: &mut [u8]) -> usize {
        0
    }

    fn restore(&mut self, _token: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }
}

/// A sink that keeps the events it was given.
#[cfg(all(test, feature = "std"))]
pub(crate) mod testutil {
    use alloc::vec::Vec;

    use rgy_core::traits::{ChangeEvent, ChangeSink, SinkError};

    /// The events a source handed out.
    #[derive(Default)]
    pub struct Collector {
        pub events: Vec<ChangeEvent>,
    }

    impl ChangeSink for Collector {
        fn push(&mut self, event: ChangeEvent) -> Result<(), SinkError> {
            self.events.push(event);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    /// A USN record, for the test.
    fn record(reason: u32, usn: u64, name: &str) -> rgy_discovery::UsnRecord {
        rgy_discovery::UsnRecord {
            file_reference: 42,
            parent_reference: 7,
            usn,
            reason,
            file_attributes: 0,
            name: name.to_string(),
        }
    }

    #[test]
    fn the_reason_bits_decide_the_kind() {
        let created = event_from_usn(&record(
            rgy_discovery::USN_REASON_FILE_CREATE,
            1_000,
            "a.txt",
        ));
        assert_eq!(created.kind, ChangeKind::Created);

        let deleted = event_from_usn(&record(
            rgy_discovery::USN_REASON_FILE_DELETE,
            1_001,
            "a.txt",
        ));
        assert_eq!(deleted.kind, ChangeKind::Deleted);

        let renamed = event_from_usn(&record(
            rgy_discovery::USN_REASON_RENAME_NEW_NAME,
            1_002,
            "b.txt",
        ));
        assert_eq!(renamed.kind, ChangeKind::Renamed);

        let modified = event_from_usn(&record(0x0000_0002, 1_003, "a.txt"));
        assert_eq!(modified.kind, ChangeKind::Modified);
    }

    #[test]
    fn the_usn_is_the_sequence_and_not_the_reason() {
        // A USN whose low 32 bits look like a create reason: the record
        // says "modified", and the USN must not be read as the reason.
        let event = event_from_usn(&record(0x0000_0002, 0x0000_0100_0000_0002, "a.txt"));
        assert_eq!(event.kind, ChangeKind::Modified);
        assert_eq!(event.seq, 0x0000_0100_0000_0002);
    }

    #[test]
    fn the_path_is_the_name_and_the_parent_can_be_given() {
        let record = record(rgy_discovery::USN_REASON_FILE_CREATE, 5, "a.txt");
        let bare = event_from_usn(&record);
        assert_eq!(bare.path.0, b"a.txt".to_vec());

        let joined = event_from_usn_in(&record, b"/tmp/dir");
        assert_eq!(joined.path.0, b"/tmp/dir/a.txt".to_vec());
    }

    #[test]
    fn the_observed_time_is_carried_and_the_sequence_is_not_the_time() {
        let event = event_from_usn_at(&record(0x10, 77, "a.txt"), 123_456);
        assert_eq!(event.observed_ns, 123_456);
        assert_eq!(event.seq, 77);
    }
}

#[cfg(all(test, feature = "std", target_os = "linux"))]
mod inotify_tests {
    use std::time::Duration;

    use super::testutil::Collector;
    use super::*;

    /// A folder with nothing in it.
    fn fixture(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rgy-platform-inotify-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the fixture folder");
        dir
    }

    /// The inotify source reports a file that was created under the tree.
    #[test]
    fn an_inotify_source_reports_a_created_file() {
        let dir = fixture("create");
        let mut source = InotifySource::new(&dir).expect("the platform gave a descriptor");
        let mut sink = Collector::default();

        // Nothing has happened yet, and the feed says so rather than
        // waiting: the descriptor is non-blocking.
        assert_eq!(source.poll(16, &mut sink).expect("the feed is readable"), 0);
        assert!(sink.events.is_empty());

        std::fs::write(dir.join("c.txt"), b"three").expect("the file");

        // The event is queued by the creating call itself, and the kernel
        // hands it over on the next read.
        let mut events = Vec::new();
        for _ in 0..100 {
            source.poll(16, &mut sink).expect("the feed is readable");
            events.append(&mut sink.events);
            if events.iter().any(|e| e.kind == ChangeKind::Created) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let created: Vec<&ChangeEvent> = events
            .iter()
            .filter(|e| e.kind == ChangeKind::Created)
            .collect();
        assert_eq!(
            created.len(),
            1,
            "the created file was not reported: {events:?}"
        );
        assert!(
            created[0].path.0.ends_with(b"c.txt"),
            "the wrong file was reported: {:?}",
            created[0].path
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(all(test, feature = "std"))]
mod polling_tests {
    use super::testutil::Collector;
    use super::*;
    use std::path::PathBuf;

    /// A folder with two files in it.
    fn fixture(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rgy-platform-poll-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("the fixture folder");
        std::fs::write(dir.join("a.txt"), b"one").expect("the fixture file");
        std::fs::write(dir.join("b.txt"), b"two").expect("the fixture file");
        dir
    }

    /// Whether a path ends with a name.
    fn ends_with(path: &[u8], name: &[u8]) -> bool {
        path.len() >= name.len() && &path[path.len() - name.len()..] == name
    }

    /// The polling source finds a created file, a modified file and a
    /// deleted file — and reports each of them exactly once.
    #[test]
    fn a_polling_source_finds_the_changes_and_reports_each_once() {
        let dir = fixture("changes");
        let mut source = PollingSource::new(&dir);
        // The baseline: the two files that are there are known.
        assert_eq!(source.prime().expect("the tree is readable"), 2);

        let mut sink = Collector::default();

        // Nothing has happened yet, and nothing is said about it.
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 0);
        assert!(sink.events.is_empty());

        // A file is created.
        std::fs::write(dir.join("c.txt"), b"three").expect("the file");
        sink.events.clear();
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 1);
        assert_eq!(sink.events.len(), 1);
        assert_eq!(sink.events[0].kind, ChangeKind::Created);
        assert!(ends_with(&sink.events[0].path.0, b"c.txt"));

        // And it is not said again.
        sink.events.clear();
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 0);
        assert!(sink.events.is_empty());

        // A file is modified. The size moves, so the signature moves
        // whatever the clock's granularity is.
        std::fs::write(dir.join("b.txt"), b"two and more").expect("the file");
        sink.events.clear();
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 1);
        assert_eq!(sink.events.len(), 1);
        assert_eq!(sink.events[0].kind, ChangeKind::Modified);
        assert!(ends_with(&sink.events[0].path.0, b"b.txt"));

        // And a file is deleted.
        std::fs::remove_file(dir.join("a.txt")).expect("the file");
        sink.events.clear();
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 1);
        assert_eq!(sink.events.len(), 1);
        assert_eq!(sink.events[0].kind, ChangeKind::Deleted);
        assert!(ends_with(&sink.events[0].path.0, b"a.txt"));

        // And nothing is said twice.
        sink.events.clear();
        assert_eq!(source.poll(16, &mut sink).expect("the tree is readable"), 0);
        assert!(sink.events.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The events are numbered, and the number only goes up.
    #[test]
    fn the_events_are_numbered_in_order() {
        let dir = fixture("seq");
        let mut source = PollingSource::new(&dir);
        source.prime().expect("the tree is readable");
        let mut sink = Collector::default();

        std::fs::write(dir.join("c.txt"), b"three").expect("the file");
        std::fs::write(dir.join("d.txt"), b"four").expect("the file");
        source.poll(16, &mut sink).expect("the tree is readable");
        assert_eq!(sink.events.len(), 2);
        assert!(sink.events[0].seq < sink.events[1].seq);
        assert!(sink.events[0].seq > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The resume token is a witness: restoring one says the state is
    /// gone, and the next poll is a sweep.
    #[test]
    fn a_restored_token_makes_the_next_poll_a_sweep() {
        let dir = fixture("token");
        let mut source = PollingSource::new(&dir);
        source.prime().expect("the tree is readable");

        let mut token = [0u8; 64];
        let len = source.checkpoint(&mut token);
        assert!(len > 0);

        // A token that is not ours is refused.
        assert!(source.restore(&[0u8; 8]).is_err());

        // Ours is accepted, and the source says the tree has to be swept.
        source.restore(&token[..len]).expect("the token is ours");
        assert!(source.needs_rescan());

        let mut sink = Collector::default();
        source.poll(16, &mut sink).expect("the tree is readable");
        assert!(!source.needs_rescan());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_source_honors_dev_profile_os_skips_and_excluded_paths() {
        let dir = fixture("exclusions");
        let target_dir = dir.join("target");
        let windows_dir = dir.join("Windows");
        let index_dir = dir.join("my-index");
        let src_dir = dir.join("src");
        for sub in [&target_dir, &windows_dir, &index_dir, &src_dir] {
            std::fs::create_dir_all(sub).expect("subdir");
        }
        std::fs::write(target_dir.join("artifact.txt"), b"skip dev").expect("target file");
        std::fs::write(windows_dir.join("sys.txt"), b"skip os").expect("windows file");
        std::fs::write(index_dir.join("seg.bin"), b"skip index").expect("index file");
        std::fs::write(src_dir.join("main.rs"), b"fn main() {}").expect("src file");
        std::fs::write(dir.join("pagefile.sys"), b"swap").expect("swap file");

        let mut source = PollingSource::new(&dir)
            .with_walk_options(rgy_discovery::ignore::WalkOptions {
                gitignore: false,
                profile: rgy_discovery::ignore::ExclusionProfile::Dev,
                ..rgy_discovery::ignore::WalkOptions::default()
            })
            .with_skip_os_dirs(true)
            .with_excluded_path(&index_dir);

        let mut sink = Collector::default();
        source.poll(100, &mut sink).expect("filtered poll succeeds");
        let paths: Vec<String> = sink
            .events
            .iter()
            .map(|e| String::from_utf8_lossy(&e.path.0).into_owned())
            .collect();

        assert!(paths.iter().any(|p| p.ends_with("a.txt")));
        assert!(paths.iter().any(|p| p.ends_with("main.rs")));
        assert!(!paths.iter().any(|p| p.contains("artifact.txt")));
        assert!(!paths.iter().any(|p| p.contains("sys.txt")));
        assert!(!paths.iter().any(|p| p.contains("seg.bin")));
        assert!(!paths.iter().any(|p| p.ends_with("pagefile.sys")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_source_skips_binary_exts_dotdirs_and_oversized_files() {
        let dir = fixture("root_prune");
        let cargo_dir = dir.join(".cargo");
        let xbox_dir = dir.join("XboxGames");
        let target_win_dir = dir.join("target-win");
        let docs_dir = dir.join("docs");
        for sub in [&cargo_dir, &xbox_dir, &target_win_dir, &docs_dir] {
            std::fs::create_dir_all(sub).expect("subdir");
        }
        std::fs::write(cargo_dir.join("config.toml"), b"dotdir").expect("dotdir file");
        std::fs::write(xbox_dir.join("game.txt"), b"xbox").expect("xbox file");
        std::fs::write(target_win_dir.join("out.rs"), b"target-win").expect("target-win file");

        std::fs::write(docs_dir.join("app.exe"), b"MZ").expect("exe");
        std::fs::write(docs_dir.join("lib.DLL"), b"MZ").expect("dll");
        std::fs::write(docs_dir.join("pic.png"), b"PNG").expect("png");
        std::fs::write(docs_dir.join("model.onnx"), b"ONNX").expect("onnx");
        std::fs::write(docs_dir.join("empty.txt"), b"").expect("empty");
        std::fs::write(docs_dir.join("huge.txt"), vec![b'x'; 2048]).expect("huge");

        std::fs::write(docs_dir.join("readme.md"), b"# Ol\xc3\xa1").expect("md");
        std::fs::write(docs_dir.join("lib.rs"), b"pub fn f() {}").expect("rs");
        std::fs::write(docs_dir.join("report.pdf"), b"%PDF-1.4").expect("pdf");

        let mut filtered = PollingSource::new(&dir)
            .with_skip_os_dirs(true)
            .with_skip_binary_exts(true)
            .with_max_file_bytes(1024);
        let mut filtered_sink = Collector::default();
        filtered
            .poll(100, &mut filtered_sink)
            .expect("filtered poll");
        let filtered_paths: Vec<String> = filtered_sink
            .events
            .iter()
            .map(|e| String::from_utf8_lossy(&e.path.0).into_owned())
            .collect();

        assert!(filtered_paths.iter().any(|p| p.ends_with("readme.md")));
        assert!(filtered_paths.iter().any(|p| p.ends_with("lib.rs")));
        assert!(filtered_paths.iter().any(|p| p.ends_with("report.pdf")));
        assert!(!filtered_paths.iter().any(|p| p.contains("config.toml")));
        assert!(!filtered_paths.iter().any(|p| p.contains("game.txt")));
        assert!(!filtered_paths.iter().any(|p| p.contains("out.rs")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("app.exe")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("lib.DLL")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("pic.png")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("model.onnx")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("empty.txt")));
        assert!(!filtered_paths.iter().any(|p| p.ends_with("huge.txt")));

        let mut unfiltered = PollingSource::new(&dir);
        let mut unfiltered_sink = Collector::default();
        unfiltered
            .poll(100, &mut unfiltered_sink)
            .expect("unfiltered poll");
        let unfiltered_paths: Vec<String> = unfiltered_sink
            .events
            .iter()
            .map(|e| String::from_utf8_lossy(&e.path.0).into_owned())
            .collect();
        assert!(unfiltered_paths.iter().any(|p| p.ends_with("app.exe")));
        assert!(unfiltered_paths.iter().any(|p| p.ends_with("empty.txt")));
        assert!(unfiltered_paths.iter().any(|p| p.ends_with("huge.txt")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn polling_source_walk_paths_batched_matches_filtered_poll() {
        let dir = fixture("batched");
        let docs = dir.join("docs");
        let skip = dir.join("Windows");
        std::fs::create_dir_all(&docs).expect("docs");
        std::fs::create_dir_all(&skip).expect("skip");
        std::fs::write(docs.join("one.md"), b"um").expect("one");
        std::fs::write(docs.join("two.rs"), b"fn x() {}").expect("two");
        std::fs::write(docs.join("bin.exe"), b"MZ").expect("exe");
        std::fs::write(skip.join("sys.txt"), b"skip").expect("sys");

        let source = PollingSource::new(&dir)
            .with_skip_os_dirs(true)
            .with_skip_binary_exts(true)
            .with_max_file_bytes(1024);

        let mut batched_paths: Vec<Vec<u8>> = Vec::new();
        let mut batch_count = 0usize;
        let seen = source
            .walk_paths_batched(2, |batch| {
                batch_count += 1;
                batched_paths.extend(batch);
            })
            .expect("batched walk");
        batched_paths.sort();

        let mut polled = PollingSource::new(&dir)
            .with_skip_os_dirs(true)
            .with_skip_binary_exts(true)
            .with_max_file_bytes(1024);
        let mut sink = Collector::default();
        polled.poll(100, &mut sink).expect("poll");
        let mut polled_paths: Vec<Vec<u8>> = sink.events.into_iter().map(|e| e.path.0).collect();
        polled_paths.sort();

        assert_eq!(seen, polled_paths.len());
        assert_eq!(batched_paths, polled_paths);
        assert!(batch_count >= 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn polling_source_excludes_paths_across_symlink_root_alias() {
        let dir = fixture("symlink_alias");
        let real_root = dir.join("real");
        let real_index = real_root.join("my-index");
        let src_dir = real_root.join("src");
        std::fs::create_dir_all(&real_index).expect("real_index");
        std::fs::create_dir_all(&src_dir).expect("src_dir");
        std::fs::write(real_index.join("seg.bin"), b"skip").expect("seg.bin");
        std::fs::write(src_dir.join("main.rs"), b"fn main() {}").expect("main.rs");

        let link_root = dir.join("link");
        std::os::unix::fs::symlink(&real_root, &link_root).expect("symlink root");

        // 1. Walk via symlink root while excluding canonical real_index.
        let mut via_link = PollingSource::new(&link_root).with_excluded_path(&real_index);
        let mut sink_link = Collector::default();
        via_link
            .poll(100, &mut sink_link)
            .expect("poll via symlink");
        let link_paths: Vec<String> = sink_link
            .events
            .iter()
            .map(|e| String::from_utf8_lossy(&e.path.0).into_owned())
            .collect();
        assert!(link_paths.iter().any(|p| p.ends_with("main.rs")));
        assert!(!link_paths.iter().any(|p| p.contains("seg.bin")));

        // 2. Walk via canonical root while excluding symlinked link_root/my-index.
        let mut via_real =
            PollingSource::new(&real_root).with_excluded_path(link_root.join("my-index"));
        let mut sink_real = Collector::default();
        via_real
            .poll(100, &mut sink_real)
            .expect("poll via real root");
        let real_paths: Vec<String> = sink_real
            .events
            .iter()
            .map(|e| String::from_utf8_lossy(&e.path.0).into_owned())
            .collect();
        assert!(real_paths.iter().any(|p| p.ends_with("main.rs")));
        assert!(!real_paths.iter().any(|p| p.contains("seg.bin")));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(feature = "std")]
fn paths_equal(a: &[u8], b: &[u8]) -> bool {
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

#[cfg(feature = "std")]
fn trim_trailing_seps(mut bytes: &[u8]) -> &[u8] {
    while let Some(&last) = bytes.last() {
        if (last == b'/' || last == b'\\') && bytes.len() > 1 {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

#[cfg(feature = "std")]
fn normalize_sep_bytes(bytes: &[u8]) -> Vec<u8> {
    #[cfg(windows)]
    {
        let stripped = bytes.strip_prefix(br"\\?\").unwrap_or(bytes);
        stripped
            .iter()
            .map(|&b| if b == b'\\' { b'/' } else { b })
            .collect()
    }
    #[cfg(not(windows))]
    {
        bytes.to_vec()
    }
}

#[cfg(feature = "std")]
fn normalize_exclude_bytes(path: &std::path::Path) -> Vec<u8> {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.as_os_str().as_encoded_bytes();
    normalize_sep_bytes(trim_trailing_seps(raw))
}

#[cfg(feature = "std")]
fn is_os_dir(name: &[u8]) -> bool {
    const WIN_OS_DIRS: &[&[u8]] = &[
        b"$recycle.bin",
        b"$windows.~bt",
        b"$windows.~ws",
        b"system volume information",
        b"windows",
        b"windows.old",
        b"programdata",
        b"program files",
        b"program files (x86)",
        b"recovery",
        b"perflogs",
        b"msocache",
        b"config.msi",
        b"appdata",
        b"xboxgames",
        b"msys64",
        b"onedrivetemp",
        b"documents and settings",
        b"steamlibrary",
        b"steam",
        b"scoop",
        b"scoop-alts",
        b"tmp",
        b"saved games",
        b"target-win",
        b"target-linux",
    ];
    #[cfg(not(windows))]
    const UNIX_OS_DIRS: &[&[u8]] = &[b"proc", b"sys", b"dev", b"run", b"tmp", b"snap"];

    let skip_win = WIN_OS_DIRS
        .iter()
        .any(|skip| name.eq_ignore_ascii_case(skip));
    #[cfg(not(windows))]
    {
        skip_win || UNIX_OS_DIRS.contains(&name)
    }
    #[cfg(windows)]
    {
        skip_win
    }
}

#[cfg(feature = "std")]
fn is_unindexable_binary_ext(name: &[u8]) -> bool {
    const BINARY_EXTS: &[&[u8]] = &[
        b"exe",
        b"dll",
        b"sys",
        b"drv",
        b"ocx",
        b"pdb",
        b"lib",
        b"a",
        b"o",
        b"obj",
        b"so",
        b"dylib",
        b"rlib",
        b"rmeta",
        b"d",
        b"pyc",
        b"pyo",
        b"class",
        b"wasm",
        b"msi",
        b"msp",
        b"cab",
        b"iso",
        b"img",
        b"vhd",
        b"vhdx",
        b"vmdk",
        b"qcow2",
        b"pak",
        b"wad",
        b"vpk",
        b"mp4",
        b"mkv",
        b"avi",
        b"mov",
        b"wmv",
        b"webm",
        b"mp3",
        b"wav",
        b"flac",
        b"ogg",
        b"m4a",
        b"aac",
        b"png",
        b"jpg",
        b"jpeg",
        b"gif",
        b"bmp",
        b"webp",
        b"ico",
        b"tiff",
        b"psd",
        b"raw",
        b"heic",
        b"ttf",
        b"otf",
        b"woff",
        b"woff2",
        b"eot",
        b"onnx",
        b"gguf",
        b"safetensors",
        b"bin",
        b"pt",
        b"pth",
        b"ckpt",
        b"pb",
        b"tflite",
        b"dat",
        b"idx",
        b"db-wal",
        b"db-shm",
        b"lnk",
        b"tmp",
        b"lock",
        b"rgy",
        b"blf",
        b"regtrans-ms",
        b"cnpf",
        b"nupkg",
        b"whl",
        b"jar",
        b"ear",
        b"war",
        b"tar",
        b"gz",
        b"bz2",
        b"xz",
        b"zst",
        b"7z",
        b"rar",
        b"zip",
    ];
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    if dot == 0 || dot + 1 >= name.len() {
        return false;
    }
    let ext = &name[dot + 1..];
    BINARY_EXTS
        .iter()
        .any(|skip| ext.eq_ignore_ascii_case(skip))
}

#[cfg(feature = "std")]
fn is_os_swap_file(name: &[u8]) -> bool {
    const SWAP_FILES: &[&[u8]] = &[
        b"hiberfil.sys",
        b"pagefile.sys",
        b"swapfile.sys",
        b"dumpstack.log.tmp",
    ];
    SWAP_FILES
        .iter()
        .any(|skip| name.eq_ignore_ascii_case(skip))
}
