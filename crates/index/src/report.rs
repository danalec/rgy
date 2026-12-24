// SPDX-License-Identifier: AGPL-3.0-only

//! What a sync pass did.

use rgy_core::traits::Coverage;

/// What one pass over the change source accomplished.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// How many change events were read.
    pub events: u32,
    /// How many files were compared against what was indexed.
    pub stat: u32,
    /// How many files were read and hashed.
    pub hashed: u32,
    /// How many files were extracted and chunked.
    pub extracted: u32,
    /// How many were skipped because nothing changed.
    pub unchanged: u32,
    /// How many chunks were written.
    pub chunks: u32,
    /// How many chunks needed a vector.
    pub embed_intents: u32,
    /// How many pieces of work failed and will be retried.
    pub failed: u32,
    /// The generation the pass published, if it published one.
    pub generation: u64,
}

impl SyncReport {
    /// Add another report's counters into this one.
    pub fn absorb(&mut self, other: SyncReport) {
        self.events += other.events;
        self.stat += other.stat;
        self.hashed += other.hashed;
        self.extracted += other.extracted;
        self.unchanged += other.unchanged;
        self.chunks += other.chunks;
        self.embed_intents += other.embed_intents;
        self.failed += other.failed;
        if other.generation != 0 {
            self.generation = other.generation;
        }
    }

    /// Whether the pass did anything at all.
    pub fn is_empty(&self) -> bool {
        self.events == 0
            && self.stat == 0
            && self.hashed == 0
            && self.extracted == 0
            && self.unchanged == 0
            && self.chunks == 0
    }

    /// The index state after the pass.
    pub fn coverage(&self, base: Coverage) -> Coverage {
        Coverage {
            files_indexed_lexical: base.files_indexed_lexical,
            ..base
        }
    }
}
