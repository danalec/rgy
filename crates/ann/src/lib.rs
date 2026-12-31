// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-ann` — approximate nearest neighbour indexes, without a standard
//! library.
//!
//! Two structures, both over plain bytes and both relocatable into an mmap:
//! HNSW as a CSR graph, and IVF-PQ as a codebook plus codes with an ADC
//! lookup table.
//!
//! # The shape of the crate
//!
//! * [`quant`] owns the *storage forms* (int8 codes, f16 codes, the Q16.16
//!   scales) and the *distance kernels*. Every kernel has a scalar
//!   reference in [`quant::scalar`] and a SIMD form in [`quant::distance`];
//!   the scalar one is the oracle the SIMD ones are tested against.
//! * [`hnsw`] owns the graph: a multi-layer HNSW whose neighbour lists are
//!   a fixed-stride CSR over plain `u32` slots.
//! * [`ivf`] owns the two-tier layout: a coarse quantiser over `nlist`
//!   centroids, a product quantiser over `pq_m` subquantisers, and the
//!   asymmetric distance table that scores a code without decompressing it.
//!
//! # `no_std`
//!
//! `#![no_std]` is unconditional. `extern crate alloc` supplies `Vec`; the
//! graph and the codes are plain bytes, so a caller can put them in an
//! mmap'd segment and add a base address without a single fixup. The
//! runtime SIMD selection takes a plain capability word
//! ([`quant::distance::SimdCaps`]) because `std::detect` does not exist
//! here: the platform adapter owns the detection.
//!
//! # Determinism
//!
//! No `HashMap`, no `RandomState`, no clock, no entropy. The id map is a
//! sorted vector with binary search, the k-means seeds come from the
//! core's `mix64`, and every result order is `(score descending, id
//! ascending)`. The same input produces byte-identical structures on every
//! target.

#![no_std]

extern crate alloc;

/// The test macros: `vec!`, `assert_eq!`. The crate is `no_std` at its root,
/// so the core prelude has none of them.
#[cfg(test)]
#[macro_use]
extern crate std;

pub mod binary;
pub mod hadamard;
pub mod hnsw;
pub mod ivf;
pub mod multivec;
pub mod quant;

use core::fmt;

/// Every way an index in this crate can refuse a request.
///
/// The type is `Copy` and code-bearing: `std::error::Error` and
/// `Box<dyn Error>` are deliberately absent, because a boxed error erases
/// the code a caller has to branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnnError {
    /// The vector's length does not match the index's dimension.
    DimensionMismatch { expected: u16, found: usize },
    /// The id is already in the index.
    DuplicateId,
    /// The id is not in the index.
    UnknownId,
    /// The index has no codebook yet: it must be trained first.
    NotTrained,
    /// The configuration cannot describe a usable index.
    InvalidConfig(&'static str),
}

impl fmt::Display for AnnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch { expected, found } => {
                write!(
                    f,
                    "dimension mismatch: index holds {expected}, vector has {found}"
                )
            }
            Self::DuplicateId => f.write_str("duplicate vector id"),
            Self::UnknownId => f.write_str("unknown vector id"),
            Self::NotTrained => f.write_str("index is not trained"),
            Self::InvalidConfig(why) => write!(f, "invalid configuration: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;
    use rgy_core::traits::{AnnConfig, AnnHit, AnnIndex};

    #[test]
    fn errors_are_copy_and_carry_a_reason() {
        let e = AnnError::DimensionMismatch {
            expected: 384,
            found: 12,
        };
        let copied = e;
        assert_eq!(e, copied);
        assert!(alloc::format!("{e}").contains("dimension mismatch"));
    }

    /// Both indexes answer through the trait, and through a trait
    /// object: the platform crate holds them as `&dyn AnnIndex`.
    #[test]
    fn both_indexes_answer_through_the_trait() {
        let config = AnnConfig {
            dim: 16,
            ..AnnConfig::default()
        };
        let vector: Vec<f32> = (0..16).map(|i| (i as f32) / 16.0).collect();

        let mut hnsw = hnsw::Hnsw::new(config).unwrap();
        let mut ivf = ivf::IvfPq::new(config).unwrap();
        let sample: Vec<&[f32]> = vec![&vector];
        ivf.train_with(&sample, 2).unwrap();

        let indexes: Vec<&mut dyn AnnIndex<Error = AnnError>> = vec![&mut hnsw, &mut ivf];
        for index in indexes {
            assert_eq!(index.config().dim, 16);
            index.insert(7, &vector).unwrap();
            assert_eq!(index.len(), 1);
            let mut hits = [AnnHit {
                id: 0,
                score_q16: 0,
            }; 4];
            let found = index.search(&vector, 4, &mut hits).unwrap();
            assert_eq!(found, 1);
            assert_eq!(hits[0].id, 7);
            assert!(index.delete(7).unwrap());
            assert_eq!(index.len(), 0);
            let removed = index.compact(&|_| false).unwrap();
            assert_eq!(removed, 1);
            assert_eq!(index.len(), 0);
        }
    }
}
