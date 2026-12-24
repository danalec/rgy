// SPDX-License-Identifier: AGPL-3.0-only

//! `rgy-query` — the plan executor.
//!
//! The executor takes a [`Plan`] and a set of **injected** retrievers and
//! produces a ranked result set. Everything it touches is a `&[u8]` region
//! or a `&dyn` trait object: there is no path, no clock, no filesystem and
//! no allocation the caller cannot bound. That is what makes it linkable
//! into the embedded case, and what makes a plan reproducible — the same
//! plan over the same segments yields the same bytes.

#![no_std]

extern crate alloc;

pub mod exec;
pub mod result;
pub mod segments;
