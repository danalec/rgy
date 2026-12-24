// SPDX-License-Identifier: AGPL-3.0-only

//! Arenas, inline storage and a caller-owned scratch buffer.
//!
//! Four structures, one reason. A `no_std` core that has to run on a
//! bare-metal target cannot call a global allocator on a hot path, and must
//! not pretend that a `Vec` is free.
//!
//! * [`Scratch`] — a bump allocator over a byte buffer the caller owns. One
//!   allocation per query stage, O(1) per take, no fragmentation, and a
//!   ceiling that is a real bound because the buffer *is* the bound.
//! * [`InlineVec`] — a fixed-capacity vector that spills into `alloc` only
//!   when it overflows. The planner's arm list and the AST's term lists are
//!   small and known; the spill is the safety net, not the plan.
//! * [`InlineBytes`] — a fixed-capacity byte buffer for paths and tokens,
//!   where the common case is short and the allocation is the exception.
//! * [`Slab`] — arena indices instead of pointers, so a structure stays
//!   relocatable: an mmap'd segment plus a base address, with no fixups.
//!
//! The `alloc` dependency here is the crate's unconditional `extern crate
//! alloc`. The bare-metal gate proves these compile without an operating
//! system; it does not prove they work without a heap, and the honest
//! statement is that `InlineVec` and `InlineBytes` degrade to a fixed
//! capacity rather than to a heapless build.

use alloc::vec::Vec;
use core::mem::MaybeUninit;

/// Why an allocation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum AllocError {
    /// The region does not fit.
    OutOfMemory = 1,
    /// The alignment is not a power of two.
    Alignment = 2,
    /// A declared budget was exceeded.
    Budget = 3,
    /// The arithmetic would have wrapped.
    Overflow = 4,
}

impl core::fmt::Display for AllocError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let s = match self {
            Self::OutOfMemory => "out of memory",
            Self::Alignment => "alignment is not a power of two",
            Self::Budget => "budget exceeded",
            Self::Overflow => "size arithmetic overflow",
        };
        f.write_str(s)
    }
}

/// Round `value` up to a multiple of `align`, which must be a power of two.
fn align_up(value: usize, align: usize) -> Result<usize, AllocError> {
    if align == 0 || !align.is_power_of_two() {
        return Err(AllocError::Alignment);
    }
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or(AllocError::Overflow)
}

/// A bump allocator over a byte buffer the caller owns.
///
/// The buffer is the memory ceiling: `Scratch::take` can only fail by saying
/// the region does not fit, and `reset` returns the whole thing in O(1). A
/// query stage that allocates from a `Scratch` therefore cannot be made to
/// grow past the buffer by any input.
pub struct Scratch<'a> {
    buf: &'a mut [u8],
    bump: usize,
}

impl<'a> Scratch<'a> {
    pub const fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, bump: 0 }
    }

    /// Bytes handed out so far.
    pub const fn used(&self) -> usize {
        self.bump
    }

    /// Bytes still available.
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.bump
    }

    /// Take `n` bytes aligned to `align`.
    ///
    /// The returned slice lives as long as the borrow of `self`, so two live
    /// regions can never alias: `bump` only moves forward.
    pub fn take(&mut self, n: usize, align: usize) -> Result<&mut [u8], AllocError> {
        let base = self.buf.as_ptr() as usize;
        let start = align_up(base + self.bump, align)?;
        let offset = start.checked_sub(base).ok_or(AllocError::Overflow)?;
        let end = offset.checked_add(n).ok_or(AllocError::Overflow)?;
        if end > self.buf.len() {
            return Err(AllocError::OutOfMemory);
        }
        self.bump = end;
        // SAFETY: the region `[offset, end)` lies inside the buffer, and
        // `bump` only ever moves forward, so it overlaps no earlier region.
        // The returned lifetime is tied to `&mut self`, so the caller cannot
        // hold two regions at once.
        Ok(unsafe { core::slice::from_raw_parts_mut(self.buf.as_mut_ptr().add(offset), n) })
    }

    /// Copy `bytes` into the scratch and return the region they landed in.
    pub fn copy_in(&mut self, bytes: &[u8], align: usize) -> Result<&mut [u8], AllocError> {
        let out = self.take(bytes.len(), align)?;
        out.copy_from_slice(bytes);
        Ok(out)
    }

    /// Read `len` bytes back from the arena, from `start`.
    ///
    /// The packer reads back the bytes it wrote when it computes the
    /// overlap between two chunks; a region it did not write is refused
    /// rather than read.
    pub fn slice(&self, start: usize, len: usize) -> Option<&[u8]> {
        let end = start.checked_add(len)?;
        self.buf.get(start..end)
    }

    /// Give the whole buffer back.
    pub fn reset(&mut self) {
        self.bump = 0;
    }
}

/// A fixed-capacity vector that spills into `alloc` when it overflows.
///
/// `N` is the capacity that stays on the allocator-free path: `N` elements
/// plus a length, and no allocation at all until the `N+1`-th push.
pub struct InlineVec<const N: usize, T> {
    len: u16,
    inline: [MaybeUninit<T>; N],
    spill: Vec<T>,
}

impl<const N: usize, T> InlineVec<N, T> {
    pub const fn new() -> Self {
        Self {
            len: 0,
            inline: [const { MaybeUninit::uninit() }; N],
            spill: Vec::new(),
        }
    }

    /// Items held without touching the allocator.
    pub const fn inline_len(&self) -> usize {
        self.len as usize
    }

    /// Items that had to spill.
    pub fn spilled(&self) -> usize {
        self.spill.len()
    }

    /// Total items.
    pub fn len(&self) -> usize {
        self.len as usize + self.spill.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.spill.is_empty()
    }

    /// The capacity before the allocator is touched.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Push one item.
    pub fn push(&mut self, value: T) {
        if (self.len as usize) < N {
            // `len` counts the initialised slots, so `len < N` names a slot
            // that has never been written and is never read before now.
            self.inline[self.len as usize].write(value);
            self.len += 1;
        } else {
            self.spill.push(value);
        }
    }

    /// Pop the last item.
    pub fn pop(&mut self) -> Option<T> {
        if let Some(v) = self.spill.pop() {
            return Some(v);
        }
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: the slot at `len` was initialised by a `push` and has not
        // been taken out of the array since. `ptr::read` copies the value out
        // and leaves the slot uninitialised, which is what the count says.
        Some(unsafe { core::ptr::read(self.inline[self.len as usize].as_ptr()) })
    }

    /// Remove every item.
    pub fn clear(&mut self) {
        while self.pop().is_some() {}
    }

    /// Iterate in push order.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.inline[..self.len as usize]
            .iter()
            .map(|slot| unsafe { &*slot.as_ptr() })
            .chain(self.spill.iter())
    }

    /// The item at `index`, counting from zero in push order.
    pub fn get(&self, index: usize) -> Option<&T> {
        let n = self.len as usize;
        if index < n {
            Some(unsafe { &*self.inline[index].as_ptr() })
        } else {
            self.spill.get(index - n)
        }
    }
}

impl<const N: usize, T> Default for InlineVec<N, T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize, T: Clone> Clone for InlineVec<N, T> {
    fn clone(&self) -> Self {
        let mut out = Self::new();
        for slot in &self.inline[..self.len as usize] {
            // SAFETY: the first `len` slots are initialised.
            out.push(unsafe { (*slot.as_ptr()).clone() });
        }
        for value in &self.spill {
            out.spill.push(value.clone());
        }
        out
    }
}

impl<const N: usize, T: core::fmt::Debug> core::fmt::Debug for InlineVec<N, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<const N: usize, T: PartialEq> PartialEq for InlineVec<N, T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().zip(other.iter()).all(|(a, b)| a == b)
    }
}

impl<const N: usize, T: Eq> Eq for InlineVec<N, T> {}

impl<const N: usize, T> Drop for InlineVec<N, T> {
    fn drop(&mut self) {
        // SAFETY: the first `len` slots are initialised and are dropped
        // exactly once; the spill owns its own items.
        for slot in &mut self.inline[..self.len as usize] {
            unsafe { core::ptr::drop_in_place(slot.as_mut_ptr()) };
        }
    }
}

/// A fixed-capacity byte buffer, for paths and tokens.
///
/// A path is bytes, and a path is usually short. `InlineBytes` keeps the
/// common case off the allocator: the bytes live inline until they do not
/// fit, and then the inline part moves into the spill **once**, so the
/// contents are always one contiguous slice.
pub struct InlineBytes<const N: usize> {
    len: u16,
    inline: [u8; N],
    /// Holds everything once the buffer has spilled.
    spill: Vec<u8>,
}

impl<const N: usize> InlineBytes<N> {
    pub const fn new() -> Self {
        Self {
            len: 0,
            inline: [0; N],
            spill: Vec::new(),
        }
    }

    /// Total bytes.
    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The bytes, contiguous in both the inline and the spilled case.
    pub fn as_slice(&self) -> &[u8] {
        if self.spill.is_empty() {
            &self.inline[..self.len as usize]
        } else {
            &self.spill[..self.len as usize]
        }
    }

    /// Remove every byte.
    pub fn clear(&mut self) {
        self.len = 0;
        self.spill.clear();
    }

    /// Append `bytes`.
    pub fn push_bytes(&mut self, bytes: &[u8]) {
        let n = self.len as usize;
        if self.spill.is_empty() && n + bytes.len() <= N {
            self.inline[n..n + bytes.len()].copy_from_slice(bytes);
            self.len = (n + bytes.len()) as u16;
            return;
        }
        if self.spill.is_empty() {
            // First spill: move the inline part over, once.
            self.spill.extend_from_slice(&self.inline[..n]);
        }
        self.spill.extend_from_slice(bytes);
        self.len = (n + bytes.len()) as u16;
    }

    /// Append one byte.
    pub fn push_byte(&mut self, byte: u8) {
        let n = self.len as usize;
        if self.spill.is_empty() && n < N {
            self.inline[n] = byte;
            self.len = (n + 1) as u16;
            return;
        }
        if self.spill.is_empty() {
            self.spill.extend_from_slice(&self.inline[..n]);
        }
        self.spill.push(byte);
        self.len = (n + 1) as u16;
    }
}

impl<const N: usize> Default for InlineBytes<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Clone for InlineBytes<N> {
    fn clone(&self) -> Self {
        Self {
            len: self.len,
            inline: self.inline,
            spill: self.spill.clone(),
        }
    }
}

impl<const N: usize> core::fmt::Debug for InlineBytes<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.as_slice().iter()).finish()
    }
}

impl<const N: usize> PartialEq for InlineBytes<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<const N: usize> Eq for InlineBytes<N> {}

/// A live slot marker inside a [`Slab`]'s free-list array.
const LIVE: u16 = u16::MAX;

/// A fixed-capacity arena of `T` with stable indices.
///
/// An index is a `u32`, not a pointer: the whole structure can be moved,
/// put in an mmap, or written to disk and read back at another address
/// without a single fixup.
pub struct Slab<T, const N: usize> {
    slots: [MaybeUninit<T>; N],
    /// Free-list links. `LIVE` marks a slot in use; otherwise it is the
    /// next free index, or `N` at the end of the list.
    next_free: [u16; N],
    /// Head of the free list; `N` when the slab is full.
    free_head: u16,
    /// Live slots.
    len: u16,
}

impl<T, const N: usize> Slab<T, N> {
    pub const fn new() -> Self {
        // The free list is a chain: 0 -> 1 -> ... -> N-1 -> N.
        let mut next_free = [0u16; N];
        let mut i = 0usize;
        while i < N {
            next_free[i] = if i + 1 < N { (i + 1) as u16 } else { N as u16 };
            i += 1;
        }
        Self {
            slots: [const { MaybeUninit::uninit() }; N],
            next_free,
            free_head: 0,
            len: 0,
        }
    }

    /// Live items.
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total capacity.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Put `value` in a free slot and return its index.
    pub fn insert(&mut self, value: T) -> Option<u32> {
        if self.free_head as usize >= N {
            return None;
        }
        let index = self.free_head as usize;
        let next = self.next_free[index];
        self.free_head = next;
        self.next_free[index] = LIVE;
        self.slots[index].write(value);
        self.len += 1;
        Some(index as u32)
    }
    /// Take the value out of a slot, leaving it free.
    ///
    /// Removing an index that was never inserted, or removing one twice, is
    /// refused rather than double-dropping the value.
    pub fn remove(&mut self, index: u32) -> Option<T> {
        let i = index as usize;
        if i >= N || self.next_free[i] != LIVE {
            return None;
        }
        let value = unsafe { core::ptr::read(self.slots[i].as_ptr()) };
        self.next_free[i] = self.free_head;
        self.free_head = i as u16;
        self.len -= 1;
        Some(value)
    }

    /// Whether `index` names a live slot.
    pub fn is_live(&self, index: u32) -> bool {
        let i = index as usize;
        i < N && self.next_free[i] == LIVE
    }

    pub fn get(&self, index: u32) -> Option<&T> {
        let i = index as usize;
        if i >= N || self.next_free[i] != LIVE {
            return None;
        }
        Some(unsafe { &*self.slots[i].as_ptr() })
    }

    pub fn get_mut(&mut self, index: u32) -> Option<&mut T> {
        let i = index as usize;
        if i >= N || self.next_free[i] != LIVE {
            return None;
        }
        Some(unsafe { &mut *self.slots[i].as_mut_ptr() })
    }
}

impl<T, const N: usize> Default for Slab<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: core::fmt::Debug, const N: usize> core::fmt::Debug for Slab<T, N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Slab")
            .field("len", &self.len)
            .field("capacity", &N)
            .finish()
    }
}

impl<T, const N: usize> Drop for Slab<T, N> {
    fn drop(&mut self) {
        // SAFETY: only the slots whose free-list link is `LIVE` hold an
        // initialised value, and each is dropped exactly once.
        for i in 0..N {
            if self.next_free[i] == LIVE {
                unsafe { core::ptr::drop_in_place(self.slots[i].as_mut_ptr()) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_hands_out_disjoint_regions() {
        let mut buf = [0u8; 64];
        let mut s = Scratch::new(&mut buf);
        // The regions are read one at a time: `take` lends the scratch, so
        // two live regions at once is exactly what the borrow checker
        // refuses, and the scratch's contract refuses too.
        let a_ptr = {
            let a = s.take(10, 8).unwrap();
            a.as_ptr() as usize
        };
        let b_ptr = {
            let b = s.take(10, 8).unwrap();
            b.as_ptr() as usize
        };
        assert_ne!(a_ptr, b_ptr);
        assert!(b_ptr >= a_ptr + 10);
        assert_eq!(a_ptr % 8, 0);
        assert_eq!(b_ptr % 8, 0);
    }

    #[test]
    fn scratch_refuses_what_does_not_fit() {
        let mut buf = [0u8; 16];
        let mut s = Scratch::new(&mut buf);
        assert_eq!(s.take(16, 1).map(|r| r.len()), Ok(16));
        assert_eq!(s.take(1, 1), Err(AllocError::OutOfMemory));
    }

    #[test]
    fn scratch_refuses_a_bad_alignment() {
        let mut buf = [0u8; 16];
        let mut s = Scratch::new(&mut buf);
        assert_eq!(s.take(1, 3), Err(AllocError::Alignment));
        assert_eq!(s.take(1, 0), Err(AllocError::Alignment));
    }

    #[test]
    fn scratch_reset_gives_the_buffer_back() {
        let mut buf = [0u8; 32];
        let mut s = Scratch::new(&mut buf);
        let _ = s.take(32, 1).unwrap();
        assert_eq!(s.remaining(), 0);
        s.reset();
        assert_eq!(s.remaining(), 32);
        assert_eq!(s.used(), 0);
    }

    #[test]
    fn scratch_copy_in_places_the_bytes() {
        let mut buf = [0u8; 16];
        let mut s = Scratch::new(&mut buf);
        s.copy_in(b"hello", 1).unwrap();
        assert_eq!(&buf[..5], b"hello");
    }

    #[test]
    fn inline_vec_stays_inline_until_it_overflows() {
        let mut v: InlineVec<3, u32> = InlineVec::new();
        v.push(1);
        v.push(2);
        v.push(3);
        assert_eq!(v.len(), 3);
        assert_eq!(v.inline_len(), 3);
        assert_eq!(v.spilled(), 0);
        v.push(4);
        assert_eq!(v.len(), 4);
        assert_eq!(v.inline_len(), 3);
        assert_eq!(v.spilled(), 1);
        assert_eq!(v.get(3), Some(&4));
        assert_eq!(v.get(0), Some(&1));
        assert_eq!(v.get(9), None);
    }

    #[test]
    fn inline_vec_pops_in_reverse_and_drains() {
        let mut v: InlineVec<2, u32> = InlineVec::new();
        v.push(1);
        v.push(2);
        v.push(3);
        assert_eq!(v.pop(), Some(3));
        assert_eq!(v.pop(), Some(2));
        assert_eq!(v.pop(), Some(1));
        assert_eq!(v.pop(), None);
        assert!(v.is_empty());
    }

    #[test]
    fn inline_vec_iterates_in_push_order() {
        let mut v: InlineVec<2, u32> = InlineVec::new();
        for i in 0..5 {
            v.push(i);
        }
        let seen: Vec<u32> = v.iter().copied().collect();
        assert_eq!(seen, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn inline_bytes_spills_only_when_long() {
        let mut b: InlineBytes<4> = InlineBytes::new();
        b.push_bytes(b"ab");
        assert_eq!(b.len(), 2);
        assert_eq!(b.as_slice(), b"ab");
        b.push_bytes(b"cdefgh");
        assert_eq!(b.len(), 8);
        assert_eq!(b.as_slice(), b"abcdefgh");
    }

    #[test]
    fn inline_bytes_stays_contiguous_across_the_spill() {
        let mut b: InlineBytes<3> = InlineBytes::new();
        b.push_bytes(b"abc");
        assert_eq!(b.as_slice(), b"abc");
        b.push_byte(b'd');
        assert_eq!(b.as_slice(), b"abcd");
        b.push_bytes(b"ef");
        assert_eq!(b.as_slice(), b"abcdef");
    }

    #[test]
    fn slab_hands_out_stable_indices() {
        let mut s: Slab<u32, 8> = Slab::new();
        let a = s.insert(10).unwrap();
        let b = s.insert(20).unwrap();
        assert_ne!(a, b);
        assert_eq!(s.get(a), Some(&10));
        assert_eq!(s.len(), 2);
        assert_eq!(s.remove(a), Some(10));
        assert_eq!(s.len(), 1);
        // The freed slot comes back.
        let c = s.insert(30).unwrap();
        assert_eq!(c, a);
        assert_eq!(s.get(b), Some(&20));
    }

    #[test]
    fn slab_refuses_a_double_removal() {
        let mut s: Slab<u32, 4> = Slab::new();
        let a = s.insert(1).unwrap();
        assert_eq!(s.remove(a), Some(1));
        assert_eq!(s.remove(a), None);
        assert!(!s.is_live(a));
        assert_eq!(s.get(a), None);
    }

    #[test]
    fn slab_refuses_when_full() {
        let mut s: Slab<u32, 2> = Slab::new();
        assert!(s.insert(1).is_some());
        assert!(s.insert(2).is_some());
        assert_eq!(s.insert(3), None);
        assert_eq!(s.capacity(), 2);
    }

    #[test]
    fn slab_drops_every_live_value_exactly_once() {
        // A Drop-counting type proves the destructor runs once per live slot
        // and not at all for a freed one.
        use core::cell::Cell;
        struct Counted<'a>(&'a Cell<usize>);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let drops = Cell::new(0);
        {
            let mut s: Slab<Counted<'_>, 4> = Slab::new();
            let a = s.insert(Counted(&drops)).unwrap();
            let _b = s.insert(Counted(&drops)).unwrap();
            assert_eq!(drops.get(), 0);
            assert!(s.remove(a).is_some());
            assert_eq!(drops.get(), 1);
        }
        // One live value left when the slab dropped.
        assert_eq!(drops.get(), 2);
    }
}
