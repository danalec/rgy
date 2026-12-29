// SPDX-License-Identifier: AGPL-3.0-only

//! `#![no_std]` hash-consed Boolean register-tape compiler (`fredkin::lower`) for [`QueryAst`].
//!
//! Lowers compound Boolean retrieval ASTs (`BoolOp::{And, Or, Not}` and `AstNode::Field` scopes)
//! **iteratively** (never recursively, preserving [`QueryAst::walk`]'s stack-safety invariant up
//! to [`crate::ast::DEFAULT_MAX_NODES`]) through a hash-consed [`IteDag`] into a straight-line
//! branchless register program ([`BitmaskTape`] / [`AstBitmaskTape`]) over [`BitmaskOp`]
//! (`And`, `Xor`, `Mux`) with:
//! - **Free polarity inversion** ([`BitmaskVal`] `{ reg, neg }`, constant-`0` sentinel `u32::MAX`),
//! - **Algebraic `ite` normalization & gate reduction** (`ite` collapses to `And`, De Morgan `Or`,
//!   or `Xor`; duplicate leaf terms at distinct `NodeId`s merge into a single atom register;
//!   contradictions `A ∧ ¬A` and tautologies `A ∨ ¬A` fold to constants at compile time),
//! - **Reverse-liveness dead-code elimination** (`remove_dead`), and
//! - **Zero-allocation 64-way (`u64`) and 512-way (`[u64; 8]`) candidate-chunk evaluation**.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::{AstNode, BoolOp, NO_NODE, NodeId, QueryAst};

/// Term handle inside an [`IteDag`].
pub type IteTermId = u32;

/// Single node in a hash-consed `ite(c, t, e)` Boolean DAG.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IteNode {
    /// Constant Boolean (`false` = `0`, `true` = `1`).
    Const(bool),
    /// Input atom bitmask slot (`0..vars`).
    Var(u32),
    /// Controlled choice `if c then t else e`.
    Ite(IteTermId, IteTermId, IteTermId),
}

const EMPTY_BUCKET: u32 = u32::MAX;
const ALL_FIELDS_MASK: u8 = 0xFF;

#[inline]
fn hash_ite_node(node: IteNode) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u32| {
        for b in v.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    match node {
        IteNode::Const(b) => {
            mix(0);
            mix(u32::from(b));
        }
        IteNode::Var(v) => {
            mix(1);
            mix(v);
        }
        IteNode::Ite(c, t, e) => {
            mix(2);
            mix(c);
            mix(t);
            mix(e);
        }
    }
    h ^ (h >> 32)
}

/// `#![no_std]` hash-consed `ite(c, t, e)` arena with normalizing `Rules.lean` identities.
#[derive(Clone, Debug)]
pub struct IteDag {
    nodes: Vec<IteNode>,
    buckets: Vec<u32>,
}

impl Default for IteDag {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl IteDag {
    /// Constant `false` term id (`0`).
    pub const FALSE_ID: IteTermId = 0;
    /// Constant `true` term id (`1`).
    pub const TRUE_ID: IteTermId = 1;

    /// Create an arena pre-populated with `Const(false)` (`0`) and `Const(true)` (`1`).
    #[must_use]
    pub fn new() -> Self {
        let mut dag = Self {
            nodes: Vec::with_capacity(32),
            buckets: vec![EMPTY_BUCKET; 64],
        };
        let f = dag.intern(IteNode::Const(false));
        let t = dag.intern(IteNode::Const(true));
        debug_assert_eq!(f, Self::FALSE_ID);
        debug_assert_eq!(t, Self::TRUE_ID);
        dag
    }

    fn grow(&mut self) {
        let cap = (self.buckets.len() * 2).max(64);
        let mut next = vec![EMPTY_BUCKET; cap];
        let mask = cap - 1;
        for (idx, &node) in self.nodes.iter().enumerate() {
            let mut slot = (hash_ite_node(node) as usize) & mask;
            while next[slot] != EMPTY_BUCKET {
                slot = (slot + 1) & mask;
            }
            next[slot] = idx as u32;
        }
        self.buckets = next;
    }

    /// Intern `node`, returning its unique [`IteTermId`].
    pub fn intern(&mut self, node: IteNode) -> IteTermId {
        if (self.nodes.len() + 1) * 10 >= self.buckets.len() * 7 {
            self.grow();
        }
        let mask = self.buckets.len() - 1;
        let mut slot = (hash_ite_node(node) as usize) & mask;
        loop {
            let cur = self.buckets[slot];
            if cur == EMPTY_BUCKET {
                let id = self.nodes.len() as IteTermId;
                self.nodes.push(node);
                self.buckets[slot] = id;
                return id;
            }
            if self.nodes[cur as usize] == node {
                return cur;
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    pub fn konst(&mut self, b: bool) -> IteTermId {
        u32::from(b)
    }

    #[inline]
    pub fn var(&mut self, slot: u32) -> IteTermId {
        self.intern(IteNode::Var(slot))
    }

    /// Normalized `ite(c, t, e)` with negated-control swap and repeated-test specialization.
    pub fn ite(&mut self, mut c: IteTermId, mut t: IteTermId, mut e: IteTermId) -> IteTermId {
        if let IteNode::Ite(ic, Self::FALSE_ID, Self::TRUE_ID) = self.get(c) {
            c = ic;
            core::mem::swap(&mut t, &mut e);
        }
        if c == Self::TRUE_ID {
            return t;
        }
        if c == Self::FALSE_ID {
            return e;
        }
        if let IteNode::Ite(tc, t1, _) = self.get(t)
            && tc == c
        {
            t = t1;
        }
        if let IteNode::Ite(ec, _, e2) = self.get(e)
            && ec == c
        {
            e = e2;
        }
        if t == e {
            return t;
        }
        if t == Self::TRUE_ID && e == Self::FALSE_ID {
            return c;
        }
        self.intern(IteNode::Ite(c, t, e))
    }

    #[inline]
    pub fn not(&mut self, a: IteTermId) -> IteTermId {
        self.ite(a, Self::FALSE_ID, Self::TRUE_ID)
    }

    #[inline]
    pub fn and(&mut self, a: IteTermId, b: IteTermId) -> IteTermId {
        self.ite(a, b, Self::FALSE_ID)
    }

    #[inline]
    pub fn or(&mut self, a: IteTermId, b: IteTermId) -> IteTermId {
        self.ite(a, Self::TRUE_ID, b)
    }

    #[inline]
    pub fn xor(&mut self, a: IteTermId, b: IteTermId) -> IteTermId {
        let nb = self.not(b);
        self.ite(a, nb, b)
    }

    #[inline]
    #[must_use]
    pub fn get(&self, id: IteTermId) -> IteNode {
        self.nodes[id as usize]
    }

    /// Iterative topological post-order listing of distinct subterms reachable from `root`.
    #[must_use]
    pub fn subterms(&self, root: IteTermId) -> Vec<IteTermId> {
        let mut seen = vec![false; self.nodes.len()];
        let mut order = Vec::new();
        let mut stack = vec![(root, false)];
        while let Some((id, expanded)) = stack.pop() {
            if expanded {
                order.push(id);
            } else if !seen[id as usize] {
                seen[id as usize] = true;
                stack.push((id, true));
                if let IteNode::Ite(c, t, e) = self.get(id) {
                    stack.push((e, false));
                    stack.push((t, false));
                    stack.push((c, false));
                }
            }
        }
        order
    }
}

/// Register operand with free polarity inversion (`reg == u32::MAX` denotes constant `0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BitmaskVal {
    pub reg: u32,
    pub neg: bool,
}

impl BitmaskVal {
    pub const FALSE: Self = Self {
        reg: u32::MAX,
        neg: false,
    };
    pub const TRUE: Self = Self {
        reg: u32::MAX,
        neg: true,
    };

    #[inline]
    #[must_use]
    pub const fn inv(self) -> Self {
        Self {
            reg: self.reg,
            neg: !self.neg,
        }
    }

    #[inline]
    #[must_use]
    pub const fn is_const(self) -> Option<bool> {
        if self.reg == u32::MAX {
            Some(self.neg)
        } else {
            None
        }
    }
}

/// Straight-line bitwise instruction over [`BitmaskVal`] registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BitmaskOp {
    And(BitmaskVal, BitmaskVal),
    Xor(BitmaskVal, BitmaskVal),
    Mux(BitmaskVal, BitmaskVal, BitmaskVal),
}

#[derive(Default)]
struct TapeBuilder {
    vars: u32,
    ops: Vec<BitmaskOp>,
    seen: BTreeMap<BitmaskOp, u32>,
}

impl TapeBuilder {
    fn emit(&mut self, op: BitmaskOp) -> BitmaskVal {
        let reg = *self.seen.entry(op).or_insert_with(|| {
            self.ops.push(op);
            self.vars + self.ops.len() as u32 - 1
        });
        BitmaskVal { reg, neg: false }
    }

    fn and(&mut self, a: BitmaskVal, b: BitmaskVal) -> BitmaskVal {
        if a == BitmaskVal::FALSE || b == BitmaskVal::FALSE || a == b.inv() {
            return BitmaskVal::FALSE;
        }
        if a == BitmaskVal::TRUE || a == b {
            return b;
        }
        if b == BitmaskVal::TRUE {
            return a;
        }
        self.emit(BitmaskOp::And(a.min(b), a.max(b)))
    }

    fn xor(&mut self, a: BitmaskVal, b: BitmaskVal) -> BitmaskVal {
        let neg = a.neg ^ b.neg;
        let x = BitmaskVal { neg: false, ..a };
        let y = BitmaskVal { neg: false, ..b };
        let r = if x == y {
            BitmaskVal::FALSE
        } else if x.reg == u32::MAX {
            y
        } else if y.reg == u32::MAX {
            x
        } else if x.reg >= self.vars
            && let BitmaskOp::Xor(u, v) = self.ops[(x.reg - self.vars) as usize]
            && (u == y || v == y)
        {
            if u == y { v } else { u }
        } else if y.reg >= self.vars
            && let BitmaskOp::Xor(u, v) = self.ops[(y.reg - self.vars) as usize]
            && (u == x || v == x)
        {
            if u == x { v } else { u }
        } else {
            self.emit(BitmaskOp::Xor(x.min(y), x.max(y)))
        };
        BitmaskVal {
            neg: r.neg ^ neg,
            ..r
        }
    }

    fn ite(&mut self, c: BitmaskVal, t: BitmaskVal, e: BitmaskVal) -> BitmaskVal {
        if c == BitmaskVal::TRUE {
            return t;
        }
        if c == BitmaskVal::FALSE {
            return e;
        }
        if c.neg {
            return self.ite(c.inv(), e, t);
        }
        if t == e {
            return t;
        }
        if t == BitmaskVal::TRUE || t == c {
            return self.and(c.inv(), e.inv()).inv();
        }
        if t == BitmaskVal::FALSE || t == c.inv() {
            return self.and(c.inv(), e);
        }
        if e == BitmaskVal::FALSE || e == c {
            return self.and(c, t);
        }
        if e == BitmaskVal::TRUE || e == c.inv() {
            return self.and(c, t.inv()).inv();
        }
        if t == e.inv() {
            return self.xor(c, e);
        }
        if t.neg {
            return self.ite(c, t.inv(), e.inv()).inv();
        }
        self.emit(BitmaskOp::Mux(c, t, e))
    }
}

#[inline]
fn op_operands(op: BitmaskOp) -> ([BitmaskVal; 3], usize) {
    match op {
        BitmaskOp::And(x, y) | BitmaskOp::Xor(x, y) => ([x, y, x], 2),
        BitmaskOp::Mux(c, x, y) => ([c, x, y], 3),
    }
}

const STACK_REGS_U64: usize = 128;
const STACK_REGS_512: usize = 64;

/// Compiled branchless register tape over `0..vars` input bitmasks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BitmaskTape {
    pub vars: u32,
    pub ops: Vec<BitmaskOp>,
    pub out: BitmaskVal,
}

impl BitmaskTape {
    /// Lower `root` of an [`IteDag`] over `vars` atom slots into a dead-code-eliminated tape.
    #[must_use]
    pub fn from_ite_dag(dag: &IteDag, root: IteTermId, vars: u32) -> Self {
        let mut b = TapeBuilder {
            vars,
            ..TapeBuilder::default()
        };
        let subs = dag.subterms(root);
        let mut val_map: BTreeMap<IteTermId, BitmaskVal> = BTreeMap::new();
        for u in subs {
            let v = match dag.get(u) {
                IteNode::Const(k) => {
                    if k {
                        BitmaskVal::TRUE
                    } else {
                        BitmaskVal::FALSE
                    }
                }
                IteNode::Var(i) => BitmaskVal { reg: i, neg: false },
                IteNode::Ite(c, t, e) => b.ite(val_map[&c], val_map[&t], val_map[&e]),
            };
            val_map.insert(u, v);
        }
        let mut tape = Self {
            vars,
            ops: b.ops,
            out: val_map[&root],
        };
        tape.remove_dead();
        tape
    }

    /// Total register slots required (`vars as usize + ops.len()`).
    #[inline]
    #[must_use]
    pub fn total_regs(&self) -> usize {
        self.vars as usize + self.ops.len()
    }

    /// Mask of which input variable slots (`0..vars`) are actually read by `ops` or `out`.
    #[must_use]
    pub fn live_input_vars(&self) -> Vec<bool> {
        let n = self.vars as usize;
        let mut used = vec![false; n];
        if (self.out.reg as usize) < n {
            used[self.out.reg as usize] = true;
        }
        for &op in &self.ops {
            let (vals, k) = op_operands(op);
            for v in &vals[..k] {
                if (v.reg as usize) < n {
                    used[v.reg as usize] = true;
                }
            }
        }
        used
    }

    /// Reverse liveness pass dropping unreachable ops and renumbering live registers densely.
    pub fn remove_dead(&mut self) {
        let n = self.vars as usize;
        let mut live = vec![false; n + self.ops.len()];
        if self.out.reg != u32::MAX {
            live[self.out.reg as usize] = true;
        }
        for i in (0..self.ops.len()).rev() {
            if live[n + i] {
                let (vals, k) = op_operands(self.ops[i]);
                for v in &vals[..k] {
                    if v.reg != u32::MAX {
                        live[v.reg as usize] = true;
                    }
                }
            }
        }
        let mut remap: Vec<u32> = (0..self.vars).collect();
        let mut kept = Vec::with_capacity(self.ops.len());
        let fix = |v: BitmaskVal, map: &[u32]| {
            if v.reg == u32::MAX {
                v
            } else {
                BitmaskVal {
                    reg: map[v.reg as usize],
                    neg: v.neg,
                }
            }
        };
        for (i, &op) in self.ops.iter().enumerate() {
            let new_reg = if live[n + i] {
                kept.push(match op {
                    BitmaskOp::And(x, y) => BitmaskOp::And(fix(x, &remap), fix(y, &remap)),
                    BitmaskOp::Xor(x, y) => BitmaskOp::Xor(fix(x, &remap), fix(y, &remap)),
                    BitmaskOp::Mux(c, x, y) => {
                        BitmaskOp::Mux(fix(c, &remap), fix(x, &remap), fix(y, &remap))
                    }
                });
                self.vars + kept.len() as u32 - 1
            } else {
                u32::MAX
            };
            remap.push(new_reg);
        }
        self.out = fix(self.out, &remap);
        self.ops = kept;
    }

    /// Evaluate branchlessly across 64 candidate chunks (`u64`) using caller-supplied scratch.
    #[inline]
    #[must_use]
    pub fn eval_u64_with_scratch(&self, atoms: &[u64], regs: &mut [u64]) -> u64 {
        if let Some(k) = self.out.is_const() {
            return if k { !0u64 } else { 0u64 };
        }
        let n_vars = self.vars as usize;
        assert!(regs.len() >= n_vars + self.ops.len());
        for (i, slot) in regs.iter_mut().enumerate().take(n_vars) {
            *slot = atoms.get(i).copied().unwrap_or(0);
        }
        #[inline(always)]
        fn rd(regs: &[u64], v: BitmaskVal) -> u64 {
            let r = if v.reg == u32::MAX {
                0u64
            } else {
                regs[v.reg as usize]
            };
            if v.neg { !r } else { r }
        }
        for (idx, &op) in self.ops.iter().enumerate() {
            regs[n_vars + idx] = match op {
                BitmaskOp::And(a, b) => rd(regs, a) & rd(regs, b),
                BitmaskOp::Xor(a, b) => rd(regs, a) ^ rd(regs, b),
                BitmaskOp::Mux(c, t, e) => {
                    let cm = rd(regs, c);
                    (cm & rd(regs, t)) | (!cm & rd(regs, e))
                }
            };
        }
        rd(regs, self.out)
    }

    /// Evaluate branchlessly across 64 candidate chunks (`u64`).
    #[inline]
    #[must_use]
    pub fn eval_u64(&self, atoms: &[u64]) -> u64 {
        let need = self.total_regs();
        if need <= STACK_REGS_U64 {
            let mut stack = [0u64; STACK_REGS_U64];
            self.eval_u64_with_scratch(atoms, &mut stack[..need])
        } else {
            let mut heap = vec![0u64; need];
            self.eval_u64_with_scratch(atoms, &mut heap)
        }
    }

    /// Evaluate branchlessly across 512 candidate chunks (`[u64; 8]` = Fredkin `Lane<8>`).
    #[inline]
    #[must_use]
    pub fn eval_lane8_with_scratch(&self, atoms: &[[u64; 8]], regs: &mut [[u64; 8]]) -> [u64; 8] {
        if let Some(k) = self.out.is_const() {
            return if k { [!0u64; 8] } else { [0u64; 8] };
        }
        let n_vars = self.vars as usize;
        assert!(regs.len() >= n_vars + self.ops.len());
        for (i, slot) in regs.iter_mut().enumerate().take(n_vars) {
            *slot = atoms.get(i).copied().unwrap_or([0u64; 8]);
        }
        #[inline(always)]
        fn rd8(regs: &[[u64; 8]], v: BitmaskVal) -> [u64; 8] {
            let mut r = if v.reg == u32::MAX {
                [0u64; 8]
            } else {
                regs[v.reg as usize]
            };
            if v.neg {
                for w in &mut r {
                    *w = !*w;
                }
            }
            r
        }
        for (idx, &op) in self.ops.iter().enumerate() {
            regs[n_vars + idx] = match op {
                BitmaskOp::And(a, b) => {
                    let (ra, rb) = (rd8(regs, a), rd8(regs, b));
                    core::array::from_fn(|w| ra[w] & rb[w])
                }
                BitmaskOp::Xor(a, b) => {
                    let (ra, rb) = (rd8(regs, a), rd8(regs, b));
                    core::array::from_fn(|w| ra[w] ^ rb[w])
                }
                BitmaskOp::Mux(c, t, e) => {
                    let (rc, rt, re) = (rd8(regs, c), rd8(regs, t), rd8(regs, e));
                    core::array::from_fn(|w| (rc[w] & rt[w]) | (!rc[w] & re[w]))
                }
            };
        }
        rd8(regs, self.out)
    }

    /// Evaluate branchlessly across 512 candidate chunks (`[u64; 8]`).
    #[inline]
    #[must_use]
    pub fn eval_lane8(&self, atoms: &[[u64; 8]]) -> [u64; 8] {
        let need = self.total_regs();
        if need <= STACK_REGS_512 {
            let mut stack = [[0u64; 8]; STACK_REGS_512];
            self.eval_lane8_with_scratch(atoms, &mut stack[..need])
        } else {
            let mut heap = vec![[0u64; 8]; need];
            self.eval_lane8_with_scratch(atoms, &mut heap)
        }
    }
}

/// Deduplicated leaf predicate extracted from a [`QueryAst`], carrying its inherited
/// [`crate::ast::FieldId`] bitmask (`0xFF` = unrestricted across all 8 posting fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryAtom {
    /// Representative leaf [`NodeId`] in the source [`QueryAst`].
    pub node_id: NodeId,
    /// Allowed posting field mask (`FieldId::bit()` intersection from enclosing `AstNode::Field`s).
    pub field_mask: u8,
}

/// Compiled 64/512-way Boolean register tape for a [`QueryAst`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AstBitmaskTape {
    atoms: Vec<QueryAtom>,
    live_atoms: Vec<bool>,
    tape: BitmaskTape,
}

impl AstBitmaskTape {
    /// Compile `ast` iteratively into a deduplicated, dead-code-eliminated [`AstBitmaskTape`].
    ///
    /// - Empty ASTs (`ast.is_empty()`) compile to constant `false`.
    /// - Nested disjoint `AstNode::Field` wrappers (`Field(Code, Field(Title, x))`) intersect
    ///   their field bits to `0` and fold immediately to constant `false`.
    /// - Duplicate leaf nodes with identical `AstNode` content and `field_mask` share one input
    ///   register slot so `A ∧ ¬A` and `A ∨ ¬A` simplify at compile time.
    #[must_use]
    pub fn from_query_ast(ast: &QueryAst) -> Self {
        let mut dag = IteDag::new();
        if ast.is_empty() {
            let tape = BitmaskTape::from_ite_dag(&dag, IteDag::FALSE_ID, 0);
            return Self {
                atoms: Vec::new(),
                live_atoms: Vec::new(),
                tape,
            };
        }

        let mut atoms: Vec<QueryAtom> = Vec::new();
        // Memoized `(NodeId, field_mask) -> IteTermId` so DAG-shaped `QueryAst`s and repeated walks
        // stay strictly `O(nodes)`.
        let mut memo: BTreeMap<(NodeId, u8), IteTermId> = BTreeMap::new();
        let mut stack: Vec<(NodeId, u8, bool)> = vec![(ast.root, ALL_FIELDS_MASK, false)];

        while let Some((id, fmask, expanded)) = stack.pop() {
            if memo.contains_key(&(id, fmask)) {
                continue;
            }
            if id == NO_NODE || fmask == 0 {
                memo.insert((id, fmask), IteDag::FALSE_ID);
                continue;
            }
            let Some(node) = ast.get(id) else {
                memo.insert((id, fmask), IteDag::FALSE_ID);
                continue;
            };

            match node {
                AstNode::Field { field, child } => {
                    let sub_mask = fmask & field.bit();
                    if sub_mask == 0 {
                        memo.insert((id, fmask), IteDag::FALSE_ID);
                    } else if expanded {
                        let t = memo
                            .get(&(*child, sub_mask))
                            .copied()
                            .unwrap_or(IteDag::FALSE_ID);
                        memo.insert((id, fmask), t);
                    } else {
                        stack.push((id, fmask, true));
                        stack.push((*child, sub_mask, false));
                    }
                }
                AstNode::Bool { op, lhs, rhs } => {
                    if expanded {
                        let tl = memo
                            .get(&(*lhs, fmask))
                            .copied()
                            .unwrap_or(IteDag::FALSE_ID);
                        let term = match op {
                            BoolOp::Not => dag.not(tl),
                            BoolOp::And => {
                                let tr = memo
                                    .get(&(*rhs, fmask))
                                    .copied()
                                    .unwrap_or(IteDag::FALSE_ID);
                                dag.and(tl, tr)
                            }
                            BoolOp::Or => {
                                let tr = memo
                                    .get(&(*rhs, fmask))
                                    .copied()
                                    .unwrap_or(IteDag::FALSE_ID);
                                dag.or(tl, tr)
                            }
                        };
                        memo.insert((id, fmask), term);
                    } else {
                        stack.push((id, fmask, true));
                        if *op != BoolOp::Not {
                            stack.push((*rhs, fmask, false));
                        }
                        stack.push((*lhs, fmask, false));
                    }
                }
                leaf => {
                    let slot = match atoms.iter().position(|qa| {
                        qa.field_mask == fmask
                            && ast.get(qa.node_id).is_some_and(|prev| prev == leaf)
                    }) {
                        Some(idx) => idx as u32,
                        None => {
                            let idx = atoms.len() as u32;
                            atoms.push(QueryAtom {
                                node_id: id,
                                field_mask: fmask,
                            });
                            idx
                        }
                    };
                    let term = dag.var(slot);
                    memo.insert((id, fmask), term);
                }
            }
        }

        let root_term = memo
            .get(&(ast.root, ALL_FIELDS_MASK))
            .copied()
            .unwrap_or(IteDag::FALSE_ID);
        let tape = BitmaskTape::from_ite_dag(&dag, root_term, atoms.len() as u32);
        let live_atoms = tape.live_input_vars();
        Self {
            atoms,
            live_atoms,
            tape,
        }
    }

    /// Deduplicated leaf atoms (`0..atoms.len()`) referenced before dead-code elimination.
    #[inline]
    #[must_use]
    pub fn atoms(&self) -> &[QueryAtom] {
        &self.atoms
    }

    /// Boolean mask indicating which slots in [`Self::atoms`] survive dead-code elimination.
    #[inline]
    #[must_use]
    pub fn live_atoms(&self) -> &[bool] {
        &self.live_atoms
    }

    /// Underlying register program.
    #[inline]
    #[must_use]
    pub fn tape(&self) -> &BitmaskTape {
        &self.tape
    }

    /// Constant outcome (`Some(true)` / `Some(false)`) when the whole query folded at compile time.
    #[inline]
    #[must_use]
    pub const fn is_const(&self) -> Option<bool> {
        self.tape.out.is_const()
    }

    /// Evaluate across 64 candidate chunks (`u64`) given per-atom bitmasks.
    #[inline]
    #[must_use]
    pub fn eval_u64(&self, atom_masks: &[u64]) -> u64 {
        self.tape.eval_u64(atom_masks)
    }

    /// Evaluate across 512 candidate chunks (`[u64; 8]`) given per-atom 512-bit masks.
    #[inline]
    #[must_use]
    pub fn eval_lane8(&self, atom_masks: &[[u64; 8]]) -> [u64; 8] {
        self.tape.eval_lane8(atom_masks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arena::InlineBytes;
    use crate::ast::FieldId;

    fn lit(ast: &mut QueryAst, s: &[u8]) -> NodeId {
        let mut b = InlineBytes::<128>::new();
        b.push_bytes(s);
        ast.push(AstNode::Literal {
            bytes: b,
            case_sensitive: false,
        })
    }

    #[test]
    fn duplicate_leaves_cse_and_contradictions_fold_to_constant_false() {
        let mut ast = QueryAst::new();
        let a1 = lit(&mut ast, b"fredkin");
        let a2 = lit(&mut ast, b"fredkin"); // Distinct NodeId, identical leaf!
        let not_a2 = ast.push(AstNode::Bool {
            op: BoolOp::Not,
            lhs: a2,
            rhs: NO_NODE,
        });
        let root = ast.push(AstNode::Bool {
            op: BoolOp::And,
            lhs: a1,
            rhs: not_a2,
        });
        ast.set_root(root);

        let compiled = ast.compile_bitmask_tape();
        assert_eq!(compiled.atoms().len(), 1);
        assert_eq!(compiled.live_atoms(), &[false]);
        assert_eq!(compiled.is_const(), Some(false));
        assert_eq!(compiled.eval_u64(&[!0u64]), 0u64);
    }

    #[test]
    fn nested_disjoint_fields_fold_to_false_while_compound_boolean_matches_truth_table() {
        let mut ast = QueryAst::new();
        let a = lit(&mut ast, b"alpha");
        let b = lit(&mut ast, b"beta");
        let c = lit(&mut ast, b"gamma");
        let d = lit(&mut ast, b"dead");

        // Disjoint nested field `Field(Code, Field(Title, d))` must fold to FALSE and leave `d` dead!
        let f_inner = ast.push(AstNode::Field {
            field: FieldId::Title,
            child: d,
        });
        let f_disjoint = ast.push(AstNode::Field {
            field: FieldId::Code,
            child: f_inner,
        });

        let code_a = ast.push(AstNode::Field {
            field: FieldId::Code,
            child: a,
        });
        let not_b = ast.push(AstNode::Bool {
            op: BoolOp::Not,
            lhs: b,
            rhs: NO_NODE,
        });
        let lhs = ast.push(AstNode::Bool {
            op: BoolOp::Or,
            lhs: code_a,
            rhs: f_disjoint,
        });
        let rhs = ast.push(AstNode::Bool {
            op: BoolOp::Or,
            lhs: not_b,
            rhs: c,
        });
        let root = ast.push(AstNode::Bool {
            op: BoolOp::And,
            lhs,
            rhs,
        });
        ast.set_root(root);

        let compiled = ast.compile_bitmask_tape();
        assert_eq!(compiled.atoms().len(), 3);
        assert_eq!(compiled.atoms()[0].field_mask, FieldId::Code.bit());
        assert_eq!(compiled.live_atoms(), &[true, true, true]);

        let mut masks64 = [0u64; 3];
        let mut expected64 = 0u64;
        for lane in 0..64u32 {
            let ba = (lane & 1) != 0;
            let bb = ((lane >> 1) & 1) != 0;
            let bc = ((lane >> 2) & 1) != 0;
            if ba {
                masks64[0] |= 1u64 << lane;
            }
            if bb {
                masks64[1] |= 1u64 << lane;
            }
            if bc {
                masks64[2] |= 1u64 << lane;
            }
            if ba && (!bb || bc) {
                expected64 |= 1u64 << lane;
            }
        }
        assert_eq!(compiled.eval_u64(&masks64), expected64);
        let masks512: [[u64; 8]; 3] = core::array::from_fn(|i| [masks64[i]; 8]);
        assert_eq!(compiled.eval_lane8(&masks512), [expected64; 8]);
    }

    #[test]
    fn iterative_lowering_survives_thousand_deep_not_chain() {
        let mut ast = QueryAst::new();
        let mut cur = lit(&mut ast, b"deep");
        for _ in 0..1000 {
            cur = ast.push(AstNode::Bool {
                op: BoolOp::Not,
                lhs: cur,
                rhs: NO_NODE,
            });
        }
        ast.set_root(cur);
        let compiled = ast.compile_bitmask_tape();
        // 1000 (even) negations collapse to identity `Var(0)` with 0 ops!
        assert_eq!(compiled.tape().ops.len(), 0);
        assert_eq!(
            compiled.eval_u64(&[0xDEAD_BEEF_CAFE_BABEu64]),
            0xDEAD_BEEF_CAFE_BABEu64
        );
    }
}
