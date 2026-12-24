// SPDX-License-Identifier: AGPL-3.0-only

//! IVF-PQ: coarse quantiser (`nlist` cells) + product quantiser (`pq_m` x 256 centroids).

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

/// Max vectors sampled when training a codebook.
pub const MAX_TRAINING_SAMPLE: usize = 512;

const KMEANS_SEED: u64 = 0x243f_6a88_85a3_08d3;

/// Bounded SoA 4-ary min-heap keeping the `cap` highest-scoring `(score, id)` pairs (smallest `score`, then largest `id` sits at root for 1-cycle eviction).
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

pub const MAGIC: &[u8; 8] = b"RGYIVFPQ";
pub const VERSION: u32 = 1;

fn metric_code(metric: VectorMetric) -> u8 {
    match metric {
        VectorMetric::Dot => 0,
        VectorMetric::L2 => 2,
        _ => 1,
    }
}

fn metric_from(code: u8) -> VectorMetric {
    match code {
        0 => VectorMetric::Dot,
        2 => VectorMetric::L2,
        _ => VectorMetric::Cosine,
    }
}

fn quant_code(quant: QuantKind) -> u8 {
    match quant {
        QuantKind::F32 => 0,
        QuantKind::F16 => 1,
        QuantKind::Pq8 => 3,
        _ => 2,
    }
}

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
    m: usize,
    sub_dim: usize,
    nlist: usize,
    nprobe: usize,
    centroids: Vec<f32>,
    codebooks: Vec<f32>,
    codes: Vec<u8>,
    plane_stride: usize,
    plane_capacity: usize,
    lists: Vec<Vec<u32>>,
    cells: Vec<usize>,
    ids: Vec<VectorId>,
    id_index: Vec<(VectorId, usize)>,
    live: Vec<bool>,
    trained: bool,
}

impl IvfPq {
    /// Creates an untrained index; requires `dim % pq_m == 0` and `pq_bits == 8`.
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

    pub fn ann_config(&self) -> AnnConfig {
        self.config
    }

    pub fn is_trained(&self) -> bool {
        self.trained
    }

    /// Total stored vectors, including tombstones.
    pub fn node_count(&self) -> usize {
        self.ids.len()
    }

    pub fn live_len(&self) -> u64 {
        self.live.iter().filter(|&&l| l).count() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.live_len() == 0
    }

    pub fn code_of(&self, vector: usize) -> Vec<u8> {
        (0..self.m)
            .map(|j| self.codes[j * self.plane_stride + vector])
            .collect()
    }

    /// Trains coarse and PQ codebooks deterministically (seeded by `mix64`).
    pub fn train(&mut self, vectors: &[&[f32]]) -> Result<(), AnnError> {
        self.train_with(vectors, KMEANS_ITERATIONS)
    }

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

        self.centroids = kmeans(&sample, self.nlist, self.dim, iterations, KMEANS_SEED);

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
        // Training leaves the index empty; callers insert vectors afterwards.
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

    fn cell_of(&self, vector: &[f32]) -> usize {
        let (nearest, _) = nearest(&self.centroids, self.nlist, self.dim, vector);
        nearest
    }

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

    /// Marks `id` as deleted (tombstone).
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

    /// Builds the Q16.16 asymmetric distance LUT (`pq_m * 256` entries).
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

    fn adc(&self, lut: &[i32], vector: usize) -> i32 {
        let mut score = 0i32;
        for j in 0..self.m {
            let code = self.codes[j * self.plane_stride + vector] as usize;
            score += lut[j * PQ_CENTROIDS + code];
        }
        score
    }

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

    /// Searches probed cells, returning hits ordered by `(score desc, id asc)`.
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
        // Bounded SoA 4-ary min-heap keeping the `wanted` best hits by `(score descending, id ascending)` without allocating all probed hits.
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

    /// Serialises the full index deterministically with magic and version.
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

    fn storage_bytes(&self) -> usize {
        self.centroids.len() * 4
            + self.codebooks.len() * 4
            + self.codes.len()
            + self.ids.len() * 8
            + self.cells.len() * 8
            + self.lists.iter().map(|l| l.len() * 4 + 4).sum::<usize>()
            + self.live.len().div_ceil(8)
    }

    /// Deserialises an index written by [`IvfPq::to_bytes`], rejecting truncated or invalid images.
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

        // Validate lengths before reading.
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
        // Bounds-checked reads so truncated input returns an error without panicking.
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

        // Rebuild sorted id map instead of storing duplicate state.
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

fn squared_distance(a: &[f32], b: &[f32]) -> f32 {
    let mut acc = 0.0f32;
    for (x, y) in a.iter().zip(b.iter()) {
        let d = x - y;
        acc += d * d;
    }
    acc
}

/// Nearest centroid index and squared distance (ties pick lowest index).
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

/// Deterministic Lloyd k-means seeded from `seed` via `mix64`.
fn kmeans(points: &[&[f32]], k: usize, dim: usize, iterations: usize, seed: u64) -> Vec<f32> {
    let n = points.len();
    let mut centroids = vec![0.0f32; k * dim];
    if n == 0 {
        return centroids;
    }
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        let j = (mix64(seed ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) % (i as u64 + 1))
            as usize;
        order.swap(i, j);
    }
    for c in 0..k {
        // Repeat sample points if `n < k` to avoid empty cells.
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

    /// Deterministic xorshift RNG.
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

        fn next_f32(&mut self) -> f32 {
            let v = self.next_u64() >> 40; // 24 bits
            (v as f32 / 8_388_608.0) - 1.0
        }
    }

    fn corpus(count: usize, dim: usize, seed: u64) -> Vec<Vec<f32>> {
        let mut rng = Rng(seed);
        (0..count)
            .map(|_| (0..dim).map(|_| rng.next_f32()).collect())
            .collect()
    }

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

    #[test]
    fn bytes_that_are_not_an_index_are_refused() {
        assert!(IvfPq::from_bytes(&[0u8; 10]).is_err());
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"NOTANIVF");
        assert!(IvfPq::from_bytes(&bytes).is_err());
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(MAGIC);
        bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(IvfPq::from_bytes(&bytes).is_err());
        let mut bytes = vec![0u8; 200];
        bytes[0..8].copy_from_slice(b"RGYHNSW1");
        assert!(IvfPq::from_bytes(&bytes).is_err());
    }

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
        // Corrupt centroids_len at offset 44.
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
