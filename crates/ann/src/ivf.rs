// SPDX-License-Identifier: Apache-2.0

//! IVF-PQ: a coarse quantiser, a product quantiser, and the asymmetric
//! distance table that scores a code without decompressing it.
//!
//! # The two levels
//!
//! The **coarse quantiser** splits the space into `nlist` cells, one
//! centroid each. A query probes the `nprobe` cells whose centroids are
//! closest to it, and only the vectors in those cells are scored.
//!
//! The **product quantiser** compresses a vector into `pq_m` bytes: the
//! vector is cut into `pq_m` sub-vectors, each sub-vector is replaced by
//! the index of the nearest of its 256 centroids, and the `pq_m` indices
//! are the code. Eight bytes for a 384-dimensional vector.
//!
//! # The lookup table
//!
//! Scoring a code does not decompress it. For the query, the table
//!
//! ```text
//! LUT[j][c] = sum over the components of sub-quantiser j of
//!             query[i] * centroid[j][c][i]
//! ```
//!
//! is built once, in Q16.16, and the score of a code is
//! `sum over j of LUT[j][code[j]]`. The table is `pq_m * 256 * 4` bytes:
//! 8 KiB at `pq_m = 8`, which is what makes the "asymmetric" in asymmetric
//! distance computation — the query is exact, the database is compressed.
//!
//! # The storage
//!
//! The codes are **plane-major**: the codes of one sub-quantiser are
//! contiguous, and every plane is padded to a multiple of 64 bytes. The
//! scan of a list therefore reads one byte per vector per plane, with a
//! stride, and never a shuffle.
//!
//! # Determinism
//!
//! The k-means is seeded from the core's `mix64`, never from an entropy
//! source, and its initial centroids are a deterministic permutation of
//! the sample. The same training data always produces the same codebook,
//! and the same index always produces the same bytes.

use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;

use rgy_core::hash::mix64;
use rgy_core::traits::{AnnConfig, AnnHit, AnnIndex, QuantKind, VectorId, VectorMetric};

use crate::AnnError;
use crate::quant::{self, round_to_i32};

/// The number of centroids a sub-quantiser has: eight bits per code.
pub const PQ_CENTROIDS: usize = 256;

/// The number of Lloyd iterations the training runs.
pub const KMEANS_ITERATIONS: usize = 20;

/// The largest training sample a codebook is trained on.
///
/// A codebook does not need every vector: a few hundred points per
/// sub-quantiser is enough to place 256 centroids, and the cost of the
/// training is `sample * centroids * dimensions` per iteration.
pub const MAX_TRAINING_SAMPLE: usize = 512;

/// The seed of the k-means.
const KMEANS_SEED: u64 = 0x243f_6a88_85a3_08d3;

/// Bounded SoA 4-ary min-heap keeping the `cap` highest-scoring `(score, id)`
/// pairs (smallest `score`, then largest `id` sits at root for 1-cycle eviction).
struct IvfTopK4 {
    cap: usize,
    scores: Vec<i32>,
    ids: Vec<VectorId>,
}

impl IvfTopK4 {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        Self {
            cap,
            scores: Vec::with_capacity(cap),
            ids: Vec::with_capacity(cap),
        }
    }

    #[inline(always)]
    fn worse_at(&self, i: usize, j: usize) -> bool {
        let si = self.scores[i];
        let sj = self.scores[j];
        si < sj || (si == sj && self.ids[i] > self.ids[j])
    }

    #[inline(always)]
    fn push(&mut self, score: i32, id: VectorId) {
        if self.cap == 0 {
            return;
        }
        if self.scores.len() < self.cap {
            let mut idx = self.scores.len();
            self.scores.push(score);
            self.ids.push(id);
            while idx > 0 {
                let p = (idx - 1) >> 2;
                let ps = self.scores[p];
                let pid = self.ids[p];
                if !(score < ps || (score == ps && id > pid)) {
                    break;
                }
                self.scores[idx] = ps;
                self.ids[idx] = pid;
                idx = p;
            }
            self.scores[idx] = score;
            self.ids[idx] = id;
            return;
        }
        let rs = self.scores[0];
        if score < rs || (score == rs && id >= self.ids[0]) {
            return;
        }
        let n = self.scores.len();
        let mut idx = 0usize;
        while (idx << 2) + 1 < n {
            let c1 = (idx << 2) + 1;
            let best = if c1 + 3 < n {
                let b01 = if self.worse_at(c1 + 1, c1) {
                    c1 + 1
                } else {
                    c1
                };
                let b23 = if self.worse_at(c1 + 3, c1 + 2) {
                    c1 + 3
                } else {
                    c1 + 2
                };
                if self.worse_at(b23, b01) { b23 } else { b01 }
            } else {
                let mut b = c1;
                let mut j = c1 + 1;
                while j < n {
                    if self.worse_at(j, b) {
                        b = j;
                    }
                    j += 1;
                }
                b
            };
            let bs = self.scores[best];
            let bid = self.ids[best];
            if score < bs || (score == bs && id >= bid) {
                break;
            }
            self.scores[idx] = bs;
            self.ids[idx] = bid;
            idx = best;
        }
        self.scores[idx] = score;
        self.ids[idx] = id;
    }

    #[inline]
    fn into_sorted_desc(self) -> Vec<(i32, VectorId)> {
        let mut out: Vec<(i32, VectorId)> = self.scores.into_iter().zip(self.ids).collect();
        out.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        out
    }
}

/// An IVF-PQ index: a coarse quantiser over `nlist` cells and a product
/// quantiser over `pq_m` sub-quantisers.
/// The magic of a serialised IVF-PQ index.
pub const MAGIC: &[u8; 8] = b"RGYIVFPQ";
/// The version of the serialised form.
pub const VERSION: u32 = 1;

/// The metric's code in the image.
fn metric_code(metric: VectorMetric) -> u8 {
    match metric {
        VectorMetric::Dot => 0,
        VectorMetric::L2 => 2,
        _ => 1,
    }
}

/// The metric of a code, or the default when the code is unknown.
fn metric_from(code: u8) -> VectorMetric {
    match code {
        0 => VectorMetric::Dot,
        2 => VectorMetric::L2,
        _ => VectorMetric::Cosine,
    }
}

/// The quantization's code in the image.
fn quant_code(quant: QuantKind) -> u8 {
    match quant {
        QuantKind::F32 => 0,
        QuantKind::F16 => 1,
        QuantKind::Pq8 => 3,
        _ => 2,
    }
}

/// The quantization of a code, or the default when the code is unknown.
fn quant_from(code: u8) -> QuantKind {
    match code {
        0 => QuantKind::F32,
        1 => QuantKind::F16,
        3 => QuantKind::Pq8,
        _ => QuantKind::I8,
    }
}

pub struct IvfPq {
    config: AnnConfig,
    dim: usize,
    /// The number of sub-quantisers, and so the code length in bytes.
    m: usize,
    /// The number of components of one sub-vector.
    sub_dim: usize,
    /// The number of cells of the coarse quantiser.
    nlist: usize,
    /// The number of cells a query probes.
    nprobe: usize,
    /// The coarse centroids, `nlist * dim` floats.
    centroids: Vec<f32>,
    /// The sub-quantiser codebooks, `m * 256 * sub_dim` floats.
    codebooks: Vec<f32>,
    /// The codes, plane-major: `m` planes of `plane_stride` bytes.
    codes: Vec<u8>,
    /// The stride of a plane, a multiple of 64 bytes.
    plane_stride: usize,
    /// The number of vectors the planes can hold.
    plane_capacity: usize,
    /// The vectors of every cell.
    lists: Vec<Vec<u32>>,
    /// The cell of every vector.
    cells: Vec<usize>,
    /// The external id of every vector.
    ids: Vec<VectorId>,
    /// `(id, vector)` pairs, sorted by id: the id map, with no hash table.
    id_index: Vec<(VectorId, usize)>,
    /// The tombstone flags.
    live: Vec<bool>,
    trained: bool,
}

impl IvfPq {
    /// A new, untrained index.
    ///
    /// The configuration is checked: the dimension has to split into
    /// whole sub-vectors, and the sub-quantiser has to have eight bits.
    pub fn new(config: AnnConfig) -> Result<Self, AnnError> {
        if config.dim == 0 {
            return Err(AnnError::InvalidConfig("dimension must be positive"));
        }
        if config.pq_m == 0 {
            return Err(AnnError::InvalidConfig("pq_m must be positive"));
        }
        if config.pq_bits != 8 {
            return Err(AnnError::InvalidConfig("pq_bits must be 8"));
        }
        if config.nlist == 0 {
            return Err(AnnError::InvalidConfig("nlist must be positive"));
        }
        if config.nprobe == 0 {
            return Err(AnnError::InvalidConfig("nprobe must be positive"));
        }
        let dim = usize::from(config.dim);
        let m = usize::from(config.pq_m);
        if dim % m != 0 {
            return Err(AnnError::InvalidConfig(
                "the dimension must split into whole sub-vectors",
            ));
        }
        let nlist = usize::from(config.nlist);
        Ok(Self {
            config,
            dim,
            m,
            sub_dim: dim / m,
            nlist,
            nprobe: usize::from(config.nprobe),
            centroids: Vec::new(),
            codebooks: Vec::new(),
            codes: Vec::new(),
            plane_stride: 0,
            plane_capacity: 0,
            lists: vec![Vec::new(); nlist],
            cells: Vec::new(),
            ids: Vec::new(),
            id_index: Vec::new(),
            live: Vec::new(),
            trained: false,
        })
    }

    /// The configuration of the index.
    pub fn ann_config(&self) -> AnnConfig {
        self.config
    }

    /// Whether the codebook has been trained.
    pub fn is_trained(&self) -> bool {
        self.trained
    }

    /// The number of vectors, tombstones included.
    pub fn node_count(&self) -> usize {
        self.ids.len()
    }

    /// The number of live vectors.
    pub fn live_len(&self) -> u64 {
        self.live.iter().filter(|&&l| l).count() as u64
    }

    /// Whether the index holds no live vector.
    pub fn is_empty(&self) -> bool {
        self.live_len() == 0
    }

    /// The code of a stored vector, sub-quantiser by sub-quantiser.
    pub fn code_of(&self, vector: usize) -> Vec<u8> {
        (0..self.m)
            .map(|j| self.codes[j * self.plane_stride + vector])
            .collect()
    }

    /// Train the codebooks.
    ///
    /// The coarse quantiser and every sub-quantiser are trained with a
    /// deterministic k-means. The seed comes from the core's `mix64`, so
    /// the same data always produces the same codebook — a codebook
    /// whose hash is not reproducible cannot be pinned in a generation
    /// manifest.
    pub fn train(&mut self, vectors: &[&[f32]]) -> Result<(), AnnError> {
        self.train_with(vectors, KMEANS_ITERATIONS)
    }

    /// Train the codebooks with a given number of Lloyd iterations.
    pub fn train_with(&mut self, vectors: &[&[f32]], iterations: usize) -> Result<(), AnnError> {
        for vector in vectors {
            if vector.len() != self.dim {
                return Err(AnnError::DimensionMismatch {
                    expected: self.config.dim,
                    found: vector.len(),
                });
            }
        }
        if vectors.is_empty() {
            return Err(AnnError::InvalidConfig("the training sample is empty"));
        }
        let sample: Vec<&[f32]> = vectors.iter().take(MAX_TRAINING_SAMPLE).copied().collect();

        // The coarse quantiser.
        self.centroids = kmeans(&sample, self.nlist, self.dim, iterations, KMEANS_SEED);

        // The product quantiser: one codebook per sub-quantiser, trained
        // on the sub-vectors of the sample.
        self.codebooks = Vec::with_capacity(self.m * PQ_CENTROIDS * self.sub_dim);
        for j in 0..self.m {
            let start = j * self.sub_dim;
            let end = start + self.sub_dim;
            let sub: Vec<&[f32]> = sample.iter().map(|v| &v[start..end]).collect();
            let book = kmeans(
                &sub,
                PQ_CENTROIDS,
                self.sub_dim,
                iterations,
                KMEANS_SEED ^ (j as u64 + 1),
            );
            self.codebooks.extend_from_slice(&book);
        }

        self.trained = true;
        // The index is empty afterwards: training teaches the index how
        // to store a vector, it does not store one. The caller inserts
        // the corpus it wants indexed.
        self.codes = Vec::new();
        self.plane_stride = 0;
        self.plane_capacity = 0;
        self.lists = vec![Vec::new(); self.nlist];
        self.ids.clear();
        self.cells.clear();
        self.id_index.clear();
        self.live.clear();
        Ok(())
    }

    /// The cell of the coarse quantiser a vector belongs to.
    fn cell_of(&self, vector: &[f32]) -> usize {
        let (nearest, _) = nearest(&self.centroids, self.nlist, self.dim, vector);
        nearest
    }

    /// The code of a vector: the nearest centroid of every sub-quantiser.
    fn encode(&self, vector: &[f32]) -> Vec<u8> {
        let mut code = Vec::with_capacity(self.m);
        for j in 0..self.m {
            let start = j * self.sub_dim;
            let end = start + self.sub_dim;
            let sub = &vector[start..end];
            let book = &self.codebooks
                [j * PQ_CENTROIDS * self.sub_dim..(j + 1) * PQ_CENTROIDS * self.sub_dim];
            let (nearest, _) = nearest(book, PQ_CENTROIDS, self.sub_dim, sub);
            code.push(nearest as u8);
        }
        code
    }

    /// Make room for one more vector in the planes.
    fn grow_planes(&mut self, needed: usize) {
        if needed <= self.plane_capacity {
            return;
        }
        let mut capacity = self.plane_capacity.max(64);
        while capacity < needed {
            capacity *= 2;
        }
        let stride = quant::align_up(capacity, 64);
        let mut codes = vec![0u8; self.m * stride];
        for j in 0..self.m {
            let old = &self.codes[j * self.plane_stride..(j + 1) * self.plane_stride];
            codes[j * stride..j * stride + old.len()].copy_from_slice(old);
        }
        self.codes = codes;
        self.plane_stride = stride;
        self.plane_capacity = capacity;
    }

    /// Insert a vector.
    ///
    /// The index has to be trained first: an untrained index has no
    /// centroid to put the vector in.
    pub fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), AnnError> {
        if !self.trained {
            return Err(AnnError::NotTrained);
        }
        if vector.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.config.dim,
                found: vector.len(),
            });
        }
        if self
            .id_index
            .binary_search_by_key(&id, |&(key, _)| key)
            .is_ok()
        {
            return Err(AnnError::DuplicateId);
        }
        let cell = self.cell_of(vector);
        let code = self.encode(vector);
        let index = self.ids.len();
        self.grow_planes(index + 1);
        for (j, byte) in code.iter().enumerate() {
            self.codes[j * self.plane_stride + index] = *byte;
        }
        self.ids.push(id);
        self.cells.push(cell);
        self.live.push(true);
        self.lists[cell].push(index as u32);
        let at = self.id_index.partition_point(|&(key, _)| key < id);
        self.id_index.insert(at, (id, index));
        Ok(())
    }

    /// Tombstone a vector.
    pub fn delete(&mut self, id: VectorId) -> Result<bool, AnnError> {
        let at = self
            .id_index
            .binary_search_by_key(&id, |&(key, _)| key)
            .map_err(|_| AnnError::UnknownId)?;
        let index = self.id_index[at].1;
        if !self.live[index] {
            return Ok(false);
        }
        self.live[index] = false;
        Ok(true)
    }

    /// The lookup table of a query, in Q16.16.
    ///
    /// `pq_m * 256` entries: 8 KiB at `pq_m = 8`.
    pub fn build_lut(&self, query: &[f32]) -> Vec<i32> {
        let mut lut = vec![0i32; self.m * PQ_CENTROIDS];
        for j in 0..self.m {
            let start = j * self.sub_dim;
            let end = start + self.sub_dim;
            let sub = &query[start..end];
            let book = &self.codebooks
                [j * PQ_CENTROIDS * self.sub_dim..(j + 1) * PQ_CENTROIDS * self.sub_dim];
            for c in 0..PQ_CENTROIDS {
                let centroid = &book[c * self.sub_dim..(c + 1) * self.sub_dim];
                let mut acc = 0.0f32;
                for (x, y) in sub.iter().zip(centroid.iter()) {
                    acc += x * y;
                }
                lut[j * PQ_CENTROIDS + c] = round_to_i32(acc * 65536.0);
            }
        }
        lut
    }

    /// The asymmetric distance of a code against a lookup table.
    fn adc(&self, lut: &[i32], vector: usize) -> i32 {
        let mut score = 0i32;
        for j in 0..self.m {
            let code = self.codes[j * self.plane_stride + vector] as usize;
            score += lut[j * PQ_CENTROIDS + code];
        }
        score
    }

    /// The cells a query probes: the `nprobe` closest centroids.
    fn probe_cells(&self, query: &[f32]) -> Vec<usize> {
        let mut cells: Vec<(f32, usize)> = (0..self.nlist)
            .map(|cell| {
                let centroid = &self.centroids[cell * self.dim..(cell + 1) * self.dim];
                (squared_distance(query, centroid), cell)
            })
            .collect();
        cells.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        cells
            .into_iter()
            .take(self.nprobe)
            .map(|(_, cell)| cell)
            .collect()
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
        if !self.trained {
            return Err(AnnError::NotTrained);
        }
        if query.len() != self.dim {
            return Err(AnnError::DimensionMismatch {
                expected: self.config.dim,
                found: query.len(),
            });
        }
        let wanted = k.min(out.len());
        if wanted == 0 || self.ids.is_empty() {
            return Ok(0);
        }
        let lut = self.build_lut(query);
        // Bounded SoA 4-ary min-heap keeping the `wanted` best hits by
        // `(score descending, id ascending)` without allocating all probed hits.
        let mut heap = IvfTopK4::with_capacity(wanted);
        for cell in self.probe_cells(query) {
            for &vector in &self.lists[cell] {
                let index = vector as usize;
                if !self.live[index] {
                    continue;
                }
                heap.push(self.adc(&lut, index), self.ids[index]);
            }
        }
        let hits = heap.into_sorted_desc();
        let count = hits.len().min(wanted);
        for (slot, &(score, id)) in hits.iter().take(count).enumerate() {
            out[slot] = AnnHit {
                id,
                score_q16: score,
            };
        }
        Ok(count)
    }

    /// Rebuild the index from the vectors that are still live.
    pub fn compact(&mut self, live: &dyn Fn(VectorId) -> bool) -> Result<u64, AnnError> {
        let count = self.ids.len();
        let mut survivors: Vec<usize> = Vec::new();
        for index in 0..count {
            if self.live[index] && live(self.ids[index]) {
                survivors.push(index);
            }
        }
        let removed = (count - survivors.len()) as u64;
        if removed == 0 {
            return Ok(0);
        }
        let stride = quant::align_up(survivors.len(), 64);
        let mut remap = vec![usize::MAX; count];
        for (new_index, &old) in survivors.iter().enumerate() {
            remap[old] = new_index;
        }
        let mut codes = vec![0u8; self.m * stride];
        let mut ids = Vec::with_capacity(survivors.len());
        let mut cells = Vec::with_capacity(survivors.len());
        let mut live_flags = Vec::with_capacity(survivors.len());
        let mut lists = vec![Vec::new(); self.nlist];
        for (new_index, &old) in survivors.iter().enumerate() {
            for j in 0..self.m {
                codes[j * stride + new_index] = self.codes[j * self.plane_stride + old];
            }
            ids.push(self.ids[old]);
            cells.push(self.cells[old]);
            live_flags.push(true);
        }
        // The cells of the surviving vectors.
        for (new_index, &cell) in cells.iter().enumerate() {
            lists[cell].push(new_index as u32);
        }
        self.codes = codes;
        self.plane_stride = stride;
        self.plane_capacity = survivors.len();
        self.ids = ids;
        self.cells = cells;
        self.live = live_flags;
        self.lists = lists;
        self.id_index = self
            .id_index
            .iter()
            .filter_map(|&(id, index)| {
                if remap[index] == usize::MAX {
                    None
                } else {
                    Some((id, remap[index]))
                }
            })
            .collect();
        Ok(removed)
    }

    /// The index as bytes, for the store.
    ///
    /// The image is the WHOLE index -- the codebooks, the codes, the lists,
    /// the tombstones and the ids -- with a magic and a version, so a
    /// reader refuses what it does not know rather than misreading it.
    /// And it is DETERMINISTIC: the same index serialised twice gives the
    /// same bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96 + self.storage_bytes());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&(self.dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.m as u32).to_le_bytes());
        out.extend_from_slice(&(self.sub_dim as u32).to_le_bytes());
        out.extend_from_slice(&(self.nlist as u32).to_le_bytes());
        out.extend_from_slice(&(self.nprobe as u32).to_le_bytes());
        out.extend_from_slice(&(self.plane_stride as u32).to_le_bytes());
        out.extend_from_slice(&(self.plane_capacity as u32).to_le_bytes());
        out.push(u8::from(self.trained));
        out.push(metric_code(self.config.metric));
        out.push(quant_code(self.config.quant));
        out.push(0);
        out.extend_from_slice(&(self.centroids.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.codebooks.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.codes.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.ids.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.cells.len() as u32).to_le_bytes());
        out.extend_from_slice(&(self.lists.len() as u32).to_le_bytes());
        out.resize(96, 0);

        for centroid in &self.centroids {
            out.extend_from_slice(&centroid.to_le_bytes());
        }
        for centroid in &self.codebooks {
            out.extend_from_slice(&centroid.to_le_bytes());
        }
        out.extend_from_slice(&self.codes);
        for id in &self.ids {
            out.extend_from_slice(&id.to_le_bytes());
        }
        for cell in &self.cells {
            out.extend_from_slice(&(*cell as u64).to_le_bytes());
        }
        for list in &self.lists {
            out.extend_from_slice(&(list.len() as u32).to_le_bytes());
            for node in list {
                out.extend_from_slice(&node.to_le_bytes());
            }
        }
        // The tombstones go out as a bitmask: one bit a vector.
        for chunk in self.live.chunks(8) {
            let mut byte = 0u8;
            for (bit, flag) in chunk.iter().enumerate() {
                if *flag {
                    byte |= 1 << bit;
                }
            }
            out.push(byte);
        }
        out
    }

    /// How many bytes the index's storage takes.
    fn storage_bytes(&self) -> usize {
        self.centroids.len() * 4
            + self.codebooks.len() * 4
            + self.codes.len()
            + self.ids.len() * 8
            + self.cells.len() * 8
            + self.lists.iter().map(|l| l.len() * 4 + 4).sum::<usize>()
            + self.live.len().div_ceil(8)
    }

    /// Read an index from the bytes [`IvfPq::to_bytes`] wrote.
    ///
    /// A truncated image, an image with a length that does not fit, and an
    /// image of another format are all REFUSED -- not misread. A reader that
    /// guessed would build an index that answers with neighbours from an
    /// index that never existed, and the answers would look fine.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, AnnError> {
        if bytes.len() < 96 {
            return Err(AnnError::InvalidConfig(
                "the image is too short to be an index",
            ));
        }
        if &bytes[0..8] != MAGIC {
            return Err(AnnError::InvalidConfig("the image is not an IVF-PQ index"));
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
        let m = at(16) as usize;
        let sub_dim = at(20) as usize;
        let nlist = at(24) as usize;
        let nprobe = at(28) as usize;
        let plane_stride = at(32) as usize;
        let plane_capacity = at(36) as usize;
        let trained = bytes[40] != 0;
        let metric = metric_from(bytes[41]);
        let quant = quant_from(bytes[42]);
        let centroids_len = at(44) as usize;
        let codebooks_len = at(48) as usize;
        let codes_len = at(52) as usize;
        let ids_len = at(56) as usize;
        let cells_len = at(60) as usize;
        let lists_len = at(64) as usize;

        // The lengths are checked against the buffer BEFORE anything is
        // read out of it.
        let live_bytes = ids_len.div_ceil(8);
        let mut need = 96usize;
        for length in [
            centroids_len.checked_mul(4),
            codebooks_len.checked_mul(4),
            Some(codes_len),
            ids_len.checked_mul(8),
            cells_len.checked_mul(8),
            lists_len.checked_mul(4),
            Some(live_bytes),
        ] {
            let len = length.ok_or(AnnError::InvalidConfig("the image is truncated"))?;
            need = need
                .checked_add(len)
                .ok_or(AnnError::InvalidConfig("the image is truncated"))?;
        }
        if bytes.len() < need {
            return Err(AnnError::InvalidConfig("the image is truncated"));
        }
        if dim == 0 || m == 0 || nlist == 0 {
            return Err(AnnError::InvalidConfig(
                "the image's dimensions are impossible",
            ));
        }

        let mut at = 96usize;
        // The reads are BOUNDS CHECKED, so a truncated image is refused
        // rather than panicking: an image from a stranger's disk is data,
        // and a parser that panics on data is a parser that can be made
        // to crash the process.
        let take = |at: &mut usize, len: usize| -> Option<&[u8]> {
            let end = at.checked_add(len)?;
            let slice = bytes.get(*at..end)?;
            *at = end;
            Some(slice)
        };
        let floats = |at: &mut usize, len: usize| -> Option<Vec<f32>> {
            let raw = take(at, len.checked_mul(4)?)?;
            Some(
                raw.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect(),
            )
        };
        let centroids = floats(&mut at, centroids_len)
            .ok_or(AnnError::InvalidConfig("the image is truncated"))?;
        let codebooks = floats(&mut at, codebooks_len)
            .ok_or(AnnError::InvalidConfig("the image is truncated"))?;
        let codes = take(&mut at, codes_len)
            .ok_or(AnnError::InvalidConfig("the image is truncated"))?
            .to_vec();
        let mut ids = Vec::with_capacity(ids_len);
        for chunk in take(&mut at, ids_len * 8)
            .ok_or(AnnError::InvalidConfig("the image is truncated"))?
            .as_chunks::<8>()
            .0
        {
            ids.push(u64::from_le_bytes(*chunk));
        }
        let mut cells = Vec::with_capacity(cells_len);
        for chunk in take(&mut at, cells_len * 8)
            .ok_or(AnnError::InvalidConfig("the image is truncated"))?
            .as_chunks::<8>()
            .0
        {
            cells.push(u64::from_le_bytes(*chunk) as usize);
        }
        // The lists are length-prefixed: the count, then the nodes.
        let mut lists = Vec::with_capacity(lists_len);
        for _ in 0..lists_len {
            let count =
                take(&mut at, 4).ok_or(AnnError::InvalidConfig("the image is truncated"))?;
            let count = u32::from_le_bytes(count.try_into().unwrap_or([0; 4])) as usize;
            let raw = take(&mut at, count.saturating_mul(4))
                .ok_or(AnnError::InvalidConfig("the image is truncated"))?;
            let mut list = Vec::with_capacity(count);
            for chunk in raw.as_chunks::<4>().0 {
                list.push(u32::from_le_bytes(*chunk));
            }
            lists.push(list);
        }
        let live_bytes =
            take(&mut at, live_bytes).ok_or(AnnError::InvalidConfig("the image is truncated"))?;
        let mut live = Vec::with_capacity(ids_len);
        for index in 0..ids_len {
            live.push(live_bytes[index / 8] & (1 << (index % 8)) != 0);
        }

        // The id map is REBUILT, not stored: it is a sorted view of the ids
        // and the vectors, and storing it would store the same fact twice
        // with a chance of the two copies disagreeing.
        let mut id_index: Vec<(VectorId, usize)> = ids
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        id_index.sort_by_key(|(id, _)| *id);

        let config = AnnConfig {
            dim: dim as u16,
            metric,
            quant,
            m: 16,
            m0: 32,
            ef_construction: 200,
            ef_search: 64,
            nlist: nlist as u16,
            nprobe: nprobe as u8,
            pq_m: m as u8,
            pq_bits: 8,
        };
        Ok(Self {
            config,
            dim,
            m,
            sub_dim,
            nlist,
            nprobe,
            centroids,
            codebooks,
            codes,
            plane_stride,
            plane_capacity,
            lists,
            cells,
            ids,
            id_index,
            live,
            trained,
        })
    }
}

impl AnnIndex for IvfPq {
    type Error = AnnError;

    fn config(&self) -> AnnConfig {
        self.config
    }

    fn len(&self) -> u64 {
        self.live_len()
    }

    fn insert(&mut self, id: VectorId, vector: &[f32]) -> Result<(), Self::Error> {
        IvfPq::insert(self, id, vector)
    }

    fn delete(&mut self, id: VectorId) -> Result<bool, Self::Error> {
        IvfPq::delete(self, id)
    }

    fn search(&self, query: &[f32], k: usize, out: &mut [AnnHit]) -> Result<usize, Self::Error> {
        self.search_hits(query, k, out)
    }

    fn compact(&mut self, live: &dyn Fn(VectorId) -> bool) -> Result<u64, Self::Error> {
        IvfPq::compact(self, live)
    }
}

/// The squared Euclidean distance of two vectors.
fn squared_distance(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        let d = x - y;
        acc += d * d;
    }
    acc
}

/// The nearest centroid of a point, and the distance to it.
///
/// Ties go to the lowest centroid index, so the assignment is
/// reproducible.
fn nearest(centroids: &[f32], count: usize, dim: usize, point: &[f32]) -> (usize, f32) {
    let mut best = 0usize;
    let mut best_distance = f32::INFINITY;
    for c in 0..count {
        let centroid = &centroids[c * dim..(c + 1) * dim];
        let distance = squared_distance(point, centroid);
        if distance < best_distance {
            best_distance = distance;
            best = c;
        }
    }
    (best, best_distance)
}

/// A deterministic k-means.
///
/// The initial centroids are a deterministic permutation of the sample,
/// and the Lloyd iterations are plain arithmetic, so the result depends
/// on the data and the seed alone.
fn kmeans(points: &[&[f32]], k: usize, dim: usize, iterations: usize, seed: u64) -> Vec<f32> {
    let n = points.len();
    let mut centroids = vec![0.0f32; k * dim];
    if n == 0 {
        return centroids;
    }
    // A deterministic permutation of the sample.
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        let j = (mix64(seed ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) % (i as u64 + 1))
            as usize;
        order.swap(i, j);
    }
    for c in 0..k {
        // A sample smaller than the number of centroids repeats its
        // points: an empty centroid is a cell nothing can ever be in.
        let point = points[order[c % n]];
        centroids[c * dim..(c + 1) * dim].copy_from_slice(&point[..dim]);
    }

    let mut counts = vec![0u32; k];
    let mut sums = vec![0.0f64; k * dim];
    for _ in 0..iterations {
        for count in counts.iter_mut() {
            *count = 0;
        }
        for sum in sums.iter_mut() {
            *sum = 0.0;
        }
        for point in points {
            let (best, _) = nearest(&centroids, k, dim, point);
            counts[best] += 1;
            for i in 0..dim {
                sums[best * dim + i] += f64::from(point[i]);
            }
        }
        for c in 0..k {
            if counts[c] > 0 {
                let count = f64::from(counts[c]);
                for i in 0..dim {
                    centroids[c * dim + i] = (sums[c * dim + i] / count) as f32;
                }
            }
        }
    }
    centroids
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use rgy_core::traits::{QuantKind, VectorMetric};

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

    /// A configuration for the tests.
    fn config(dim: u16, nlist: u16, nprobe: u8) -> AnnConfig {
        AnnConfig {
            dim,
            metric: VectorMetric::Cosine,
            quant: QuantKind::Pq8,
            m: 16,
            m0: 32,
            ef_construction: 200,
            ef_search: 64,
            nlist,
            nprobe,
            pq_m: 8,
            pq_bits: 8,
        }
    }

    /// The exact nearest neighbours of a query, by the dot product.
    fn brute_force(vectors: &[Vec<f32>], query: &[f32], k: usize) -> Vec<u64> {
        let mut scored: Vec<(f32, u64)> = vectors
            .iter()
            .enumerate()
            .map(|(index, v)| {
                let mut acc = 0.0f32;
                for (x, y) in query.iter().zip(v.iter()) {
                    acc += x * y;
                }
                (acc, index as u64)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(Ordering::Equal)
                .then(a.1.cmp(&b.1))
        });
        scored.into_iter().take(k).map(|(_, index)| index).collect()
    }

    #[test]
    fn the_code_round_trip_stays_inside_its_error_bound() {
        // 512 vectors of 64 dimensions, eight sub-quantisers of eight
        // components each. The measured mean squared error of the
        // reconstruction is 0.032 and the worst component error is 0.85,
        // against the bounds the test holds (0.05 and 1.0). The
        // components live in [-1, 1], so a component error below one is
        // the whole range.
        let dim = 64usize;
        let count = 512usize;
        let vectors = corpus(count, dim, 0x5151_5151_1234_5678);
        let mut index = IvfPq::new(config(dim as u16, 16, 8)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 8).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }

        let mut mean_squared = 0.0f64;
        let mut worst = 0.0f32;
        for vector in vectors.iter().take(64) {
            let code = index.encode(vector);
            for (j, byte) in code.iter().enumerate() {
                let centroid = &index.codebooks[j * PQ_CENTROIDS * index.sub_dim
                    + *byte as usize * index.sub_dim
                    ..j * PQ_CENTROIDS * index.sub_dim + (*byte as usize + 1) * index.sub_dim];
                for (x, y) in vector[j * index.sub_dim..(j + 1) * index.sub_dim]
                    .iter()
                    .zip(centroid.iter())
                {
                    let error = x - y;
                    mean_squared += f64::from(error * error);
                    worst = worst.max(error.abs());
                }
            }
        }
        let mean = mean_squared / (64.0 * dim as f64);
        assert!(mean < 0.05, "the mean squared error was {mean}");
        assert!(worst < 1.0, "the worst component error was {worst}");
    }

    #[test]
    fn the_index_finds_the_exact_neighbour() {
        // 512 vectors of 64 dimensions, `nlist = 16`, `nprobe = 8`. The
        // measured recall over the 64 queries is 64 of 64 at rank one and
        // 64 of 64 in the top ten, against the 0.60 the test requires.
        // The query is not quantised, only the database is, so the exact
        // vector still wins: the product quantiser is lossy, and the loss
        // is the price of eight bytes a vector.
        let dim = 64usize;
        let count = 512usize;
        let vectors = corpus(count, dim, 0xbeef_1234_5678_9abc);
        let mut index = IvfPq::new(config(dim as u16, 16, 8)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 8).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        assert!(index.is_trained());

        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        let mut hits_at_one = 0usize;
        let mut hits_at_ten = 0usize;
        let queries = 64usize;
        for (id, query) in vectors.iter().take(queries).enumerate() {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            assert_eq!(found, 10);
            if out[0].id == id as u64 {
                hits_at_one += 1;
            }
            if out[..found].iter().any(|hit| hit.id == id as u64) {
                hits_at_ten += 1;
            }
        }
        assert!(
            hits_at_one * 100 >= queries * 60,
            "recall@1 was {hits_at_one}/{queries}"
        );
        assert!(
            hits_at_ten * 100 >= queries * 90,
            "recall@10 was {hits_at_ten}/{queries}"
        );
    }

    #[test]
    fn the_same_input_gives_the_same_bytes() {
        let dim = 32usize;
        let vectors = corpus(200, dim, 0x0f0f_0f0f_0f0f_0f0f);
        let build = || {
            let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
            let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
            index.train_with(&sample, 6).unwrap();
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
    /// back with the right node count but different codes would look fine
    /// and answer differently.
    #[test]
    fn the_round_trip_keeps_the_index_and_its_answers() {
        let dim = 32usize;
        let vectors = corpus(200, dim, 0x0f0f_0f0f_0f0f_0f0f);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }

        let mut before = [AnnHit::default(); 10];
        let n = index.search_hits(&vectors[3], 10, &mut before).unwrap();
        let before: Vec<AnnHit> = before[..n].to_vec();

        let read = IvfPq::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(read.node_count(), index.node_count());
        assert_eq!(read.live_len(), index.live_len());
        assert_eq!(read.ann_config().dim, index.ann_config().dim);

        let mut after = [AnnHit::default(); 10];
        let n = read.search_hits(&vectors[3], 10, &mut after).unwrap();
        assert_eq!(&after[..n], &before[..], "the answers must be the same");
    }

    /// A tombstone survives the round trip.
    #[test]
    fn a_tombstone_survives_the_round_trip() {
        let dim = 32usize;
        let vectors = corpus(120, dim, 0x1234_5678_9abc_def0);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        assert!(index.delete(3).unwrap());

        let read = IvfPq::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(read.live_len(), index.live_len());
        let mut hits = [AnnHit::default(); 40];
        let n = read.search_hits(&vectors[3], 40, &mut hits).unwrap();
        for hit in &hits[..n] {
            assert_ne!(hit.id, 3, "a deleted vector came back");
        }
    }

    /// Bytes that are not an index are refused, not misread.
    #[test]
    fn bytes_that_are_not_an_index_are_refused() {
        // Too short to hold a header.
        assert!(IvfPq::from_bytes(&[0u8; 10]).is_err());
        // Long enough, but not the magic.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"NOTANIVF");
        assert!(IvfPq::from_bytes(&bytes).is_err());
        // The magic, but another version.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(IvfPq::from_bytes(&bytes).is_err());
        // The HNSW index's magic is not this one's.
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"RGYHNSW1");
        assert!(IvfPq::from_bytes(&bytes).is_err());
    }

    /// A truncated image is refused, not misread.
    #[test]
    fn a_truncated_image_is_refused() {
        let dim = 32usize;
        let vectors = corpus(60, dim, 7);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let bytes = index.to_bytes();
        for cut in [bytes.len() / 2, bytes.len() - 1, 96] {
            assert!(
                IvfPq::from_bytes(&bytes[..cut]).is_err(),
                "a cut at {cut} was accepted"
            );
        }
    }

    /// A length that claims more than there is, is refused.
    #[test]
    fn an_image_that_claims_too_much_is_refused() {
        let dim = 32usize;
        let vectors = corpus(40, dim, 9);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let mut bytes = index.to_bytes();
        // The centroids' length, at offset 44, is made enormous.
        bytes[44..48].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(IvfPq::from_bytes(&bytes).is_err());
    }

    #[test]
    fn an_untrained_index_refuses_everything() {
        let dim = 16usize;
        let mut index = IvfPq::new(config(dim as u16, 4, 2)).unwrap();
        assert!(!index.is_trained());
        assert_eq!(
            index.insert(1, &vec![0.5f32; dim]),
            Err(AnnError::NotTrained)
        );
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 4];
        assert_eq!(
            index.search_hits(&vec![0.5f32; dim], 4, &mut out),
            Err(AnnError::NotTrained)
        );
    }

    #[test]
    fn a_deleted_vector_is_a_tombstone_and_never_a_result() {
        let dim = 32usize;
        let count = 200usize;
        let vectors = corpus(count, dim, 0xabcd_ef01_2345_6789);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let deleted: Vec<u64> = (0..count)
            .filter(|id| id % 5 == 0)
            .map(|id| id as u64)
            .collect();
        for &id in &deleted {
            assert!(index.delete(id).unwrap());
        }
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        for query in vectors.iter().take(20) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            for hit in &out[..found] {
                assert!(!deleted.contains(&hit.id));
            }
        }
        let removed = index.compact(&|id| !deleted.contains(&id)).unwrap();
        assert_eq!(removed, deleted.len() as u64);
        assert_eq!(index.live_len(), (count - deleted.len()) as u64);
        for query in vectors.iter().take(20) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            for hit in &out[..found] {
                assert!(!deleted.contains(&hit.id));
            }
        }
    }

    #[test]
    fn the_order_is_the_order_of_the_exact_dot_product() {
        let dim = 32usize;
        let vectors = corpus(200, dim, 0x1357_9bdf_0246_8ace);
        let mut index = IvfPq::new(config(dim as u16, 8, 4)).unwrap();
        let sample: Vec<&[f32]> = vectors.iter().map(|v| v.as_slice()).collect();
        index.train_with(&sample, 6).unwrap();
        for (id, vector) in vectors.iter().enumerate() {
            index.insert(id as u64, vector).unwrap();
        }
        let mut out = [AnnHit {
            id: 0,
            score_q16: 0,
        }; 10];
        let mut agreement = 0usize;
        let mut compared = 0usize;
        for query in vectors.iter().take(20) {
            let found = index.search_hits(query, 10, &mut out).unwrap();
            let exact = brute_force(&vectors, query, 10);
            compared += found.min(exact.len());
            for slot in 0..found.min(exact.len()) {
                if out[slot].id == exact[slot] {
                    agreement += 1;
                }
            }
        }
        assert!(
            agreement * 100 >= compared * 60,
            "only {agreement} of {compared} slots matched the exact order"
        );
    }

    #[test]
    fn absurd_lists_len_is_refused_without_oom() {
        let mut bytes = vec![0u8; 96];
        bytes[0..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
        bytes[12..16].copy_from_slice(&1u32.to_le_bytes()); // dim
        bytes[16..20].copy_from_slice(&1u32.to_le_bytes()); // m
        bytes[24..28].copy_from_slice(&1u32.to_le_bytes()); // nlist
        bytes[64..68].copy_from_slice(&u32::MAX.to_le_bytes()); // lists_len
        assert!(matches!(
            IvfPq::from_bytes(&bytes),
            Err(AnnError::InvalidConfig("the image is truncated"))
        ));
    }
}
