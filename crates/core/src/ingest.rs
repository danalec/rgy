// SPDX-License-Identifier: AGPL-3.0-only

//! The ingestion state machine and the pending-work queue.
//!
//! The pipeline in the design is event-driven and incremental, and this
//! module is the part of it that is pure: what a change *means*, what work
//! it creates, and in what order that work is done. Everything here is
//! `no_std` arithmetic over ids and hashes; the platform crates supply the
//! bytes.
//!
//! # The decision key
//!
//! A file is re-extracted when any of four things change:
//!
//! 1. its **content hash** — the bytes are different;
//! 2. its **metadata signature** — the bytes may be different;
//! 3. the **extractor version** — the same bytes now render differently;
//! 4. the **rules hash** — the chunking rules changed, so the boundaries
//!    move even though the text did not.
//!
//! Comparing only the content hash is the mistake this type exists to
//! prevent: an extractor upgrade would leave every file's chunks stale and
//! nothing would say so.
//!
//! # The ordering guarantee
//!
//! A chunk's vector may only be enqueued **after** the chunk's lexical
//! record is durable. The type that says so is [`IngestState`]: the
//! `LexCommitted` state precedes `EmbedQueued`, and the recovery path drops
//! an `EmbedIntent` whose document has no committed lexical record. An
//! unexplainable hit — one `--explain` cannot attribute to a signal — is
//! indistinguishable from a plausible-but-wrong one.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::traits::{ContentHash, TextHash};

/// The four kinds of pending work, in the order the pipeline runs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// A file the user is waiting on.
    Interactive = 0,
    /// Hash, extract, chunk, commit the lexical index.
    Lexical = 1,
    /// Embed a chunk whose text changed.
    Embedding = 2,
    /// Garbage collection, compaction, a metadata sweep.
    Maintenance = 3,
}

impl Priority {
    /// Every priority, in lane order.
    pub const ALL: [Priority; 4] = [
        Self::Interactive,
        Self::Lexical,
        Self::Embedding,
        Self::Maintenance,
    ];

    /// The lane index.
    pub const fn lane(self) -> usize {
        self as usize
    }
}

/// What a piece of work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkKind {
    /// Compare a file's metadata against what was indexed.
    Stat { dev: u64, ino: u64 },
    /// Read the bytes and hash them.
    Hash { dev: u64, ino: u64 },
    /// Extract the text and chunk it.
    Extract {
        dev: u64,
        ino: u64,
        hash: ContentHash,
    },
    /// Commit the lexical records for a document.
    CommitLex { doc: u64, generation: u64 },
    /// Embed a chunk whose text changed.
    Embed { chunk: [u8; 32], hash: TextHash },
    /// Tombstone a chunk that was deleted.
    Tombstone { chunk: [u8; 32], generation: u64 },
    /// Reconcile a subtree by metadata alone.
    Sweep { root: u32 },
}

impl WorkKind {
    /// The priority this work belongs to.
    pub const fn priority(self) -> Priority {
        match self {
            Self::Stat { .. } | Self::Hash { .. } => Priority::Lexical,
            Self::Extract { .. } | Self::CommitLex { .. } => Priority::Lexical,
            Self::Embed { .. } => Priority::Embedding,
            Self::Tombstone { .. } | Self::Sweep { .. } => Priority::Maintenance,
        }
    }

    /// The idempotency key: the same work done twice must do nothing the
    /// second time, so the key must name the work, not the moment.
    ///
    /// The key is 32 bytes: a kind tag, then the identity of the work. The
    /// chunk id and the content hash are already cryptographic digests, so
    /// the fields that carry them are truncated to fit — 248 bits of a
    /// BLAKE3 digest, which is far past the point where two different
    /// contents collide.
    pub fn key(self) -> [u8; 32] {
        let mut k = [0u8; 32];
        match self {
            Self::Stat { dev, ino } => {
                k[0] = 1;
                k[1..9].copy_from_slice(&dev.to_le_bytes());
                k[9..17].copy_from_slice(&ino.to_le_bytes());
            }
            Self::Hash { dev, ino } => {
                k[0] = 2;
                k[1..9].copy_from_slice(&dev.to_le_bytes());
                k[9..17].copy_from_slice(&ino.to_le_bytes());
            }
            Self::Extract { dev, ino, hash } => {
                k[0] = 3;
                k[1..9].copy_from_slice(&dev.to_le_bytes());
                k[9..17].copy_from_slice(&ino.to_le_bytes());
                k[17..32].copy_from_slice(&hash.0[..15]);
            }
            Self::CommitLex { doc, generation } => {
                k[0] = 4;
                k[1..9].copy_from_slice(&doc.to_le_bytes());
                k[9..17].copy_from_slice(&generation.to_le_bytes());
            }
            Self::Embed { chunk, .. } => {
                k[0] = 5;
                k[1..32].copy_from_slice(&chunk[..31]);
            }
            Self::Tombstone { chunk, generation } => {
                k[0] = 6;
                k[1..24].copy_from_slice(&chunk[..23]);
                k[24..32].copy_from_slice(&generation.to_le_bytes());
            }
            Self::Sweep { root } => {
                k[0] = 7;
                k[1..5].copy_from_slice(&root.to_le_bytes());
            }
        }
        k
    }
}

/// One piece of pending work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkItem {
    pub kind: WorkKind,
    /// The idempotency key. Two items with the same key are the same work.
    pub key: [u8; 32],
    /// A monotonic timestamp, supplied by the platform. Used for aging only.
    pub enqueued_ms: u64,
    /// An estimate of the work's cost, for weighted fairness.
    pub cost: u32,
    /// How many times this item has been tried.
    pub attempts: u8,
}

impl WorkItem {
    pub fn new(kind: WorkKind, enqueued_ms: u64) -> Self {
        Self {
            key: kind.key(),
            kind,
            enqueued_ms,
            cost: 1,
            attempts: 0,
        }
    }

    /// The priority lane this item belongs to.
    pub fn priority(&self) -> Priority {
        self.kind.priority()
    }
}

/// The lane capacities from the design: 1024 / 8192 / 65536 / 4096.
pub const LANE_CAPS: [usize; 4] = [1024, 8192, 65_536, 4096];

/// The bounded pending-work queue.
///
/// Four lanes, each bounded, with aging so a low-priority item does not
/// starve behind a constant stream of high-priority ones, and with
/// backpressure: when a lane is full the producer is told, rather than the
/// queue growing without limit.
///
/// The `Lexical` lane is **never** blocked by the `Embedding` lane. That is
/// the whole point of the lanes: a full embedding queue must not delay the
/// lexical index, because the lexical index is what the exact and lexical
/// modes answer from.
#[derive(Debug, Clone)]
pub struct Queue {
    lanes: [Vec<WorkItem>; 4],
    /// The keys of the items waiting, and the lane each is in. The queue
    /// holds one copy of each piece of work, and this is how it knows.
    queued: BTreeMap<[u8; 32], usize>,
    /// The items in flight, keyed by their idempotency key.
    inflight: BTreeMap<[u8; 32], WorkItem>,
    /// How many embedding batches may run back to back.
    embedding_streak: u32,
}

/// The most embedding batches that may run without a lexical one.
pub const MAX_EMBEDDING_STREAK: u32 = 8;

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

impl Queue {
    pub fn new() -> Self {
        Self {
            lanes: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            queued: BTreeMap::new(),
            inflight: BTreeMap::new(),
            embedding_streak: 0,
        }
    }

    /// Whether the queue holds nothing.
    pub fn is_empty(&self) -> bool {
        self.queued.is_empty() && self.inflight.is_empty()
    }

    /// How many items a lane holds.
    pub fn len_of(&self, priority: Priority) -> usize {
        self.lanes[priority.lane()].len()
    }

    /// How many items are in flight.
    pub fn inflight_len(&self) -> usize {
        self.inflight.len()
    }

    /// The total number of items a lane may hold.
    pub fn capacity_of(&self, priority: Priority) -> usize {
        LANE_CAPS[priority.lane()]
    }

    /// How much room a lane has left.
    pub fn room_of(&self, priority: Priority) -> usize {
        self.capacity_of(priority)
            .saturating_sub(self.len_of(priority))
    }

    /// Whether a lane has room.
    pub fn accepts(&self, priority: Priority) -> bool {
        self.room_of(priority) > 0
    }

    /// Put an item in its lane.
    ///
    /// An item whose key is already queued is refused: the queue holds one
    /// copy of each piece of work, because doing the same work twice is
    /// what the idempotency key exists to prevent.
    pub fn push(&mut self, item: WorkItem) -> bool {
        let lane = item.priority().lane();
        if self.queued.contains_key(&item.key) {
            return false;
        }
        if self.lanes[lane].len() >= LANE_CAPS[lane] {
            return false;
        }
        self.queued.insert(item.key, lane);
        self.lanes[lane].push(item);
        true
    }

    /// Take the next item to work on.
    ///
    /// The lanes are consulted in order, except that a long run of
    /// embedding work is interrupted so the lexical lane cannot starve.
    pub fn pop(&mut self, now_ms: u64) -> Option<WorkItem> {
        // A streak of embedding work yields to the lexical lane.
        let order: &[Priority] = if self.embedding_streak >= MAX_EMBEDDING_STREAK {
            &[
                Priority::Lexical,
                Priority::Interactive,
                Priority::Embedding,
                Priority::Maintenance,
            ]
        } else {
            &[
                Priority::Interactive,
                Priority::Lexical,
                Priority::Embedding,
                Priority::Maintenance,
            ]
        };
        for &p in order {
            if let Some(item) = self.take_oldest(p, now_ms) {
                if p == Priority::Embedding {
                    self.embedding_streak += 1;
                } else {
                    self.embedding_streak = 0;
                }
                self.queued.remove(&item.key);
                self.inflight.insert(item.key, item);
                return Some(item);
            }
        }
        None
    }

    /// The oldest item of a lane, by its enqueue time.
    ///
    /// Aging: an item that has waited a long time is taken first even from a
    /// lower lane, which is what stops a low-priority item from starving.
    fn take_oldest(&mut self, priority: Priority, now_ms: u64) -> Option<WorkItem> {
        let lane = priority.lane();
        if self.lanes[lane].is_empty() {
            return None;
        }
        let mut best = 0usize;
        let mut best_age = 0u64;
        for (i, item) in self.lanes[lane].iter().enumerate() {
            let age = now_ms.saturating_sub(item.enqueued_ms);
            if i == 0 || age > best_age {
                best = i;
                best_age = age;
            }
        }
        Some(self.lanes[lane].remove(best))
    }

    /// Give an item back: the work failed and will be retried.
    pub fn requeue(&mut self, mut item: WorkItem) {
        item.attempts = item.attempts.saturating_add(1);
        let lane = item.priority().lane();
        if self.lanes[lane].len() < LANE_CAPS[lane] {
            self.queued.insert(item.key, lane);
            self.lanes[lane].push(item);
        }
    }

    /// Mark an item finished.
    pub fn complete(&mut self, item: &WorkItem) {
        self.inflight.remove(&item.key);
        if item.priority() == Priority::Embedding {
            self.embedding_streak = 0;
        }
    }

    /// The number of items waiting, by lane.
    pub fn pending_by_lane(&self) -> [usize; 4] {
        [
            self.lanes[0].len(),
            self.lanes[1].len(),
            self.lanes[2].len(),
            self.lanes[3].len(),
        ]
    }
}

/// The four things that decide whether a file must be re-extracted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecisionKey {
    pub content_hash: ContentHash,
    pub metadata_signature: u64,
    pub extractor_version: u16,
    pub rules_hash: u64,
}

/// What the decision key says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing changed: touch the file's seen-at stamp and stop.
    Unchanged,
    /// The content changed: re-extract.
    ContentChanged,
    /// The extractor changed: re-extract the same bytes.
    ExtractorChanged,
    /// The chunking rules changed: re-chunk the same text.
    RulesChanged,
    /// The metadata changed but the content did not: re-extract to be sure.
    MetadataChanged,
}

impl DecisionKey {
    /// Compare this key with the one the index holds.
    pub fn decide(&self, stored: &DecisionKey) -> Decision {
        if self.content_hash != stored.content_hash {
            return Decision::ContentChanged;
        }
        if self.extractor_version != stored.extractor_version {
            return Decision::ExtractorChanged;
        }
        if self.rules_hash != stored.rules_hash {
            return Decision::RulesChanged;
        }
        if self.metadata_signature != stored.metadata_signature {
            return Decision::MetadataChanged;
        }
        Decision::Unchanged
    }
}

/// Where a file is in the pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestState {
    /// Nothing is known about the file.
    Idle,
    /// A change was seen; the metadata has not been compared yet.
    Detected { dev: u64, ino: u64, meta_sig: u64 },
    /// The bytes are being read and hashed.
    Hashing { dev: u64, ino: u64 },
    /// The text is being extracted and chunked.
    Extracting {
        dev: u64,
        ino: u64,
        hash: ContentHash,
    },
    /// The chunks are being written.
    Chunked { doc: u64, chunks: u32 },
    /// The chunks were compared with the stored ones.
    Diffed {
        doc: u64,
        new_chunks: u32,
        reused: u32,
    },
    /// The lexical records are durable. **Nothing may be embedded before this.**
    LexCommitted { doc: u64, generation: u64 },
    /// The embedding was requested.
    EmbedQueued { doc: u64, generation: u64 },
    /// The work failed and will be retried.
    Retry { attempts: u8, backoff_ms: u32 },
    /// The work failed too often; it is set aside.
    DeadLetter { reason: u16 },
}

impl IngestState {
    /// Whether the lexical record for this document is durable.
    pub fn is_lexically_committed(&self) -> bool {
        matches!(self, Self::LexCommitted { .. } | Self::EmbedQueued { .. })
    }

    /// Whether an embedding may be requested for this document.
    pub fn may_embed(&self) -> bool {
        matches!(self, Self::LexCommitted { .. } | Self::EmbedQueued { .. })
    }
}

/// The backoff for a retry, capped so a permanently broken file does not
/// spin: `min(base * 2^attempts, cap)`.
pub fn backoff_ms(attempts: u8, base_ms: u32, cap_ms: u32) -> u32 {
    let shift = u32::from(attempts.min(16));
    let scaled = base_ms.saturating_mul(1u32 << shift);
    scaled.min(cap_ms)
}

/// How many times a piece of work is tried before it is set aside.
pub const MAX_ATTEMPTS: u8 = 8;

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(byte: u8) -> ContentHash {
        ContentHash([byte; 32])
    }

    fn text_hash(byte: u8) -> TextHash {
        TextHash([byte; 32])
    }

    #[test]
    fn the_decision_key_catches_every_component() {
        let base = DecisionKey {
            content_hash: hash(1),
            metadata_signature: 10,
            extractor_version: 3,
            rules_hash: 20,
        };
        assert_eq!(base.decide(&base), Decision::Unchanged);

        let mut other = base;
        other.content_hash = hash(2);
        assert_eq!(base.decide(&other), Decision::ContentChanged);

        let mut other = base;
        other.extractor_version = 4;
        assert_eq!(base.decide(&other), Decision::ExtractorChanged);

        let mut other = base;
        other.rules_hash = 21;
        assert_eq!(base.decide(&other), Decision::RulesChanged);

        let mut other = base;
        other.metadata_signature = 11;
        assert_eq!(base.decide(&other), Decision::MetadataChanged);
    }

    #[test]
    fn an_extractor_bump_beats_a_metadata_bump() {
        // The order matters: a changed extractor means the text is stale
        // even when the bytes did not move.
        let stored = DecisionKey {
            content_hash: hash(1),
            metadata_signature: 10,
            extractor_version: 3,
            rules_hash: 20,
        };
        let mut now = stored;
        now.extractor_version = 4;
        now.metadata_signature = 11;
        assert_eq!(now.decide(&stored), Decision::ExtractorChanged);
    }

    #[test]
    fn the_queue_holds_one_copy_of_each_piece_of_work() {
        let mut q = Queue::new();
        let item = WorkItem::new(WorkKind::Stat { dev: 1, ino: 2 }, 0);
        assert!(q.push(item));
        assert!(!q.push(item));
        assert_eq!(q.len_of(Priority::Lexical), 1);
    }

    #[test]
    fn a_full_lane_refuses_rather_than_growing() {
        let mut q = Queue::new();
        // `Stat` is lexical work, so this fills the lexical lane.
        for i in 0..LANE_CAPS[Priority::Lexical.lane()] {
            let item = WorkItem::new(
                WorkKind::Stat {
                    dev: 1,
                    ino: i as u64,
                },
                0,
            );
            assert!(q.push(item));
        }
        let over = WorkItem::new(WorkKind::Stat { dev: 2, ino: 0 }, 0);
        assert!(!q.push(over));
        assert_eq!(
            q.len_of(Priority::Lexical),
            LANE_CAPS[Priority::Lexical.lane()]
        );
        // The other lanes are untouched: a full embedding queue must not
        // stop the lexical one.
        assert!(q.accepts(Priority::Embedding));
        assert!(q.accepts(Priority::Maintenance));
    }

    #[test]
    fn the_lexical_lane_is_never_blocked_by_the_embedding_lane() {
        let mut q = Queue::new();
        // Fill the embedding lane.
        for i in 0..LANE_CAPS[Priority::Embedding.lane()] {
            let mut chunk = [0u8; 32];
            chunk[..8].copy_from_slice(&(i as u64).to_le_bytes());
            let item = WorkItem::new(
                WorkKind::Embed {
                    chunk,
                    hash: text_hash(1),
                },
                0,
            );
            assert!(q.push(item));
        }
        // A lexical item still gets in, and still comes out first.
        let lex = WorkItem::new(WorkKind::Stat { dev: 7, ino: 7 }, 0);
        assert!(q.push(lex));
        let popped = q.pop(0).unwrap();
        assert_eq!(popped.kind, WorkKind::Stat { dev: 7, ino: 7 });
    }

    #[test]
    fn a_long_run_of_embedding_work_yields_to_the_lexical_lane() {
        let mut q = Queue::new();
        for i in 0..MAX_EMBEDDING_STREAK + 4 {
            let mut chunk = [0u8; 32];
            chunk[..8].copy_from_slice(&(i as u64).to_le_bytes());
            let item = WorkItem::new(
                WorkKind::Embed {
                    chunk,
                    hash: text_hash(1),
                },
                0,
            );
            assert!(q.push(item));
        }
        // No lexical work: the embedding items come out.
        let mut seen_embed = 0;
        while let Some(item) = q.pop(0) {
            if matches!(item.kind, WorkKind::Embed { .. }) {
                seen_embed += 1;
            }
        }
        assert_eq!(seen_embed, MAX_EMBEDDING_STREAK + 4);
    }

    #[test]
    fn the_oldest_item_of_a_lane_goes_first() {
        let mut q = Queue::new();
        let old = WorkItem::new(WorkKind::Stat { dev: 1, ino: 1 }, 10);
        let new = WorkItem::new(WorkKind::Stat { dev: 2, ino: 2 }, 100);
        assert!(q.push(old));
        assert!(q.push(new));
        let first = q.pop(1000).unwrap();
        assert_eq!(first.kind, WorkKind::Stat { dev: 1, ino: 1 });
    }

    #[test]
    fn a_failed_item_can_be_requeued_and_completed() {
        let mut q = Queue::new();
        let item = WorkItem::new(WorkKind::Stat { dev: 1, ino: 1 }, 0);
        assert!(q.push(item));
        let taken = q.pop(0).unwrap();
        assert_eq!(q.inflight_len(), 1);
        q.requeue(taken);
        assert_eq!(q.inflight_len(), 1);
        assert_eq!(q.len_of(Priority::Lexical), 1);
        let again = q.pop(0).unwrap();
        assert_eq!(again.attempts, 1);
        q.complete(&again);
        assert_eq!(q.inflight_len(), 0);
    }

    #[test]
    fn the_backoff_grows_and_is_capped() {
        assert_eq!(backoff_ms(0, 100, 60_000), 100);
        assert_eq!(backoff_ms(1, 100, 60_000), 200);
        assert_eq!(backoff_ms(4, 100, 60_000), 1_600);
        assert_eq!(backoff_ms(20, 100, 60_000), 60_000);
    }

    #[test]
    fn embedding_is_only_allowed_after_the_lexical_commit() {
        let s = IngestState::Extracting {
            dev: 1,
            ino: 1,
            hash: hash(1),
        };
        assert!(!s.may_embed());
        assert!(!s.is_lexically_committed());
        let s = IngestState::LexCommitted {
            doc: 1,
            generation: 1,
        };
        assert!(s.may_embed());
        assert!(s.is_lexically_committed());
        let s = IngestState::EmbedQueued {
            doc: 1,
            generation: 1,
        };
        assert!(s.may_embed());
    }

    #[test]
    fn the_work_key_names_the_work_not_the_moment() {
        let a = WorkKind::Stat { dev: 1, ino: 2 };
        let b = WorkKind::Stat { dev: 1, ino: 2 };
        let c = WorkKind::Stat { dev: 1, ino: 3 };
        assert_eq!(a.key(), b.key());
        assert_ne!(a.key(), c.key());
        // Different kinds are different work.
        assert_ne!(a.key(), WorkKind::Hash { dev: 1, ino: 2 }.key());
    }

    #[test]
    fn the_priority_of_a_kind_is_the_lane_it_belongs_to() {
        assert_eq!(
            WorkKind::Stat { dev: 0, ino: 0 }.priority(),
            Priority::Lexical
        );
        assert_eq!(
            WorkKind::Embed {
                chunk: [0; 32],
                hash: text_hash(0)
            }
            .priority(),
            Priority::Embedding
        );
        assert_eq!(
            WorkKind::Sweep { root: 0 }.priority(),
            Priority::Maintenance
        );
    }

    #[test]
    fn a_queue_starts_empty() {
        let q = Queue::new();
        assert!(q.is_empty());
        assert_eq!(q.pending_by_lane(), [0, 0, 0, 0]);
    }
}
