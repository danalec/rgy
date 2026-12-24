// SPDX-License-Identifier: AGPL-3.0-only

//! HNSW as a compressed-sparse-row graph over plain bytes.
//!
//! # The storage
//!
//! The graph is three arrays and a number:
//!
//! | field | meaning |
//! |---|---|
//! | `levels` | the top level of every node, `u8` |
//! | `offsets` | the CSR offsets of the level-0 neighbour lists, `n + 1` |
//! | `neighbours` | the level-0 neighbour lists, `u32` slots |
//! | `entry_point` | the node every search starts from |
//!
//! The upper levels (level 1 and up) live in their own CSR, because only
//! the nodes that reach a level appear in it. The whole structure is
//! plain bytes: an mmap'd segment plus a base address, no fixups.
//!
//! The level-0 lists are a **fixed-stride** CSR: every node owns exactly
//! `m0` slots, so a list can grow in place while the graph is being built
//! without moving a single byte. An empty slot holds [`EMPTY`]. The
//! stride is `m0`, so the offsets are `i * m0` and the array holds
//! `n * m0 * 4` bytes — 128 bytes a node at the default `m0 = 32`, which
//! is the figure the design budgets for.
//!
//! # The vectors
//!
//! The codes are stored SoA with a 64-byte aligned stride, and one global
//! quantisation step for the whole index. A global step is what makes two
//! dots comparable: with a per-row step, a row with a small norm would
//! outrank a row with a large one, and the ranking would no longer be the
//! ranking of the dequantised vectors.
//!
//! # The kernel
//!
//! Every dot goes through the kernel the index chose, a function pointer
//! picked once from the host's capability word
//! ([`crate::quant::distance::SimdCaps`]).
//! The word comes from the platform's probe — this crate is `no_std` and
//! detects nothing — and [`Hnsw::new`] keeps the scalar kernel until a
//! caller asks for the vector one. The choice cannot change an answer: the
//! kernels all accumulate in an exact integer and are tested against the
//! scalar oracle bit for bit, so a SIMD host gets the same graph and the
//! same hits at a lower cost.
//!
//! # Deletion
//!
//! A delete is a **tombstone**. The node stays in the graph: unlinking it
//! is `O(M)` and can disconnect the graph, and the design is explicit
//! that nodes are marked, not unlinked. [`Hnsw::compact`] rebuilds the
//! CSR from the surviving nodes and reclaims the space.
//!
//! # Determinism
//!
//! No `HashMap`, no `RandomState`, no entropy. The id map is a sorted
//! vector with a binary search, the level of a node comes from a
//! deterministic hash of its id, and every result order is
//! `(score descending, id ascending)`.

use alloc::vec;
use alloc::vec::Vec;

use rgy_core::hash::mix64;
use rgy_core::traits::{AnnConfig, AnnHit, AnnIndex, QuantKind, VectorId, VectorMetric};

use crate::AnnError;
use crate::quant::distance::{RawDotFn, SimdCaps, select_dot_raw, select_dot_raw_forced};
use crate::quant::{self, ScaleQ16, scalar};

/// The marker of an empty neighbour slot.
pub const EMPTY: u32 = u32::MAX;

/// The seed of the level assignment. Fixed, so the same ids always get the
/// same levels.
const LEVEL_SEED: u64 = 0x9e37_79b9_7f4a_7c15;

/// Pack `(score, node)` into one unsigned `u64` preserving lexicographical order
/// `(score asc, node asc)` without branching.
#[inline(always)]
const fn pack_cand(score: i32, node: u32) -> u64 {
    ((((score as u32) ^ 0x8000_0000) as u64) << 32) | (node as u64)
}

/// Inverse of [`pack_cand`].
#[inline(always)]
const fn unpack_cand(key: u64) -> (i32, u32) {
    let score = (((key >> 32) as u32) ^ 0x8000_0000) as i32;
    let node = key as u32;
    (score, node)
}

/// Exact `#![no_std]` IEEE-754 square root (bit-seeded Newton-Raphson) for computing
/// L2 and cosine normalizing edge weights without `std`.
#[inline]
fn sqrt_core_f64(x: f64) -> f64 {
    if x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut y = f64::from_bits((x.to_bits() >> 1) + (0x3ff0_0000_0000_0000u64 >> 1));
    let mut i = 0;
    while i < 5 {
        y = 0.5 * (y + x / y);
        i += 1;
    }
    y
}

/// Packed-`u64` 4-ary tournament heap over `(score, node)` pairs (`bpath`-style
/// branchless 2-level child minimum with hole-moving sift).
///
/// The order is by score and then by node id, so a traversal is
/// reproducible: two runs over the same graph take the same path. The
/// heap is either a max-heap (closest candidate first: stores bitwise-inverted
/// packed keys) or a min-heap (worst result first, so it can be dropped).
#[derive(Default)]
struct Heap {
    items: Vec<u64>,
    max: bool,
}

impl Heap {
    /// A heap that hands out the largest score first.
    fn max() -> Self {
        Self {
            items: Vec::new(),
            max: true,
        }
    }

    /// A heap that hands out the smallest score first.
    fn min() -> Self {
        Self {
            items: Vec::new(),
            max: false,
        }
    }

    fn clear(&mut self) {
        self.items.clear();
    }

    fn len(&self) -> usize {
        self.items.len()
    }

    #[inline(always)]
    fn encode(&self, score: i32, node: u32) -> u64 {
        let p = pack_cand(score, node);
        if self.max { !p } else { p }
    }

    #[inline(always)]
    fn decode(&self, raw: u64) -> (i32, u32) {
        unpack_cand(if self.max { !raw } else { raw })
    }

    #[inline(always)]
    fn sift_down(&mut self, mut idx: usize, key: u64) {
        let n = self.items.len();
        while (idx << 2) + 1 < n {
            let c1 = (idx << 2) + 1;
            let (best, best_k) = if c1 + 3 < n {
                let d0 = self.items[c1];
                let d1 = self.items[c1 + 1];
                let d2 = self.items[c1 + 2];
                let d3 = self.items[c1 + 3];
                let (b01, m01) = if d1 < d0 { (c1 + 1, d1) } else { (c1, d0) };
                let (b23, m23) = if d3 < d2 { (c1 + 3, d3) } else { (c1 + 2, d2) };
                if m23 < m01 { (b23, m23) } else { (b01, m01) }
            } else {
                let mut b = c1;
                let mut bk = self.items[c1];
                let mut j = c1 + 1;
                while j < n {
                    let ck = self.items[j];
                    if ck < bk {
                        bk = ck;
                        b = j;
                    }
                    j += 1;
                }
                (b, bk)
            };
            if key <= best_k {
                break;
            }
            self.items[idx] = best_k;
            idx = best;
        }
        self.items[idx] = key;
    }

    #[inline(always)]
    fn push_raw(&mut self, key: u64) {
        let mut idx = self.items.len();
        self.items.push(key);
        while idx > 0 {
            let p = (idx - 1) >> 2;
            let pk = self.items[p];
            if pk <= key {
                break;
            }
            self.items[idx] = pk;
            idx = p;
        }
        self.items[idx] = key;
    }

    #[inline(always)]
    fn push(&mut self, item: (i32, u32)) {
        let key = self.encode(item.0, item.1);
        self.push_raw(key);
    }

    /// Bounded min-heap Top-`cap` insertion: pushes until `len == cap`, then replaces
    /// the root in a single `sift_down` pass whenever `item` improves on the root.
    #[inline(always)]
    fn push_top_k(&mut self, cap: usize, item: (i32, u32)) {
        if cap == 0 {
            return;
        }
        let key = self.encode(item.0, item.1);
        if self.items.len() < cap {
            self.push_raw(key);
        } else if key > self.items[0] {
            self.sift_down(0, key);
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<(i32, u32)> {
        if self.items.is_empty() {
            return None;
        }
        let top = self.decode(self.items[0]);
        let last = self.items.pop().unwrap();
        if !self.items.is_empty() {
            self.sift_down(0, last);
        }
        Some(top)
    }

    #[inline(always)]
    fn peek(&self) -> Option<(i32, u32)> {
        self.items.first().copied().map(|raw| self.decode(raw))
    }
}

/// The scratch a search reuses: the visited marks and the two heaps.
///
/// The visited set is a generation-stamped array rather than a cleared
/// set, so a search costs `O(1)` to start instead of `O(n)`.
#[derive(Default)]
struct Scratch {
    visited: Vec<u32>,
    epoch: u32,
    /// The closest candidate comes out first.
    candidates: Heap,
    /// The worst result comes out first, so it can be dropped.
    results: Heap,
}

impl Scratch {
    /// A scratch with the two heaps the right way round.
    ///
    /// The heaps are NOT both the same: the candidates come out closest
    /// first and the results come out worst first, and a scratch built
    /// with the wrong one explores differently and answers differently.
    /// The constructor is here so the two places that build a scratch
    /// cannot disagree about which heap is which -- and the default
    /// derivation, which makes them BOTH min-heaps, is exactly the kind
    /// of quiet difference that a reader cannot see.
    fn new() -> Self {
        Self {
            visited: Vec::new(),
            epoch: 0,
            candidates: Heap::max(),
            results: Heap::min(),
        }
    }
}

/// A multi-layer HNSW index over int8 codes.
/// The magic of a serialised HNSW index.
pub const MAGIC: &[u8; 8] = b"RGYHNSW1";
/// The version of the serialised form.
pub const VERSION: u32 = 1;

/// The metric's code in the image.
fn metric_code(metric: VectorMetric) -> u32 {
    match metric {
        VectorMetric::Dot => 0,
        VectorMetric::Cosine => 1,
        VectorMetric::L2 => 2,
    }
}

/// The metric of a code, or the default when the code is unknown.
fn metric_from(code: u32) -> VectorMetric {
    match code {
        0 => VectorMetric::Dot,
        2 => VectorMetric::L2,
        _ => VectorMetric::Cosine,
    }
}

/// The quantization's code in the image.
fn quant_code(quant: QuantKind) -> u32 {
    match quant {
        QuantKind::F32 => 0,
        QuantKind::F16 => 1,
        QuantKind::I8 => 2,
        QuantKind::Pq8 => 3,
    }
}

/// The quantization of a code, or the default when the code is unknown.
fn quant_from(code: u32) -> QuantKind {
    match code {
        0 => QuantKind::F32,
        1 => QuantKind::F16,
        3 => QuantKind::Pq8,
        _ => QuantKind::I8,
    }
}

pub struct Hnsw {
    config: AnnConfig,
    dim: usize,
    /// The top level of every node.
    levels: Vec<u8>,
    /// The CSR offsets of the level-0 neighbour lists: `n + 1` entries.
    offsets: Vec<u32>,
    /// The level-0 neighbour lists, `m0` slots a node.
    neighbours: Vec<u32>,
    /// The upper-level CSR: the slot of every node, or [`EMPTY`].
    upper_slots: Vec<u32>,
    /// The CSR offsets of the upper-level lists.
    upper_offsets: Vec<u32>,
    /// The upper-level lists, `m` slots a level.
    upper_neighbours: Vec<u32>,
    /// The codes, SoA, `stride` bytes a node.
    codes: Vec<i8>,
    stride: usize,
    /// The squared L2 norm of every vector.
    norms: Vec<f32>,
    /// The tombstone flags.
    live: Vec<bool>,
    /// The external id of every node.
    node_ids: Vec<VectorId>,
    /// Id map in `BTreeMap` form: deterministic iteration and `O(log N)` insert/lookup.
    id_index: alloc::collections::BTreeMap<VectorId, u32>,
    entry_point: u32,
    max_level: u8,
    /// The int8 dot kernel, chosen once from the host's capability word.
    ///
    /// A plain function pointer: the inner loop calls through it and never
    /// branches on a capability. The choice does not change what the index
    /// stores or what it answers — every kernel accumulates in an exact
    /// integer — it only changes how many instructions the sum costs.
    dot: RawDotFn,
}

impl Hnsw {
    /// A new, empty index.
    ///
    /// The configuration is checked: a graph with `m0 < m`, or with a
    /// zero search width, cannot answer a query, and is refused here
    /// rather than at the first insert.
    ///
    /// The index runs the kernel the empty capability word selects until a
    /// word says otherwise: see [`Hnsw::with_caps`] and [`Hnsw::set_caps`].
    /// That is the scalar kernel on x86-64, and the NEON one on aarch64,
    /// where NEON is mandatory and the empty word still has a vector
    /// kernel to hand out. Either is exact, so the choice does not change
    /// what the index answers; a caller that wants the scalar kernel
    /// whatever the target has asks for it: [`Hnsw::set_scalar_kernel`].
    pub fn new(config: AnnConfig) -> Result<Self, AnnError> {
        Self::with_caps(config, SimdCaps::NONE)
    }

    /// A new, empty index whose inner loop runs the kernel the capability
    /// word selects.
    ///
    /// The word comes from the platform's probe — this crate is `no_std`
    /// and cannot detect anything itself, so the answer arrives as plain
    /// booleans and the choice is a function pointer. Every kernel is exact
    /// for every `i8` input, so a host that gets a SIMD kernel here gets
    /// the same graph and the same answers as the scalar one; only the cost
    /// of the dot changes.
    pub fn with_caps(config: AnnConfig, caps: SimdCaps) -> Result<Self, AnnError> {
        if config.dim == 0 {
            return Err(AnnError::InvalidConfig("dimension must be positive"));
        }
        if config.m == 0 {
            return Err(AnnError::InvalidConfig("m must be positive"));
        }
        if config.m0 < config.m {
            return Err(AnnError::InvalidConfig("m0 must be at least m"));
        }
        if config.ef_construction == 0 {
            return Err(AnnError::InvalidConfig("ef_construction must be positive"));
        }
        if config.ef_search == 0 {
            return Err(AnnError::InvalidConfig("ef_search must be positive"));
        }
        let dim = usize::from(config.dim);
        Ok(Self {
            config,
            dim,
            levels: Vec::new(),
            offsets: vec![0],
            neighbours: Vec::new(),
            upper_slots: Vec::new(),
            upper_offsets: vec![0],
            upper_neighbours: Vec::new(),
            codes: Vec::new(),
            stride: quant::align_up(dim, 64),
            norms: Vec::new(),
            live: Vec::new(),
            node_ids: Vec::new(),
            id_index: alloc::collections::BTreeMap::new(),
            entry_point: EMPTY,
            max_level: 0,
            dot: select_dot_raw(caps),
        })
    }

    /// Re-select the int8 kernel of an index that was read from an image.
    ///
    /// A serialised index carries codes, not a host's capabilities — the
    /// capabilities belong to the machine that is reading it. A reader
    /// that wants the vector kernel calls this once after
    /// [`Hnsw::from_bytes`]; an index that is not told runs the kernel of
    /// the empty word, which is exact and slower, and a caller that forgot
    /// hears it from the clock rather than from a wrong answer.
    pub fn set_caps(&mut self, caps: SimdCaps) {
        self.dot = select_dot_raw(caps);
    }

    /// Run the scalar kernel, whatever the target has and whatever the
    /// capability word said.
    ///
    /// The scalar kernel is the oracle the vector kernels are held to, and
    /// a measurement of what a vector kernel buys needs both numbers from
    /// the same graph. On a target whose empty word already selects a
    /// vector kernel — aarch64, where NEON is mandatory — the empty word
    /// is not that door, and this is.
    pub fn set_scalar_kernel(&mut self) {
        self.dot = select_dot_raw_forced(SimdCaps::NONE, true);
    }

    /// The configuration of the index.
    pub fn ann_config(&self) -> AnnConfig {
        self.config
    }

    /// The number of nodes in the graph, tombstones included.
    pub fn node_count(&self) -> usize {
        self.levels.len()
    }

    /// The dimension of the vectors this index holds.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// The number of live vectors.
    pub fn live_len(&self) -> u64 {
        self.live.iter().filter(|&&l| l).count() as u64
    }

    /// Whether the index holds no live vector.
    pub fn is_empty(&self) -> bool {
        self.live_len() == 0
    }

    /// The number of neighbour slots a level holds.
    fn capacity(&self, level: u8) -> usize {
        if level == 0 {
            usize::from(self.config.m0)
        } else {
            usize::from(self.config.m)
        }
    }

    /// The level of a node, from a deterministic hash of its id.
    ///
    /// The distribution is the usual one: the probability of level `L` or
    /// more is `1/M^L`. The thresholds are computed in Q16.16, so no
    /// logarithm is needed — `core` has no `ln`, and the design does not
    /// want one.
    fn level_for(&self, id: VectorId) -> u8 {
        let draw = mix64(LEVEL_SEED ^ id);
        // 24 bits of uniform draw, compared against the Q16.16 thresholds.
        let u = (draw >> 40) as u32;
        let mut level = 0u8;
        let mut threshold = 65536u32 / u32::from(self.config.m);
        // The draw is a 24-bit fraction; the threshold is a Q16.16 one.
        // `u / 2^24 < threshold / 2^16` is `u < threshold * 2^8`.
        while threshold > 0 && u < threshold.saturating_mul(256) {
            level += 1;
            threshold /= u32::from(self.config.m);
        }
        level
    }

    /// The node of an id, if the index holds it.
    fn lookup(&self, id: VectorId) -> Option<u32> {
        self.id_index.get(&id).copied()
    }

    /// The codes of a node.
    fn codes_of(&self, node: u32) -> &[i8] {
        let start = node as usize * self.stride;
        &self.codes[start..start + self.dim]
    }

    /// The similarity of two nodes: the dot of their codes.
    ///
    /// The raw integer dot is enough for a comparison; the Q16.16
    /// rescaling is a positive factor and would not change the order.
    fn similarity(&self, a: u32, b: u32) -> i32 {
        (self.dot)(self.codes_of(a), self.codes_of(b)) as i32
    }

    /// The score of a node against a query, in Q16.16.
    ///
    /// For the cosine and the dot metrics it is the dequantised dot
    /// product. For the L2 metric it is the negated squared distance, so
    /// that the descending order means the same thing for every metric.
    fn score(&self, query: &[i8], query_norm: f32, node: u32) -> i32 {
        let acc = (self.dot)(query, self.codes_of(node));
        match self.config.metric {
            VectorMetric::L2 => {
                let step = ScaleQ16::NORMALISED.to_f32();
                let dot = acc as f32 * step * step;
                let distance = self.norms[node as usize] + query_norm - 2.0 * dot;
                -quant::round_to_i32(distance * 65536.0)
            }
            VectorMetric::Dot | VectorMetric::Cosine => {
                let s = i64::from(ScaleQ16::NORMALISED.raw());
                scalar::rescale_q16(acc, s, s)
            }
        }
    }

    /// The slot range of a node's level-0 list.
    fn level0_range(&self, node: u32) -> (usize, usize) {
        let i = node as usize;
        (self.offsets[i] as usize, self.offsets[i + 1] as usize)
    }

    /// The slot range of a node's list at an upper level.
    fn upper_range(&self, node: u32, level: u8) -> (usize, usize) {
        let slot = self.upper_slots[node as usize];
        if slot == EMPTY {
            return (0, 0);
        }
        let base = self.upper_offsets[slot as usize] as usize;
        let width = usize::from(self.config.m);
        let start = base + (usize::from(level) - 1) * width;
        (start, start + width)
    }

    /// The slot range of a node's list at any level.
    fn range(&self, node: u32, level: u8) -> (usize, usize) {
        if level == 0 {
            self.level0_range(node)
        } else {
            self.upper_range(node, level)
        }
    }

    /// The neighbours of a node at a level.
    fn neighbours_at(&self, node: u32, level: u8) -> &[u32] {
        let (start, end) = self.range(node, level);
        if level == 0 {
            &self.neighbours[start..end]
        } else {
            &self.upper_neighbours[start..end]
        }
    }

    /// Write a node's neighbour list at a level.
    fn set_list(&mut self, node: u32, level: u8, kept: &[u32]) {
        let (start, end) = self.range(node, level);
        let width = end - start;
        let target: &mut [u32] = if level == 0 {
            &mut self.neighbours[start..end]
        } else {
            &mut self.upper_neighbours[start..end]
        };
        target.fill(EMPTY);
        for (slot, &neighbour) in target.iter_mut().zip(kept.iter()) {
            *slot = neighbour;
        }
        debug_assert!(kept.len() <= width);
    }

    /// The HNSW neighbour-selection heuristic.
    ///
    /// A candidate is kept when it is at least as close to the base as it
    /// is to any of the neighbours already kept. The rule buys diversity:
    /// a node that is surrounded by near-duplicates is a dead end for a
    /// search.
    ///
    /// The candidates the rule rejects are kept in reserve and fill the
    /// list up afterwards. A list that ends up shorter than its capacity
    /// makes the graph sparser than it has to be, and a sparse graph
    /// fragments: the search cannot reach what is behind a hole.
    fn select_neighbours(&self, base: u32, candidates: &[(i32, u32)], cap: usize) -> Vec<u32> {
        let mut kept: Vec<u32> = Vec::new();
        let mut discarded: Vec<u32> = Vec::new();
        for &(_, candidate) in candidates {
            if kept.len() >= cap {
                break;
            }
            let to_base = self.similarity(candidate, base);
            let mut keep = true;
            for &other in &kept {
                if self.similarity(candidate, other) > to_base {
                    keep = false;
                    break;
                }
            }
            if keep {
                kept.push(candidate);
            } else {
                discarded.push(candidate);
            }
        }
        for candidate in discarded {
            if kept.len() >= cap {
                break;
            }
            kept.push(candidate);
        }
        kept
    }

    /// Add an edge, keeping the list within its capacity.
    fn add_edge(&mut self, from: u32, to: u32, level: u8) {
        let (start, end) = self.range(from, level);
        let width = end - start;
        let list: &[u32] = if level == 0 {
            &self.neighbours[start..end]
        } else {
            &self.upper_neighbours[start..end]
        };
        if list.contains(&to) {
            return;
        }
        let used = list.iter().filter(|&&x| x != EMPTY).count();
        if used < width {
            let free = list.iter().position(|&x| x == EMPTY).unwrap_or(0);
            if level == 0 {
                self.neighbours[start + free] = to;
            } else {
                self.upper_neighbours[start + free] = to;
            }
            return;
        }
        // The list is full: the new edge has to win a place.
        let mut candidates: Vec<(i32, u32)> = list
            .iter()
            .filter(|&&x| x != EMPTY)
            .map(|&x| (self.similarity(from, x), x))
            .collect();
        candidates.push((self.similarity(from, to), to));
        candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let kept = self.select_neighbours(from, &candidates, width);
        self.set_list(from, level, &kept);
    }

    /// The greedy search of one layer.
    ///
    /// The result is the `ef` best nodes of the layer, sorted by score
    /// descending. `ef = 1` is the descent from the top of the graph.
    fn search_layer(
        &self,
        scratch: &mut Scratch,
        query: &[i8],
        query_norm: f32,
        entry: &[u32],
        ef: usize,
        level: u8,
    ) -> Vec<(i32, u32)> {
        scratch.epoch = scratch.epoch.wrapping_add(1);
        if scratch.epoch == 0 {
            for mark in scratch.visited.iter_mut() {
                *mark = 0;
            }
            scratch.epoch = 1;
        }
        let nodes = self.node_count();
        if scratch.visited.len() < nodes {
            scratch.visited.resize(nodes, 0);
        }
        scratch.candidates.clear();
        scratch.results.clear();

        for &node in entry {
            if node == EMPTY {
                continue;
            }
            let index = node as usize;
            if scratch.visited[index] == scratch.epoch {
                continue;
            }
            scratch.visited[index] = scratch.epoch;
            let score = self.score(query, query_norm, node);
            // A tombstoned node is still worth traversing: the graph may
            // lead through it to a live neighbour. It is never a result.
            scratch.candidates.push((score, node));
            if self.live[index] {
                scratch.results.push((score, node));
            }
        }

        while let Some((score, node)) = scratch.candidates.pop() {
            if scratch.results.len() >= ef
                && let Some((worst, _)) = scratch.results.peek()
                && score < worst
            {
                break;
            }
            for &neighbour in self.neighbours_at(node, level) {
                if neighbour == EMPTY {
                    continue;
                }
                let index = neighbour as usize;
                if scratch.visited[index] == scratch.epoch {
                    continue;
                }
                scratch.visited[index] = scratch.epoch;
                let neighbour_score = self.score(query, query_norm, neighbour);
                let accept_candidate = if scratch.results.len() >= ef
                    && let Some((worst, _)) = scratch.results.peek()
                {
                    neighbour_score >= worst
                } else {
                    true
                };
                if accept_candidate {
                    scratch.candidates.push((neighbour_score, neighbour));
                }
                if self.live[index] {
                    scratch.results.push_top_k(ef, (neighbour_score, neighbour));
                }
            }
        }

        // Unpack retained `(score, node)` keys while `scratch.results.items` keeps its buffer.
        let mut found: Vec<(i32, u32)> = scratch
            .results
            .items
            .iter()
            .map(|&raw| scratch.results.decode(raw))
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        found
    }

    /// The descent from the top of the graph to a layer.
    ///
    /// `from` is the top level and `to` the level the caller wants the
    /// entry points for; every level in between is searched with `ef = 1`,
    /// which is the greedy descent of the original paper.
    fn descend_to(
        &self,
        scratch: &mut Scratch,
        query: &[i8],
        query_norm: f32,
        entry: &[u32],
        from: u8,
        to: u8,
    ) -> Vec<u32> {
        let mut current: Vec<u32> = entry.to_vec();
        let mut at = from;
        while at > to {
            let found = self.search_layer(scratch, query, query_norm, &current, 1, at);
            if found.is_empty() {
                break;
            }
            current = found.iter().map(|&(_, node)| node).collect();
            at -= 1;
        }
        current
    }

    /// Insert a vector.
    ///
    /// The vector is quantised with the global step, so the codes of two
    /// vectors are comparable. The id must be new: an id that is already
    /// in the index is refused rather than silently replacing the vector,
    /// because a replaced vector would leave the graph pointing at codes
    /// that no longer belong to it.
    pub fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), AnnError> {
        if vector.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.config.dim,
                found: vector.len(),
            });
        }
        if self.lookup(id).is_some() {
            return Err(AnnError::DuplicateId);
        }

        let node = self.node_count() as u32;
        let level = self.level_for(id);
        let mut code = vec![0i8; self.dim];
        quant::quantize_global(vector, ScaleQ16::NORMALISED, &mut code);
        let norm = quant::norm_squared(vector);

        self.levels.push(level);
        self.offsets
            .push(self.neighbours.len() as u32 + self.config.m0 as u32);
        self.neighbours
            .extend(core::iter::repeat_n(EMPTY, usize::from(self.config.m0)));
        if level > 0 {
            let slot = (self.upper_offsets.len() - 1) as u32;
            let width = usize::from(self.config.m) * usize::from(level);
            self.upper_slots.push(slot);
            self.upper_offsets
                .push(self.upper_neighbours.len() as u32 + width as u32);
            self.upper_neighbours
                .extend(core::iter::repeat_n(EMPTY, width));
        } else {
            self.upper_slots.push(EMPTY);
        }
        self.codes.extend_from_slice(&code);
        self.codes
            .extend(core::iter::repeat_n(0, self.stride - self.dim));
        self.norms.push(norm);
        self.live.push(true);
        self.node_ids.push(id);
        self.id_index.insert(id, node);

        if self.node_count() == 1 {
            self.entry_point = node;
            self.max_level = level;
            return Ok(());
        }

        // The descent from the top of the graph to the node's level.
        let entry = [self.entry_point];
        let top = self.max_level.min(level);
        let mut scratch = Scratch::new();
        let candidates = if self.max_level > top {
            self.descend_to(&mut scratch, &code, norm, &entry, self.max_level, top)
        } else {
            entry.to_vec()
        };
        let mut candidates = candidates;
        if candidates.is_empty() {
            candidates = vec![self.entry_point];
        }

        // The connection phase, from the node's level down to level 0.
        let mut found = self.search_layer(
            &mut scratch,
            &code,
            norm,
            &candidates,
            usize::from(self.config.ef_construction),
            top,
        );
        for lvl in (0..=top).rev() {
            let cap = self.capacity(lvl);
            let chosen = self.select_neighbours(node, &found, cap);
            for &neighbour in &chosen {
                self.add_edge(node, neighbour, lvl);
                self.add_edge(neighbour, node, lvl);
            }
            if lvl > 0 {
                found = self.search_layer(
                    &mut scratch,
                    &code,
                    norm,
                    &chosen,
                    usize::from(self.config.ef_construction),
                    lvl - 1,
                );
            }
        }

        if level > self.max_level {
            self.max_level = level;
            self.entry_point = node;
        }
        Ok(())
    }

    /// Tombstone a vector.
    ///
    /// The node stays in the graph: unlinking it is `O(M)` and can
    /// disconnect the graph. The vector stops being a result, and
    /// [`Hnsw::compact`] reclaims it later.
    pub fn delete(&mut self, id: VectorId) -> Result<bool, AnnError> {
        let node = self.lookup(id).ok_or(AnnError::UnknownId)?;
        let index = node as usize;
        if !self.live[index] {
            return Ok(false);
        }
        self.live[index] = false;
        Ok(true)
    }

    /// Rebuild the graph from the vectors that are still live.
    ///
    /// `live` decides which ids survive. A tombstoned vector is removed
    /// whatever the closure says: it is already dead.
    ///
    /// The edges are carried over, not rebuilt: only the nodes that are
    /// gone, and the edges that pointed at them, are dropped. The result
    /// is the same graph without the dead nodes.
    pub fn compact(&mut self, live: &dyn Fn(VectorId) -> bool) -> Result<u64, AnnError> {
        let nodes = self.node_count();
        let mut survivors: Vec<u32> = Vec::new();
        let mut remap = vec![EMPTY; nodes];
        for node in 0..nodes {
            let index = node;
            if self.live[index] && live(self.node_ids[index]) {
                remap[index] = survivors.len() as u32;
                survivors.push(node as u32);
            }
        }
        let removed = (nodes - survivors.len()) as u64;
        if removed == 0 {
            return Ok(0);
        }

        let mut levels = Vec::with_capacity(survivors.len());
        let mut offsets = Vec::with_capacity(survivors.len() + 1);
        let mut neighbours = Vec::new();
        let mut upper_slots = Vec::with_capacity(survivors.len());
        let mut upper_offsets = vec![0u32];
        let mut upper_neighbours = Vec::new();
        let mut codes = Vec::new();
        let mut norms = Vec::with_capacity(survivors.len());
        let mut node_ids = Vec::with_capacity(survivors.len());
        let mut live_flags = Vec::with_capacity(survivors.len());
        let m0 = usize::from(self.config.m0);
        let m = usize::from(self.config.m);

        for &old in &survivors {
            let old_index = old as usize;
            levels.push(self.levels[old_index]);
            offsets.push(neighbours.len() as u32);
            let (start, end) = self.level0_range(old);
            let kept: Vec<u32> = self.neighbours[start..end]
                .iter()
                .copied()
                .filter(|&x| x != EMPTY)
                .filter(|&x| remap[x as usize] != EMPTY)
                .map(|x| remap[x as usize])
                .collect();
            let used = kept.len();
            neighbours.extend(kept);
            neighbours.extend(core::iter::repeat_n(EMPTY, m0 - used));

            let level = self.levels[old_index];
            if level > 0 {
                let slot = (upper_offsets.len() - 1) as u32;
                upper_slots.push(slot);
                for lvl in 1..=level {
                    let (start, end) = self.upper_range(old, lvl);
                    let kept: Vec<u32> = self.upper_neighbours[start..end]
                        .iter()
                        .copied()
                        .filter(|&x| x != EMPTY)
                        .filter(|&x| remap[x as usize] != EMPTY)
                        .map(|x| remap[x as usize])
                        .collect();
                    let used = kept.len();
                    upper_neighbours.extend(kept);
                    upper_neighbours.extend(core::iter::repeat_n(EMPTY, m - used));
                }
                upper_offsets.push(upper_neighbours.len() as u32);
            } else {
                upper_slots.push(EMPTY);
            }

            let code_start = old as usize * self.stride;
            codes.extend_from_slice(&self.codes[code_start..code_start + self.stride]);
            norms.push(self.norms[old_index]);
            node_ids.push(self.node_ids[old_index]);
            live_flags.push(true);
        }
        offsets.push(neighbours.len() as u32);

        // The entry point: the survivor with the highest level, and among
        // those the lowest node number.
        let mut entry_point = EMPTY;
        let mut max_level = 0u8;
        for (index, &old) in survivors.iter().enumerate() {
            let level = self.levels[old as usize];
            if entry_point == EMPTY || level > max_level {
                max_level = level;
                entry_point = index as u32;
            }
        }

        self.levels = levels;
        self.offsets = offsets;
        self.neighbours = neighbours;
        self.upper_slots = upper_slots;
        self.upper_offsets = upper_offsets;
        self.upper_neighbours = upper_neighbours;
        self.codes = codes;
        self.norms = norms;
        self.live = live_flags;
        self.node_ids = node_ids;
        self.id_index = self
            .id_index
            .iter()
            .filter(|&(&_, &node)| remap[node as usize] != EMPTY)
            .map(|(&id, &node)| (id, remap[node as usize]))
            .collect();
        self.entry_point = entry_point;
        self.max_level = max_level;
        Ok(removed)
    }

    /// Search the index.
    ///
    /// The hits are ordered by score descending and then by id ascending.
    pub fn search_hits(
        &self,
        query: &[f32],
        k: usize,
        out: &mut [AnnHit],
    ) -> Result<usize, AnnError> {
        if query.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.config.dim,
                found: query.len(),
            });
        }
        let wanted = k.min(out.len());
        if wanted == 0 || self.node_count() == 0 {
            return Ok(0);
        }
        let mut code = vec![0i8; self.dim];
        quant::quantize_global(query, ScaleQ16::NORMALISED, &mut code);
        let norm = quant::norm_squared(query);

        let mut scratch = Scratch::new();
        let entry = vec![self.entry_point];
        let candidates = if self.max_level > 0 {
            self.descend_to(&mut scratch, &code, norm, &entry, self.max_level, 0)
        } else {
            entry
        };
        let found = self.search_layer(
            &mut scratch,
            &code,
            norm,
            &candidates,
            usize::from(self.config.ef_search),
            0,
        );

        let mut hits: Vec<(i32, VectorId)> = found
            .into_iter()
            .map(|(score, node)| (score, self.node_ids[node as usize]))
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let count = hits.len().min(wanted);
        for (slot, &(score, id)) in hits.iter().take(count).enumerate() {
            out[slot] = AnnHit {
                id,
                score_q16: score,
            };
        }
        Ok(count)
    }

    /// Distance weight between two live graph nodes under the index metric.
    fn edge_distance(&self, u: u32, v: u32) -> f64 {
        let step = f64::from(ScaleQ16::NORMALISED.to_f32());
        let dot = f64::from(self.similarity(u, v)) * step * step;
        let nu = f64::from(self.norms[u as usize]);
        let nv = f64::from(self.norms[v as usize]);
        let w = match self.config.metric {
            VectorMetric::L2 => sqrt_core_f64((nu + nv - 2.0 * dot).max(0.0)),
            VectorMetric::Cosine | VectorMetric::Dot => {
                let denom = sqrt_core_f64((nu * nv).max(0.0));
                if denom > 0.0 {
                    1.0 - (dot / denom).clamp(-1.0, 1.0)
                } else {
                    1.0
                }
            }
        };
        if w.is_finite() { w.max(1e-6) } else { 1.0 }
    }

    /// Project the live level-0 HNSW proximity graph into a weighted
    /// [`bpath_simd::CsrGraph`] (`node_count()` vertices; tombstoned nodes keep
    /// isolated vertex slots and carry no arcs).
    pub fn to_bpath_graph(&self) -> bpath_simd::CsrGraph {
        let n = self.node_count();
        let mut arcs: Vec<(u32, u32, f64)> = Vec::new();
        for u in 0..n {
            if !self.live[u] {
                continue;
            }
            let u32_id = u as u32;
            for &v in self.neighbours_at(u32_id, 0) {
                if v == EMPTY || v == u32_id {
                    continue;
                }
                let vi = v as usize;
                if vi >= n || !self.live[vi] {
                    continue;
                }
                arcs.push((u32_id, v, self.edge_distance(u32_id, v)));
            }
        }
        bpath_simd::CsrGraph::from_directed(n as u32, arcs)
            .expect("live HNSW level-0 arcs have valid node indices and finite positive weights")
    }

    /// Project the live level-0 HNSW proximity graph into an 8-byte/arc
    /// SWAR-packed `f32` [`bpath_simd::CompactGraph`] (50% less CSR RAM than
    /// [`Hnsw::to_bpath_graph`]; tombstoned nodes stay isolated with no arcs).
    pub fn to_bpath_compact_graph(&self) -> bpath_simd::CompactGraph {
        let n = self.node_count();
        let mut arcs: Vec<(u32, u32, f32)> = Vec::new();
        for u in 0..n {
            if !self.live[u] {
                continue;
            }
            let u32_id = u as u32;
            for &v in self.neighbours_at(u32_id, 0) {
                if v == EMPTY || v == u32_id {
                    continue;
                }
                let vi = v as usize;
                if vi >= n || !self.live[vi] {
                    continue;
                }
                let w = self.edge_distance(u32_id, v) as f32;
                let w = if w.is_finite() { w.max(1e-6) } else { 1.0 };
                arcs.push((u32_id, v, w));
            }
        }
        bpath_simd::CompactGraph::from_directed(n as u32, arcs).expect(
            "live HNSW level-0 arcs have valid node indices and finite positive f32 weights",
        )
    }

    /// Project the live level-0 HNSW proximity graph into a bidirectional
    /// [`bpath_simd::BiCsrGraph`] (forward + transposed reverse CSR) suitable
    /// for bidirectional and ALT landmark shortest-path queries.
    pub fn to_bpath_bi_graph(&self) -> bpath_simd::BiCsrGraph {
        bpath_simd::BiCsrGraph::from_csr(self.to_bpath_graph())
    }

    /// Build a reusable [`SemanticGraph`] snapshot backed by `bpath-simd`'s
    /// 8-byte/arc [`bpath_simd::CompactGraph`], reusable workspaces, and
    /// optional lazy bidirectional / ALT landmark acceleration.
    pub fn semantic_graph(&self) -> SemanticGraph {
        let compact = self.to_bpath_compact_graph();
        let cap = compact.num_nodes() as usize;
        SemanticGraph {
            compact,
            bi: None,
            landmarks: None,
            cws: bpath_simd::CompactWorkspace::with_capacity(cap),
            ws: bpath_simd::Workspace::with_capacity(cap),
            live: self.live.clone(),
            node_ids: self.node_ids.clone(),
            id_index: self.id_index.clone(),
        }
    }

    fn resolve_live_seed(&self, id: VectorId) -> Result<u32, AnnError> {
        let node = self.lookup(id).ok_or(AnnError::UnknownId)?;
        if !self.live[node as usize] {
            return Err(AnnError::UnknownId);
        }
        Ok(node)
    }

    fn resolve_bpath_seeds(
        &self,
        seeds: &[VectorId],
        max_dist: f64,
    ) -> Result<Option<Vec<u32>>, AnnError> {
        if max_dist.is_nan() || max_dist < 0.0 {
            return Err(AnnError::InvalidConfig(
                "max_dist must be non-negative and non-NaN",
            ));
        }
        if seeds.is_empty() || self.live_len() == 0 {
            return Ok(None);
        }
        let mut seed_nodes = Vec::with_capacity(seeds.len());
        for &sid in seeds {
            let node = self.resolve_live_seed(sid)?;
            if !seed_nodes.contains(&node) {
                seed_nodes.push(node);
            }
        }
        Ok(Some(seed_nodes))
    }

    fn map_bpath_err(err: bpath_simd::BpathError) -> AnnError {
        match err {
            bpath_simd::BpathError::BadSource(_)
            | bpath_simd::BpathError::BadTarget(_)
            | bpath_simd::BpathError::VertexOutOfBounds => AnnError::UnknownId,
            bpath_simd::BpathError::InvalidWeight
            | bpath_simd::BpathError::NoSeeds
            | bpath_simd::BpathError::DuplicateSeed(_)
            | bpath_simd::BpathError::InvalidSeedPotentials
            | bpath_simd::BpathError::BadBudget
            | bpath_simd::BpathError::Truncated => {
                AnnError::InvalidConfig("invalid bpath query parameters")
            }
        }
    }

    /// Sublinear $O(|V_B| + |E_B|)$ bounded multi-source semantic neighborhood
    /// query over the live level-0 HNSW graph via [`bpath_simd::query_sparse`].
    ///
    /// Returns `(id, graph_distance)` sorted deterministically by `(distance, id)`.
    pub fn semantic_neighborhood(
        &self,
        seeds: &[VectorId],
        max_dist: f64,
        limit: usize,
    ) -> Result<Vec<(VectorId, f64)>, AnnError> {
        let Some(seed_nodes) = self.resolve_bpath_seeds(seeds, max_dist)? else {
            return Ok(Vec::new());
        };
        let graph = self.to_bpath_graph();
        let mut ws = bpath_simd::Workspace::new();
        let mut settled = Vec::new();
        let opts = bpath_simd::Options {
            budget: max_dist,
            bound_mode: bpath_simd::BoundMode::Inclusive,
            max_settled: u32::try_from(limit).unwrap_or(u32::MAX),
            ..bpath_simd::Options::default()
        };
        bpath_simd::query_sparse(&mut ws, &graph, &seed_nodes, None, &opts, &mut settled)
            .map_err(Self::map_bpath_err)?;
        let mut out: Vec<(VectorId, f64)> = settled
            .into_iter()
            .filter_map(|e| {
                let vi = e.v as usize;
                self.live
                    .get(vi)
                    .copied()
                    .filter(|&l| l)
                    .map(|_| (self.node_ids[vi], e.d))
            })
            .collect();
        out.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    /// Single-pass multi-source semantic Voronoi catchment partitioning over the live
    /// level-0 HNSW graph via [`bpath_simd::voronoi`].
    ///
    /// Returns `(node_id, owner_seed_id, graph_distance)` sorted deterministically
    /// by `(owner_seed_id, graph_distance, node_id)`.
    pub fn semantic_voronoi(
        &self,
        seeds: &[VectorId],
        max_dist: f64,
    ) -> Result<Vec<(VectorId, VectorId, f64)>, AnnError> {
        let Some(seed_nodes) = self.resolve_bpath_seeds(seeds, max_dist)? else {
            return Ok(Vec::new());
        };
        let graph = self.to_bpath_graph();
        let mut ws = bpath_simd::Workspace::new();
        let mut settled = Vec::new();
        bpath_simd::voronoi(&mut ws, &graph, &seed_nodes, max_dist, &mut settled)
            .map_err(Self::map_bpath_err)?;
        let mut out: Vec<(VectorId, VectorId, f64)> = settled
            .into_iter()
            .filter_map(|e| {
                let vi = e.v as usize;
                let ri = e.root as usize;
                if self.live.get(vi).copied() == Some(true)
                    && self.live.get(ri).copied() == Some(true)
                {
                    Some((self.node_ids[vi], self.node_ids[ri], e.d))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2)).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    /// Point-to-point shortest semantic bridge path over the live level-0 HNSW graph
    /// via [`bpath_simd::shortest_path`].
    pub fn semantic_path(
        &self,
        from: VectorId,
        to: VectorId,
    ) -> Result<Option<(f64, Vec<VectorId>)>, AnnError> {
        let start = self.resolve_live_seed(from)?;
        let goal = self.resolve_live_seed(to)?;
        if from == to {
            return Ok(Some((0.0, alloc::vec![from])));
        }
        let graph = self.to_bpath_graph();
        let mut ws = bpath_simd::Workspace::new();
        let Some((cost, nodes)) =
            bpath_simd::shortest_path(&mut ws, &graph, start, goal).map_err(Self::map_bpath_err)?
        else {
            return Ok(None);
        };
        let ids = nodes
            .into_iter()
            .map(|idx| self.node_ids[idx as usize])
            .collect();
        Ok(Some((cost, ids)))
    }

    /// The index as bytes, for the store.
    ///
    /// The image is the WHOLE index, not a picture of it: the graph, the
    /// codes, the tombstones, the ids and the norms. A reader that got
    /// less would build a different index, and the neighbours it found
    /// would not be the neighbours this one found.
    ///
    /// The bytes carry a MAGIC and a VERSION, so a reader refuses what it
    /// does not know rather than misreading it. And they are DETERMINISTIC:
    /// the same index serialised twice gives the same bytes, which is what
    /// makes the index's own checksum worth anything.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96 + self.storage_bytes());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.stride as u32).to_le_bytes());
        out.extend_from_slice(&u32::from(self.config.m).to_le_bytes());
        out.extend_from_slice(&u32::from(self.config.m0).to_le_bytes());
        out.extend_from_slice(&u32::from(self.config.ef_construction).to_le_bytes());
        out.extend_from_slice(&u32::from(self.config.ef_search).to_le_bytes());
        out.extend_from_slice(&self.entry_point.to_le_bytes());
        out.extend_from_slice(&u32::from(self.max_level).to_le_bytes());
        out.extend_from_slice(&(self.levels.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.offsets.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.neighbours.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.upper_slots.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.upper_offsets.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.upper_neighbours.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.codes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.node_ids.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.norms.len() as u32).to_le_bytes());
        out.extend_from_slice(&(metric_code(self.config.metric)).to_le_bytes());
        out.extend_from_slice(&(quant_code(self.config.quant)).to_le_bytes());
        // The remaining header is reserved, and it is ZERO: a reader that
        // refuses an unknown version will not be tempted by a stray byte.
        out.resize(96, 0);

        out.extend_from_slice(&self.levels);
        for offset in &self.offsets {
            out.extend_from_slice(&offset.to_le_bytes());
        }
        for neighbour in &self.neighbours {
            out.extend_from_slice(&neighbour.to_le_bytes());
        }
        for slot in &self.upper_slots {
            out.extend_from_slice(&slot.to_le_bytes());
        }
        for offset in &self.upper_offsets {
            out.extend_from_slice(&offset.to_le_bytes());
        }
        for neighbour in &self.upper_neighbours {
            out.extend_from_slice(&neighbour.to_le_bytes());
        }
        out.extend(self.codes.iter().map(|&code| code as u8));
        // The tombstones go out as a bitmask: one bit a node, and the
        // bitmap's length is implied by the node count.
        for chunk in self.live.chunks(8) {
            let mut byte = 0u8;
            for (bit, flag) in chunk.iter().enumerate() {
                if *flag {
                    byte |= 1 << bit;
                }
            }
            out.push(byte);
        }
        for id in &self.node_ids {
            out.extend_from_slice(&id.to_le_bytes());
        }
        for norm in &self.norms {
            out.extend_from_slice(&norm.to_le_bytes());
        }
        out
    }

    /// How many bytes the index's storage takes.
    fn storage_bytes(&self) -> usize {
        self.levels.len()
            + self.offsets.len() * 4
            + self.neighbours.len() * 4
            + self.upper_slots.len() * 4
            + self.upper_offsets.len() * 4
            + self.upper_neighbours.len() * 4
            + self.codes.len()
            + self.live.len().div_ceil(8)
            + self.node_ids.len() * 8
            + self.norms.len() * 4
    }

    /// Read an index from the bytes [`Hnsw::to_bytes`] wrote.
    ///
    /// A truncated image, an image with a length that does not fit, and an
    /// image of another format are all REFUSED -- not misread. A reader
    /// that guessed would build a graph that answers with neighbours from
    /// a graph that never existed, and the answers would look fine.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AnnError> {
        if bytes.len() < 96 {
            return Err(AnnError::InvalidConfig(
                "the image is too short to be an index",
            ));
        }
        if &bytes[0..8] != MAGIC {
            return Err(AnnError::InvalidConfig("the image is not an HNSW index"));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap_or([0; 4]));
        if version != VERSION {
            return Err(AnnError::InvalidConfig(
                "the index's version is not this one",
            ));
        }
        let at = |offset: usize| -> u32 {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or([0; 4]))
        };
        let dim = at(12) as usize;
        let stride = at(16) as usize;
        let m = at(20) as u16;
        let m0 = at(24) as u16;
        let ef_construction = at(28) as u16;
        let ef_search = at(32) as u16;
        let entry_point = at(36);
        let max_level = at(40) as u8;
        let levels_len = at(44) as usize;
        let offsets_len = at(48) as usize;
        let neighbours_len = at(52) as usize;
        let upper_slots_len = at(56) as usize;
        let upper_offsets_len = at(60) as usize;
        let upper_neighbours_len = at(64) as usize;
        let codes_len = at(68) as usize;
        let node_ids_len = at(72) as usize;
        let norms_len = at(76) as usize;
        let metric = metric_from(at(80));
        let quant = quant_from(at(84));

        // The lengths are checked against the buffer BEFORE anything is
        // read out of it: a length that claims more bytes than there are
        // is a corrupt image, and trusting it would read past the end.
        let live_bytes = node_ids_len.div_ceil(8);
        let mut need = 96usize;
        for length in [
            levels_len,
            offsets_len * 4,
            neighbours_len * 4,
            upper_slots_len * 4,
            upper_offsets_len * 4,
            upper_neighbours_len * 4,
            codes_len,
            live_bytes,
            node_ids_len * 8,
            norms_len * 4,
        ] {
            need = need.saturating_add(length);
        }
        if bytes.len() < need {
            return Err(AnnError::InvalidConfig("the image is truncated"));
        }
        // And the lengths must be consistent with EACH OTHER: the node
        // count is what the rest of the arrays are sized by.
        if offsets_len != node_ids_len + 1 {
            return Err(AnnError::InvalidConfig(
                "the image's node count is inconsistent",
            ));
        }
        if node_ids_len != norms_len {
            return Err(AnnError::InvalidConfig(
                "the image's node count is inconsistent",
            ));
        }
        if dim == 0 || stride < dim {
            return Err(AnnError::InvalidConfig(
                "the image's dimensions are impossible",
            ));
        }

        let mut at = 96usize;
        let take = |at: &mut usize, len: usize| -> &[u8] {
            let slice = &bytes[*at..*at + len];
            *at += len;
            slice
        };
        let levels = take(&mut at, levels_len).to_vec();
        // The chunk sizes are named, because a path to a constant is not
        // allowed in a turbofish.
        const U32: usize = 4;
        const U64: usize = 8;
        let mut offsets = Vec::with_capacity(offsets_len);
        for chunk in take(&mut at, offsets_len * 4).as_chunks::<U32>().0 {
            offsets.push(u32::from_le_bytes(*chunk));
        }
        let mut neighbours = Vec::with_capacity(neighbours_len);
        for chunk in take(&mut at, neighbours_len * 4).as_chunks::<U32>().0 {
            neighbours.push(u32::from_le_bytes(*chunk));
        }
        let mut upper_slots = Vec::with_capacity(upper_slots_len);
        for chunk in take(&mut at, upper_slots_len * 4).as_chunks::<U32>().0 {
            upper_slots.push(u32::from_le_bytes(*chunk));
        }
        let mut upper_offsets = Vec::with_capacity(upper_offsets_len);
        for chunk in take(&mut at, upper_offsets_len * 4).as_chunks::<U32>().0 {
            upper_offsets.push(u32::from_le_bytes(*chunk));
        }
        let mut upper_neighbours = Vec::with_capacity(upper_neighbours_len);
        for chunk in take(&mut at, upper_neighbours_len * 4).as_chunks::<U32>().0 {
            upper_neighbours.push(u32::from_le_bytes(*chunk));
        }
        let codes: Vec<i8> = take(&mut at, codes_len)
            .iter()
            .map(|&code| code as i8)
            .collect();
        let live_bytes = take(&mut at, live_bytes);
        let mut live = Vec::with_capacity(node_ids_len);
        for index in 0..node_ids_len {
            live.push(live_bytes[index / 8] & (1 << (index % 8)) != 0);
        }
        let mut node_ids = Vec::with_capacity(node_ids_len);
        for chunk in take(&mut at, node_ids_len * 8).as_chunks::<U64>().0 {
            node_ids.push(u64::from_le_bytes(*chunk));
        }
        let mut norms = Vec::with_capacity(norms_len);
        for chunk in take(&mut at, norms_len * 4).as_chunks::<U32>().0 {
            norms.push(f32::from_le_bytes(*chunk));
        }

        // The id map is REBUILT, not stored: it is a sorted view of the
        // ids and the nodes, and storing it would be storing the same
        // fact twice with a chance of the two copies disagreeing.
        let id_index: alloc::collections::BTreeMap<VectorId, u32> = node_ids
            .iter()
            .enumerate()
            .map(|(node, id)| (*id, node as u32))
            .collect();

        let config = AnnConfig {
            dim: dim as u16,
            metric,
            quant,
            m,
            m0,
            ef_construction,
            ef_search,
            ..AnnConfig::default()
        };
        Ok(Self {
            config,
            dim,
            levels,
            offsets,
            neighbours,
            upper_slots,
            upper_offsets,
            upper_neighbours,
            codes,
            stride,
            norms,
            live,
            node_ids,
            id_index,
            entry_point,
            max_level,
            dot: select_dot_raw(SimdCaps::NONE),
        })
    }
}

impl AnnIndex for Hnsw {
    type Error = AnnError;

    fn config(&self) -> AnnConfig {
        self.config
    }

    fn len(&self) -> u64 {
        self.live_len()
    }

    fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), Self::Error> {
        Hnsw::insert(self, id, vector)
    }

    fn delete(&mut self, id: VectorId) -> Result<bool, Self::Error> {
        Hnsw::delete(self, id)
    }

    fn search(&self, query: &[f32], k: usize, out: &mut [AnnHit]) -> Result<usize, Self::Error> {
        self.search_hits(query, k, out)
    }

    fn compact(&mut self, live: &dyn Fn(VectorId) -> bool) -> Result<u64, Self::Error> {
        Hnsw::compact(self, live)
    }
}

/// Reusable `#![no_std]` semantic proximity-graph view projected from an
/// [`Hnsw`] level-0 graph and powered by `bpath-simd`.
///
/// Holds an 8-byte/arc SWAR-packed `f32` [`bpath_simd::CompactGraph`] alongside
/// reusable [`bpath_simd::CompactWorkspace`] and [`bpath_simd::Workspace`]
/// scratch buffers (eliminating per-query CSR rebuilds and workspace
/// allocations), plus optional lazily materialized [`bpath_simd::BiCsrGraph`]
/// and [`bpath_simd::Landmarks`] (`ALT`) acceleration for point-to-point
/// bridge queries.
pub struct SemanticGraph {
    compact: bpath_simd::CompactGraph,
    bi: Option<bpath_simd::BiCsrGraph>,
    landmarks: Option<bpath_simd::Landmarks>,
    cws: bpath_simd::CompactWorkspace,
    ws: bpath_simd::Workspace,
    live: Vec<bool>,
    node_ids: Vec<VectorId>,
    id_index: alloc::collections::BTreeMap<VectorId, u32>,
}

impl SemanticGraph {
    /// Re-project `index` in place while retaining the allocated
    /// `bpath-simd` workspaces across graph growth.
    pub fn refresh(&mut self, index: &Hnsw) {
        self.compact = index.to_bpath_compact_graph();
        self.bi = None;
        self.landmarks = None;
        self.live.clone_from(&index.live);
        self.node_ids.clone_from(&index.node_ids);
        self.id_index.clone_from(&index.id_index);
    }

    /// Number of vertex slots in the projected graph (tombstones included).
    pub fn node_count(&self) -> usize {
        self.compact.num_nodes() as usize
    }

    /// Number of directed level-0 arcs in the projected graph.
    pub fn arc_count(&self) -> usize {
        self.compact.num_arcs()
    }

    /// CSR memory footprint of the 8-byte/arc [`bpath_simd::CompactGraph`].
    pub fn memory_bytes(&self) -> usize {
        self.compact.memory_bytes()
    }

    /// Number of active `ALT` landmarks (0 until [`Self::build_landmarks`] is called).
    pub fn landmarks_count(&self) -> usize {
        self.landmarks
            .as_ref()
            .map_or(0, bpath_simd::Landmarks::num_landmarks)
    }

    /// Active runtime SIMD execution tier detected by `bpath-simd`.
    pub fn detected_kernel() -> bpath_simd::Kernel {
        bpath_simd::detected_kernel()
    }

    fn resolve_live_seed(&self, id: VectorId) -> Result<u32, AnnError> {
        let &node = self.id_index.get(&id).ok_or(AnnError::UnknownId)?;
        if !self.live.get(node as usize).copied().unwrap_or(false) {
            return Err(AnnError::UnknownId);
        }
        Ok(node)
    }

    fn resolve_seeds(
        &self,
        seeds: &[VectorId],
        max_dist: f32,
    ) -> Result<Option<Vec<u32>>, AnnError> {
        if max_dist.is_nan() || max_dist < 0.0 {
            return Err(AnnError::InvalidConfig(
                "max_dist must be non-negative and non-NaN",
            ));
        }
        if seeds.is_empty() || !self.live.iter().any(|&l| l) {
            return Ok(None);
        }
        let mut seed_nodes = Vec::with_capacity(seeds.len());
        for &sid in seeds {
            let node = self.resolve_live_seed(sid)?;
            if !seed_nodes.contains(&node) {
                seed_nodes.push(node);
            }
        }
        Ok(Some(seed_nodes))
    }

    fn ensure_bi(&mut self) {
        if self.bi.is_none() {
            let n = self.compact.num_nodes();
            let mut arcs = Vec::with_capacity(self.compact.num_arcs());
            for u in 0..n {
                for ai in self.compact.arc_range(u) {
                    let (v, w) = self.compact.arc(ai);
                    arcs.push((u, v, f64::from(w)));
                }
            }
            let bi = bpath_simd::BiCsrGraph::from_directed(n, arcs).expect(
                "CompactGraph arcs have valid node indices and finite non-negative weights",
            );
            self.bi = Some(bi);
        }
    }

    /// Sublinear bounded multi-source neighborhood query over the 8-byte/arc
    /// [`bpath_simd::CompactGraph`] using the reusable [`bpath_simd::CompactWorkspace`].
    ///
    /// Returns `(id, graph_distance)` sorted deterministically by `(distance, id)`.
    pub fn neighborhood(
        &mut self,
        seeds: &[VectorId],
        max_dist: f32,
        limit: usize,
    ) -> Result<Vec<(VectorId, f32)>, AnnError> {
        let Some(seed_nodes) = self.resolve_seeds(seeds, max_dist)? else {
            return Ok(Vec::new());
        };
        let mut settled = Vec::new();
        bpath_simd::driving_distance_compact(
            &mut self.cws,
            &self.compact,
            &seed_nodes,
            max_dist,
            &mut settled,
        )
        .map_err(Hnsw::map_bpath_err)?;
        let mut out: Vec<(VectorId, f32)> = settled
            .into_iter()
            .filter_map(|e| {
                let vi = e.v as usize;
                self.live
                    .get(vi)
                    .copied()
                    .filter(|&l| l)
                    .map(|_| (self.node_ids[vi], e.d))
            })
            .collect();
        out.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        if limit > 0 && out.len() > limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    /// Single-pass multi-source Voronoi catchment partition over the 8-byte/arc
    /// [`bpath_simd::CompactGraph`] using the reusable [`bpath_simd::CompactWorkspace`].
    ///
    /// Returns `(node_id, owner_seed_id, graph_distance)` sorted deterministically
    /// by `(owner_seed_id, graph_distance, node_id)`.
    pub fn voronoi(
        &mut self,
        seeds: &[VectorId],
        max_dist: f32,
    ) -> Result<Vec<(VectorId, VectorId, f32)>, AnnError> {
        let Some(seed_nodes) = self.resolve_seeds(seeds, max_dist)? else {
            return Ok(Vec::new());
        };
        let mut settled = Vec::new();
        bpath_simd::voronoi_compact(
            &mut self.cws,
            &self.compact,
            &seed_nodes,
            max_dist,
            &mut settled,
        )
        .map_err(Hnsw::map_bpath_err)?;
        let mut out: Vec<(VectorId, VectorId, f32)> = settled
            .into_iter()
            .filter_map(|e| {
                let vi = e.v as usize;
                let ri = e.root as usize;
                if self.live.get(vi).copied() == Some(true)
                    && self.live.get(ri).copied() == Some(true)
                {
                    Some((self.node_ids[vi], self.node_ids[ri], e.d))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2)).then(a.0.cmp(&b.0)));
        Ok(out)
    }

    /// Sublinear point-to-point shortest semantic path over the 8-byte/arc
    /// [`bpath_simd::CompactGraph`] using the reusable [`bpath_simd::CompactWorkspace`].
    pub fn path(
        &mut self,
        from: VectorId,
        to: VectorId,
    ) -> Result<Option<(f32, Vec<VectorId>)>, AnnError> {
        let start = self.resolve_live_seed(from)?;
        let goal = self.resolve_live_seed(to)?;
        if from == to {
            return Ok(Some((0.0, alloc::vec![from])));
        }
        let Some((cost, nodes)) =
            bpath_simd::shortest_path_compact(&mut self.cws, &self.compact, start, goal)
                .map_err(Hnsw::map_bpath_err)?
        else {
            return Ok(None);
        };
        let ids = nodes
            .into_iter()
            .map(|idx| self.node_ids[idx as usize])
            .collect();
        Ok(Some((cost, ids)))
    }

    /// Precompute up to `k` `ALT` triangle-inequality landmarks on the lazily
    /// materialized [`bpath_simd::BiCsrGraph`] to accelerate repeated
    /// [`Self::path_bidirectional`] queries. Passing `k == 0` clears cached landmarks.
    pub fn build_landmarks(&mut self, k: usize) -> Result<usize, AnnError> {
        if k == 0 {
            self.landmarks = None;
            return Ok(0);
        }
        self.ensure_bi();
        let bi = self.bi.as_ref().expect("bi graph initialized above");
        let lm = bpath_simd::Landmarks::build(&mut self.ws, bi, k).map_err(Hnsw::map_bpath_err)?;
        let count = lm.num_landmarks();
        self.landmarks = Some(lm);
        Ok(count)
    }

    /// Goal-directed bidirectional point-to-point shortest semantic path.
    ///
    /// Automatically dispatches to [`bpath_simd::shortest_path_bidirectional_alt`]
    /// when landmarks have been built via [`Self::build_landmarks`], and
    /// [`bpath_simd::shortest_path_bidirectional`] otherwise.
    pub fn path_bidirectional(
        &mut self,
        from: VectorId,
        to: VectorId,
    ) -> Result<Option<(f64, Vec<VectorId>)>, AnnError> {
        let start = self.resolve_live_seed(from)?;
        let goal = self.resolve_live_seed(to)?;
        if from == to {
            return Ok(Some((0.0, alloc::vec![from])));
        }
        self.ensure_bi();
        let bi = self.bi.as_ref().expect("bi graph initialized above");
        let res = match self.landmarks.as_ref().filter(|lm| lm.num_landmarks() > 0) {
            Some(lm) => {
                bpath_simd::shortest_path_bidirectional_alt(&mut self.ws, bi, lm, start, goal)
            }
            None => bpath_simd::shortest_path_bidirectional(&mut self.ws, bi, start, goal),
        }
        .map_err(Hnsw::map_bpath_err)?;
        let Some((cost, nodes)) = res else {
            return Ok(None);
        };
        let ids = nodes
            .into_iter()
            .map(|idx| self.node_ids[idx as usize])
            .collect();
        Ok(Some((cost, ids)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    /// A deterministic xorshift: the tests must not depend on an entropy
    /// source.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        /// A value in `[-1, 1)`.
        fn next_f32(&mut self) -> f32 {
            let v = self.next_u64() >> 40; // 24 bits
            (v as f32 / 8_388_608.0) - 1.0
        }
    }

    /// A corpus of `count` random vectors of `dim` components.
    fn corpus(count: usize, dim: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut rng = Rng(seed);
        (0..count)
            .map(|_| (0..dim).map(|_| rng.next_f32()).collect())
            .collect()
    }

    /// A configuration for the tests: the design's defaults, with the
    /// dimension the tests can afford.
    fn config(dim: u16) -> AnnConfig {
        AnnConfig {
            dim,
            metric: VectorMetric::Cosine,
            quant: rgy_core::traits::QuantKind::I8,
            m: 16,
            m0: 32,
            ef_construction: 200,
            ef_search: 64,
            ..AnnConfig::default()
        }
    }

    /// The brute-force neighbours of a query, by the exact dot product.
    fn brute_force(vectors: &[Vec<f32>], query: &[f32], k: usize) -> Vec<u64> {
        let mut scored: Vec<(f32, u64)> = vectors
            .iter()
            .enumerate()
            .map(|(index, v)| (scalar::dot_f32(query, v), index as u64))
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        scored.into_iter().take(k).map(|(_, index)| index).collect()
    }

    #[test]
    fn the_exact_neighbour_is_in_the_top_ten_for_ninety_five_percent_of_the_queries() {
        // 1000 random vectors of 64 dimensions; 50 of them are used as
        // queries. The measured recall on this host is 50 of 50 at
        // ef_search = 64 — recall@1 = 1.00 and recall@10 = 1.00 — against
        // the 0.95 the test requires.
        let dim = 64usize;
        let count = 1000usize;
        let queries = 50usize;
        let vectors = corpus(count, dim, 0x1234_5678_9abc_def0);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        assert_eq!(index.live_len(), count as u64);

        let mut hits = 0usize;
        let mut hits_at_one = 0usize;
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        for query in vectors.iter().take(queries) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            let exact = query_id_of(query, &vectors);
            if out[..found].iter().any(|hit| hit.id == exact) {
                hits += 1;
            }
            if found > 0 && out[0].id == exact {
                hits_at_one += 1;
            }
        }
        assert!(hits * 100 >= queries * 95, "recall@10 was {hits}/{queries}");
        assert!(
            hits_at_one * 100 >= queries * 95,
            "recall@1 was {hits_at_one}/{queries}"
        );
    }

    /// The id of the vector that equals `query`.
    fn query_id_of(query: &[f32], vectors: &[Vec<f32>]) -> u64 {
        vectors
            .iter()
            .position(|v| v == query)
            .expect("the query is one of the vectors") as u64
    }

    #[test]
    fn the_order_is_the_order_of_the_exact_dot_product() {
        let dim = 32usize;
        let vectors = corpus(200, dim, 0x0bad_c0de_1234_5678);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        let mut exact_agreement = 0usize;
        let mut compared = 0usize;
        for query in vectors.iter().take(20) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            let exact = brute_force(&vectors, query, 10);
            compared += found.min(exact.len());
            for slot in 0..found.min(exact.len()) {
                if out[slot].id == exact[slot] {
                    exact_agreement += 1;
                }
            }
        }
        assert!(
            exact_agreement * 100 >= compared * 80,
            "only {exact_agreement} of {compared} slots matched the exact order"
        );
    }

    #[test]
    fn a_deleted_vector_is_a_tombstone_and_never_a_result() {
        let dim = 32usize;
        let count = 500usize;
        let vectors = corpus(count, dim, 0xfeed_face_cafe_0001);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        // Tombstone twenty percent of the corpus.
        let deleted: Vec<u64> = (0..count)
            .filter(|id| id % 5 == 0)
            .map(|id| id as u64)
            .collect();
        for &id in &deleted {
            assert!(index.delete(id).unwrap());
        }
        assert_eq!(index.live_len(), (count - deleted.len()) as u64);
        // Deleting twice reports that nothing was deleted.
        assert!(!index.delete(deleted[0]).unwrap());

        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        for query in vectors.iter().take(50) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            for hit in &out[..found] {
                assert!(!deleted.contains(&hit.id), "a deleted vector came back");
            }
        }

        // The live vectors are still findable.
        let mut found_live = 0usize;
        for (id, vector) in vectors.iter().enumerate() {
            if id % 5 == 0 {
                continue;
            }
            let found = index.search_hits(vector, 10, &mut out).unwrap();
            if out[..found].iter().any(|hit| hit.id == id as u64) {
                found_live += 1;
            }
        }
        assert!(
            found_live * 100 >= (count - deleted.len()) * 90,
            "only {found_live} of {} live vectors were found",
            count - deleted.len()
        );

        // The compaction reclaims the dead nodes and keeps the graph.
        let removed = index.compact(&|id| !deleted.contains(&id)).unwrap();
        assert_eq!(removed, deleted.len() as u64);
        assert_eq!(index.node_count(), count - deleted.len());
        assert_eq!(index.live_len(), (count - deleted.len()) as u64);

        let mut found_after = 0usize;
        for (id, vector) in vectors.iter().enumerate() {
            if id % 5 == 0 {
                continue;
            }
            let found = index.search_hits(vector, 10, &mut out).unwrap();
            if out[..found].iter().any(|hit| hit.id == id as u64) {
                found_after += 1;
            }
        }
        assert!(
            found_after * 100 >= (count - deleted.len()) * 90,
            "only {found_after} of {} live vectors were found after the compaction",
            count - deleted.len()
        );
    }

    /// The model's vectors are L2-NORMALISED, so their quantised codes are
    /// SMALL: a 384-dimension unit vector's components are about 0.05, and
    /// the code is the component times 127. The graph must still connect.
    ///
    /// This is the shape the CLI's index has: the local embedder
    /// normalises, the codes come out small, and the similarity between
    /// two documents is a small number with a small spread. The
    /// neighbour-selection heuristic compares those similarities, so a
    /// small spread is exactly where it can prune everything -- and a
    /// graph with no edges answers every query with its entry point.
    #[test]
    fn a_graph_of_normalised_vectors_still_has_edges() {
        let dim = 384usize;
        let count = 512usize;
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for id in 0..count {
            let vector: Vec<f32> = (0..dim)
                .map(|i| ((id * 31 + i * 17) % 211) as f32 / 211.0 - 0.5)
                .collect();
            let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
            let vector: Vec<f32> = vector.iter().map(|v| v / norm).collect();
            index.insert(id as u64, &vector).unwrap();
        }
        let edges: usize = (0..count)
            .map(|node| {
                index
                    .neighbours_at(node as u32, 0)
                    .iter()
                    .filter(|&&x| x != EMPTY)
                    .count()
            })
            .sum();
        assert!(edges > 0, "the graph has no edges at all");
    }

    #[test]
    fn the_same_input_gives_the_same_bytes() {
        let dim = 24usize;
        let vectors = corpus(120, dim, 0x0f0f_0f0f_1234_5678);
        let build = || {
            let mut index = Hnsw::new(config(dim as u16)).unwrap();
            for (id, vector) in vectors.iter().enumerate() {
                index.insert(id as u64, vector).unwrap();
            }
            index.to_bytes()
        };
        assert_eq!(build(), build());
    }

    /// The round trip keeps the index, and the answers.
    ///
    /// The search results are the thing that matters: an index that reads
    /// back with the right node count but different neighbours would look
    /// fine and answer differently.
    #[test]
    fn the_round_trip_keeps_the_index_and_its_answers() {
        let dim = 24usize;
        let vectors = corpus(120, dim, 0x0f0f_0f0f_1234_5678);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }

        let mut before = [AnnHit::default(); 10];
        let n = index.search_hits(&vectors[7], 10, &mut before).unwrap();
        let before: Vec<AnnHit> = before[..n].to_vec();

        let read = Hnsw::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(read.node_count(), index.node_count());
        assert_eq!(read.live_len(), index.live_len());
        assert_eq!(read.ann_config(), index.ann_config());
        // The image must be the SAME image: if it is not, the difference
        // is in the data, and there is no need to look at the search.
        assert_eq!(
            read.to_bytes(),
            index.to_bytes(),
            "the round trip changed the image"
        );

        let mut after = [AnnHit::default(); 10];
        let n = read.search_hits(&vectors[7], 10, &mut after).unwrap();
        assert_eq!(&after[..n], &before[..], "the answers must be the same");
    }

    /// A deleted vector stays deleted across the round trip.
    #[test]
    fn a_tombstone_survives_the_round_trip() {
        let dim = 16usize;
        let vectors = corpus(40, dim, 0x1234_5678_9abc_def0);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        assert!(index.delete(3).unwrap());

        let read = Hnsw::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(read.live_len(), index.live_len());
        let mut hits = [AnnHit::default(); 40];
        let n = read.search_hits(&vectors[3], 40, &mut hits).unwrap();
        for hit in &hits[..n] {
            assert_ne!(hit.id, 3, "a deleted vector came back");
        }
    }

    /// An index that is not an index is refused, not misread.
    #[test]
    fn bytes_that_are_not_an_index_are_refused() {
        // Too short to hold a header.
        assert!(Hnsw::from_bytes(&[0u8; 10]).is_err());
        // Long enough, but not the magic.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"NOTANHSW");
        assert!(Hnsw::from_bytes(&bytes).is_err());
        // The magic, but another version.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(Hnsw::from_bytes(&bytes).is_err());
        // The IVF-PQ index's magic is not this one's.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"RGYIVFP0");
        assert!(Hnsw::from_bytes(&bytes).is_err());
    }

    /// A truncated image is refused, not misread.
    #[test]
    fn a_truncated_image_is_refused() {
        let dim = 8usize;
        let vectors = corpus(20, dim, 7);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let bytes = index.to_bytes();
        for cut in [bytes.len() / 2, bytes.len() - 1, 96] {
            assert!(
                Hnsw::from_bytes(&bytes[..cut]).is_err(),
                "a cut at {cut} was accepted"
            );
        }
    }

    /// A length that claims more than there is, is refused.
    #[test]
    fn an_image_that_claims_too_much_is_refused() {
        let dim = 8usize;
        let vectors = corpus(10, dim, 9);
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let mut bytes = index.to_bytes();
        // The levels' length, at offset 44, is made enormous.
        bytes[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Hnsw::from_bytes(&bytes).is_err());
    }

    #[test]
    fn the_index_refuses_what_it_cannot_honour() {
        let dim = 8usize;
        let mut index = Hnsw::new(config(dim as u16)).unwrap();
        let vector = vec![0.5f32; dim];
        index.insert(7, &vector).unwrap();
        assert_eq!(index.insert(7, &vector), Err(AnnError::DuplicateId));
        assert_eq!(
            index.insert(8, &vec![0.5f32; dim + 1]),
            Err(AnnError::DimensionMismatch {
                expected: dim as u16,
                found: dim + 1
            })
        );
        assert_eq!(index.delete(999), Err(AnnError::UnknownId));
        assert!(
            Hnsw::new(AnnConfig {
                dim: 0,
                ..AnnConfig::default()
            })
            .is_err()
        );
    }

    #[test]
    fn an_empty_index_answers_nothing() {
        let dim = 8usize;
        let index = Hnsw::new(config(dim as u16)).unwrap();
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 4];
        assert_eq!(
            index.search_hits(&vec![0.5f32; dim], 4, &mut out).unwrap(),
            0
        );
        assert_eq!(index.live_len(), 0);
    }

    /// The capability word of the fast kernel, MEASURED.
    ///
    /// `SimdCaps::NONE` is what the comparison needs a host NOT to have:
    /// the test below only runs when the vector kernel is something other
    /// than the scalar one, and asking a host for a kernel it does not have
    /// is a SIGILL rather than a test failure.
    #[cfg(target_arch = "x86_64")]
    fn vector_caps() -> SimdCaps {
        // One place asks the CPU: `SimdCaps::detect`, which is also what the
        // product calls.
        SimdCaps::detect()
    }

    /// The capability word of the fast kernel, MEASURED.
    #[cfg(target_arch = "aarch64")]
    fn vector_caps() -> SimdCaps {
        SimdCaps::detect()
    }

    /// The capability word of the fast kernel, MEASURED.
    ///
    /// NEON is mandatory on aarch64, so the empty word still selects a
    /// vector kernel there; on every other target it selects the scalar
    /// one and the test stands down.
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    fn vector_caps() -> SimdCaps {
        SimdCaps::NONE
    }

    /// The kernel cannot change the graph or the answer.
    ///
    /// The index is built twice — once with the scalar oracle and once with
    /// the vector kernel — and the two images must be the same BYTES, not
    /// merely the same hits: the graph is a product of the same dots, so a
    /// kernel that reordered a neighbour would show here even if the answer
    /// to a particular query did not. The hits are compared as well, on
    /// both a built index and one read back from its image, because that is
    /// how the binary gets an index.
    ///
    /// The scalar side is asked for by name. The empty capability word is
    /// the scalar kernel on x86-64 and the NEON kernel on aarch64, so an
    /// index built with `SimdCaps::NONE` is the vector kernel's own twin
    /// there, not its oracle: that is what `set_scalar_kernel` is for.
    #[test]
    fn the_kernel_does_not_change_the_graph_or_the_answer() {
        let caps = vector_caps();
        if core::ptr::eq(
            select_dot_raw(caps) as *const (),
            scalar::dot_i8 as *const (),
        ) {
            std::println!("no vector kernel on this host: nothing to compare");
            return;
        }
        let dim = 64usize;
        let vectors = corpus(400, dim, 0x5eed_0001_0002_0003);

        let build = |caps: SimdCaps, scalar_kernel: bool| {
            let mut index = Hnsw::with_caps(config(dim as u16), caps).unwrap();
            if scalar_kernel {
                index.set_scalar_kernel();
            }
            for (id, vector) in vectors.iter().enumerate() {
                index.insert(id as u64, vector).unwrap();
            }
            index
        };
        let scalar_index = build(SimdCaps::NONE, true);
        let vector_index = build(caps, false);
        assert_eq!(
            scalar_index.to_bytes(),
            vector_index.to_bytes(),
            "the two kernels built two different graphs"
        );

        // The image a reader gets is the same whichever kernel wrote it,
        // and the reader has to be told about the kernel separately.
        let bytes = scalar_index.to_bytes();
        let mut loaded_scalar = Hnsw::from_bytes(&bytes).unwrap();
        loaded_scalar.set_scalar_kernel();
        let mut loaded_vector = Hnsw::from_bytes(&bytes).unwrap();
        loaded_vector.set_caps(caps);

        let mut left = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        let mut right = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        for query in vectors.iter().take(40) {
            for (a, b) in [
                (&scalar_index, &vector_index),
                (&loaded_scalar, &loaded_vector),
            ] {
                let n = a.search_hits(query, 10, &mut left).unwrap();
                let m = b.search_hits(query, 10, &mut right).unwrap();
                assert_eq!(n, m, "the two kernels answered a different number of hits");
                assert_eq!(
                    &left[..n],
                    &right[..m],
                    "the two kernels answered with different hits"
                );
            }
        }
    }

    #[test]
    fn compact_with_all_level0_survivors_keeps_valid_entry_point() {
        let mut cfg = config(8);
        cfg.m = 16;
        cfg.m0 = 32;
        let mut index = Hnsw::new(cfg).unwrap();
        let vectors = corpus(6, 8, 0x1122_3344_5566_7788);
        for (id, v) in vectors.iter().enumerate() {
            index.insert(id as u64, v).unwrap();
        }
        // Delete every node above level 0 (and at least one node so compact runs).
        let to_delete: Vec<VectorId> = index
            .levels
            .iter()
            .enumerate()
            .filter(|(_, lvl)| **lvl > 0)
            .map(|(i, _)| index.node_ids[i])
            .collect();
        let deleted_any = !to_delete.is_empty();
        for id in to_delete {
            index.delete(id).unwrap();
        }
        if !deleted_any {
            index.delete(0).unwrap();
        }
        let removed = index.compact(&|_| true).unwrap();
        assert!(removed >= 1);
        assert!(index.node_count() > 0);
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 4];
        let found = index.search_hits(&vectors[1], 4, &mut out).unwrap();
        assert!(
            found > 0,
            "compacted level-0 index must still answer queries"
        );
    }

    #[test]
    fn bpath_semantic_neighborhood_voronoi_and_path_queries_work() {
        // Two well-separated cosine clusters in 8D so HNSW level-0 connects each cluster
        // locally while also bridging or testing edge cases cleanly.
        let mut cfg = config(8);
        cfg.m = 8;
        cfg.m0 = 16;
        let mut index = Hnsw::new(cfg).unwrap();
        let cluster_a = [
            (10u64, vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (11u64, vec![0.96, 0.28, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (12u64, vec![0.90, 0.43, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        ];
        let cluster_b = [
            (20u64, vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
            (21u64, vec![0.0, 0.0, 0.0, 0.0, 0.96, 0.28, 0.0, 0.0]),
            (22u64, vec![0.0, 0.0, 0.0, 0.0, 0.90, 0.43, 0.0, 0.0]),
        ];
        for (id, v) in cluster_a.iter().chain(cluster_b.iter()) {
            index.insert(*id, v).unwrap();
        }

        // Validation guards.
        assert_eq!(index.semantic_neighborhood(&[], 1.0, 10), Ok(Vec::new()));
        assert!(index.semantic_neighborhood(&[10], -0.1, 10).is_err());
        assert!(index.semantic_neighborhood(&[10], f64::NAN, 10).is_err());
        assert_eq!(
            index.semantic_neighborhood(&[999], 1.0, 10),
            Err(AnnError::UnknownId)
        );

        // Neighborhood from duplicate seeds deduplicates cleanly and honors limit.
        let hood = index.semantic_neighborhood(&[10, 10], 0.25, 3).unwrap();
        assert!(hood.iter().any(|&(id, d)| id == 10 && d == 0.0));
        assert!(hood.len() <= 3);
        assert!(
            hood.iter()
                .all(|&(id, d)| (10..=12).contains(&id) && d <= 0.25)
        );

        // Voronoi partitions both clusters cleanly around their centroids.
        let vor = index.semantic_voronoi(&[10, 20], f64::INFINITY).unwrap();
        assert_eq!(vor.len(), 6);
        for &(id, owner, _) in &vor {
            if (10..=12).contains(&id) {
                assert_eq!(owner, 10);
            } else {
                assert_eq!(owner, 20);
            }
        }

        // Shortest semantic path inside a cluster & trivial self-path.
        assert_eq!(index.semantic_path(10, 10), Ok(Some((0.0, vec![10]))));
        let path = index
            .semantic_path(10, 12)
            .unwrap()
            .expect("reachable inside cluster_a");
        assert_eq!(path.1.first().copied(), Some(10));
        assert_eq!(path.1.last().copied(), Some(12));
        assert!(path.0 >= 0.0);

        // Tombstones are excluded from the projected graph and refused as seeds/targets.
        assert!(index.delete(11).unwrap());
        assert_eq!(index.semantic_path(11, 10), Err(AnnError::UnknownId));
        assert_eq!(index.semantic_voronoi(&[11], 1.0), Err(AnnError::UnknownId));
        let live_hood = index
            .semantic_neighborhood(&[10], f64::INFINITY, 10)
            .unwrap();
        assert!(live_hood.iter().all(|&(id, _)| id != 11));
    }

    #[test]
    fn bpath_semantic_graph_compact_bidirectional_alt_and_growth_refresh() {
        assert!(SemanticGraph::detected_kernel().is_supported());

        let mut cfg = config(8);
        cfg.m = 8;
        cfg.m0 = 16;
        let mut index = Hnsw::new(cfg).unwrap();
        let initial = [
            (10u64, vec![1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (11u64, vec![0.96, 0.28, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (12u64, vec![0.90, 0.43, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (20u64, vec![0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
            (21u64, vec![0.0, 0.0, 0.0, 0.0, 0.96, 0.28, 0.0, 0.0]),
            (22u64, vec![0.0, 0.0, 0.0, 0.0, 0.90, 0.43, 0.0, 0.0]),
        ];
        for (id, v) in &initial {
            index.insert(*id, v).unwrap();
        }

        // Direct projection helpers expose matching topology.
        let compact = index.to_bpath_compact_graph();
        let bi = index.to_bpath_bi_graph();
        assert_eq!(compact.num_nodes(), bi.num_nodes());
        assert_eq!(compact.num_arcs(), bi.num_arcs());

        // Reusable SemanticGraph: compact neighborhood, Voronoi, and P2P.
        let mut sg = index.semantic_graph();
        assert_eq!(sg.node_count(), 6);
        assert_eq!(sg.arc_count(), compact.num_arcs());
        assert!(sg.memory_bytes() > 0);
        assert_eq!(sg.landmarks_count(), 0);

        let hood = sg.neighborhood(&[10, 10], 0.25, 3).unwrap();
        assert!(hood.iter().any(|&(id, d)| id == 10 && d == 0.0));
        assert!(
            hood.iter()
                .all(|&(id, d)| (10..=12).contains(&id) && d <= 0.25)
        );

        let vor = sg.voronoi(&[10, 20], f32::INFINITY).unwrap();
        assert_eq!(vor.len(), 6);
        for &(id, owner, _) in &vor {
            assert_eq!(owner, if (10..=12).contains(&id) { 10 } else { 20 });
        }

        let (c_cost, c_path) = sg.path(10, 12).unwrap().expect("compact path");
        let (bi_cost, bi_path) = sg
            .path_bidirectional(10, 12)
            .unwrap()
            .expect("bidirectional path");
        assert_eq!(c_path.first().copied(), Some(10));
        assert_eq!(c_path.last().copied(), Some(12));
        assert_eq!(bi_path.first().copied(), Some(10));
        assert_eq!(bi_path.last().copied(), Some(12));
        assert!((f64::from(c_cost) - bi_cost).abs() < 1e-5);

        // Build ALT landmarks and verify bidirectional ALT matches exact cost.
        let lm_count = sg.build_landmarks(4).unwrap();
        assert!(lm_count > 0 && lm_count <= 4);
        assert_eq!(sg.landmarks_count(), lm_count);
        let (alt_cost, alt_path) = sg
            .path_bidirectional(10, 12)
            .unwrap()
            .expect("ALT bidirectional path");
        assert_eq!(alt_path.first().copied(), Some(10));
        assert_eq!(alt_path.last().copied(), Some(12));
        assert!((alt_cost - bi_cost).abs() < 1e-9);

        // Regression test for bpath-simd 0.2.1 stamp-growth fix: grow HNSW well past
        // the initial workspace size and refresh SemanticGraph while reusing cws/ws.
        let extra = corpus(48, 8, 0xCAFE_BABE_1234_5678);
        for (offset, v) in extra.iter().enumerate() {
            index.insert(100 + offset as u64, v).unwrap();
        }
        sg.refresh(&index);
        assert_eq!(sg.node_count(), 54);
        assert_eq!(sg.landmarks_count(), 0);

        let grown_hood = sg.neighborhood(&[10], f32::INFINITY, 0).unwrap();
        let ref_hood = index
            .semantic_neighborhood(&[10], f64::INFINITY, 0)
            .unwrap();
        assert_eq!(grown_hood.len(), ref_hood.len());
        for (&(gid, gd), &(rid, rd)) in grown_hood.iter().zip(ref_hood.iter()) {
            assert_eq!(gid, rid);
            assert!((f64::from(gd) - rd).abs() < 1e-4);
        }

        let grown_vor = sg.voronoi(&[10, 100], f32::INFINITY).unwrap();
        let ref_vor = index.semantic_voronoi(&[10, 100], f64::INFINITY).unwrap();
        assert_eq!(grown_vor.len(), ref_vor.len());

        let (g_bi_cost, _) = sg
            .path_bidirectional(10, 140)
            .unwrap()
            .expect("grown bidirectional path");
        let (ref_cost, _) = index.semantic_path(10, 140).unwrap().expect("ref path");
        assert!((g_bi_cost - ref_cost).abs() < 1e-4);

        assert!(sg.build_landmarks(8).unwrap() > 0);
        let (g_alt_cost, _) = sg
            .path_bidirectional(10, 140)
            .unwrap()
            .expect("grown ALT path");
        assert!((g_alt_cost - g_bi_cost).abs() < 1e-9);
        assert_eq!(sg.build_landmarks(0).unwrap(), 0);
        assert_eq!(sg.landmarks_count(), 0);
    }

    #[test]
    fn pack_cand_and_4ary_heap_preserve_exact_tie_break_order() {
        let mut min_h = Heap::min();
        let mut max_h = Heap::max();
        for &(score, node) in &[(-10, 5), (-10, 2), (0, 9), (42, 1), (42, 7), (i32::MIN, 0)] {
            min_h.push((score, node));
            max_h.push((score, node));
        }
        let mut min_out = Vec::new();
        while let Some(x) = min_h.pop() {
            min_out.push(x);
        }
        assert_eq!(
            min_out,
            vec![(i32::MIN, 0), (-10, 2), (-10, 5), (0, 9), (42, 1), (42, 7)]
        );
        let mut max_out = Vec::new();
        while let Some(x) = max_h.pop() {
            max_out.push(x);
        }
        assert_eq!(
            max_out,
            vec![(42, 7), (42, 1), (0, 9), (-10, 5), (-10, 2), (i32::MIN, 0)]
        );
    }
}
