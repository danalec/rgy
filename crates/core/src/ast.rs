// SPDX-License-Identifier: AGPL-3.0-only

//! The query AST.
//!
//! The AST is an **arena**, not a tree of boxes: the nodes live in one
//! collection and refer to each other by index. Three reasons, and all three
//! matter:
//!
//! * it is `no_std`-safe without a recursive drop, and a deep query cannot
//!   blow the stack;
//! * an index is four bytes where a pointer is eight, and a query AST for
//!   a long boolean expression is not small;
//! * it is **relocatable**: a query AST can be built in one place, handed
//!   across a boundary, and dropped somewhere else, with no fixups.
//!
//! The storage is a growable `Vec` rather than a fixed-capacity slab. A
//! fixed slab of the AST's node type would be tens of megabytes **on the
//! stack** — the node type carries its text inline — and a query AST grows
//! to the size the query needs, not to the size the format reserves. The
//! fixed slab (`crate::arena::Slab`) is the right structure for a node set
//! whose size is known in advance, such as the ANN graph's.
//!
//! The AST is a *parsed* form, not the plan. The plan (`crate::query::Plan`)
//! says which retrievers run; the AST says what was asked for.

use alloc::vec::Vec;

use crate::arena::{InlineBytes, InlineVec};
use crate::traits::TermId;

/// An index into the AST's node arena.
pub type NodeId = u32;

/// The node id that means "no node".
pub const NO_NODE: NodeId = u32::MAX;

/// How many nodes an AST holds by default.
///
/// The bound is a guard against a query that would build an unbounded
/// tree, not a format limit: the AST is a parsed query, and a query that
/// needs more than this is a query the user did not write.
pub const DEFAULT_MAX_NODES: usize = 4096;

/// How two sub-expressions combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolOp {
    And,
    Or,
    Not,
}

/// Which part of a document a term belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FieldId {
    /// The file's name.
    FileName = 0,
    /// The file's path.
    Path = 1,
    /// The document's title or first heading.
    Title = 2,
    /// The body text.
    Body = 3,
    /// The source code.
    Code = 4,
    /// The document's metadata.
    Metadata = 5,
    /// The OCR text of a scanned page.
    Ocr = 6,
    /// A transcript or subtitle.
    Transcript = 7,
}

impl FieldId {
    /// Every field, in the order of the posting field mask.
    pub const ALL: [FieldId; 8] = [
        Self::FileName,
        Self::Path,
        Self::Title,
        Self::Body,
        Self::Code,
        Self::Metadata,
        Self::Ocr,
        Self::Transcript,
    ];

    /// The bit this field takes in a posting's field mask.
    pub const fn bit(self) -> u8 {
        match self {
            Self::FileName => 1 << 0,
            Self::Path => 1 << 1,
            Self::Title => 1 << 2,
            Self::Body => 1 << 3,
            Self::Code => 1 << 4,
            Self::Metadata => 1 << 5,
            Self::Ocr => 1 << 6,
            Self::Transcript => 1 << 7,
        }
    }

    /// The field a bit names.
    pub fn from_bit(bit: u8) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.bit() == bit)
    }
}

/// One node of the query.
///
/// The variants differ in size: the natural-language one carries the most
/// text. That costs nothing, because the whole AST lives on the heap — a
/// large variant would only matter if the node were on the stack, and it
/// never is.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AstNode {
    /// A literal string, matched exactly or case-insensitively.
    Literal {
        bytes: InlineBytes<128>,
        case_sensitive: bool,
    },
    /// A regular expression.
    Regex {
        pattern: InlineBytes<128>,
        flags: u8,
    },
    /// A bag of terms: the lexical arm.
    Terms(InlineVec<16, TermId>),
    /// A phrase: the terms must appear in this order, adjacently.
    Phrase(InlineVec<16, TermId>),
    /// The combination of two sub-expressions.
    Bool {
        op: BoolOp,
        lhs: NodeId,
        rhs: NodeId,
    },
    /// A sub-expression restricted to one field.
    Field { field: FieldId, child: NodeId },
    /// A natural-language question, with the terms it was reduced to.
    NaturalLanguage {
        text: InlineBytes<256>,
        terms: InlineVec<16, TermId>,
    },
}

/// A parsed query.
#[derive(Debug, Clone)]
pub struct QueryAst {
    /// The node the query starts at.
    pub root: NodeId,
    nodes: Vec<AstNode>,
    max_nodes: usize,
}

impl QueryAst {
    /// An empty AST with the default node bound.
    pub fn new() -> Self {
        Self::with_max_nodes(DEFAULT_MAX_NODES)
    }

    /// An empty AST with a bound of its own.
    pub fn with_max_nodes(max_nodes: usize) -> Self {
        Self {
            root: NO_NODE,
            nodes: Vec::new(),
            max_nodes,
        }
    }

    /// Whether the AST holds no node.
    pub fn is_empty(&self) -> bool {
        self.root == NO_NODE
    }

    /// How many nodes the AST holds.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// The bound on how many nodes the AST may hold.
    pub fn max_nodes(&self) -> usize {
        self.max_nodes
    }

    /// Add a node and return its index.
    ///
    /// A full AST refuses the node rather than growing without bound: the
    /// bound is a guard, and a guard that can be exceeded is not one.
    pub fn push(&mut self, node: AstNode) -> NodeId {
        if self.nodes.len() >= self.max_nodes {
            return NO_NODE;
        }
        self.nodes.push(node);
        (self.nodes.len() - 1) as u32
    }

    /// The node an index names.
    pub fn get(&self, id: NodeId) -> Option<&AstNode> {
        if id == NO_NODE {
            return None;
        }
        self.nodes.get(id as usize)
    }

    /// The node an index names, mutably.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut AstNode> {
        if id == NO_NODE {
            return None;
        }
        self.nodes.get_mut(id as usize)
    }

    /// Set the root.
    pub fn set_root(&mut self, id: NodeId) {
        self.root = id;
    }

    /// Whether an index names a live node.
    pub fn is_live(&self, id: NodeId) -> bool {
        id != NO_NODE && (id as usize) < self.nodes.len()
    }

    /// The nodes, in index order.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &AstNode)> {
        self.nodes.iter().enumerate().map(|(i, n)| (i as u32, n))
    }

    /// How many nodes a walk visits.
    ///
    /// The walk is iterative, so a deep AST cannot blow the stack: the
    /// depth is bounded by the node count, not by the call stack.
    pub fn walk<F: FnMut(NodeId, &AstNode)>(&self, mut visit: F) {
        let mut stack = Vec::new();
        if self.root != NO_NODE {
            stack.push(self.root);
        }
        while let Some(id) = stack.pop() {
            let Some(node) = self.get(id) else {
                continue;
            };
            visit(id, node);
            match node {
                AstNode::Bool { lhs, rhs, .. } => {
                    stack.push(*rhs);
                    stack.push(*lhs);
                }
                AstNode::Field { child, .. } => stack.push(*child),
                _ => {}
            }
        }
    }

    /// The fields the query mentions, as a mask.
    pub fn field_mask(&self) -> u8 {
        let mut mask = 0u8;
        self.walk(|_, node| {
            if let AstNode::Field { field, .. } = node {
                mask |= field.bit();
            }
        });
        mask
    }

    /// Compile this query AST iteratively into a branchless 64/512-way
    /// [`crate::bitmask_tape::AstBitmaskTape`] (`fredkin::lower` free-negation register tape).
    #[must_use]
    pub fn compile_bitmask_tape(&self) -> crate::bitmask_tape::AstBitmaskTape {
        crate::bitmask_tape::AstBitmaskTape::from_query_ast(self)
    }
}

impl Default for QueryAst {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn literal(ast: &mut QueryAst, text: &[u8]) -> NodeId {
        let mut bytes = InlineBytes::<128>::new();
        bytes.push_bytes(text);
        ast.push(AstNode::Literal {
            bytes,
            case_sensitive: false,
        })
    }

    #[test]
    fn an_ast_holds_its_nodes() {
        let mut ast = QueryAst::new();
        assert!(ast.is_empty());
        let a = literal(&mut ast, b"idmap_ad");
        let b = literal(&mut ast, b"samba");
        assert_eq!(ast.len(), 2);
        assert!(ast.is_live(a));
        assert!(ast.is_live(b));
        assert!(!ast.is_live(99));
        assert!(matches!(ast.get(a), Some(AstNode::Literal { .. })));
        assert!(ast.get(NO_NODE).is_none());
    }

    #[test]
    fn a_field_node_masks_its_field() {
        let mut ast = QueryAst::new();
        let child = literal(&mut ast, b"x");
        let field = ast.push(AstNode::Field {
            field: FieldId::Code,
            child,
        });
        ast.set_root(field);
        assert_eq!(ast.field_mask(), FieldId::Code.bit());
    }

    #[test]
    fn a_walk_visits_every_reachable_node() {
        let mut ast = QueryAst::new();
        let a = literal(&mut ast, b"one");
        let b = literal(&mut ast, b"two");
        let c = literal(&mut ast, b"three");
        let ab = ast.push(AstNode::Bool {
            op: BoolOp::And,
            lhs: a,
            rhs: b,
        });
        let abc = ast.push(AstNode::Bool {
            op: BoolOp::Or,
            lhs: ab,
            rhs: c,
        });
        ast.set_root(abc);

        let mut seen = Vec::new();
        ast.walk(|id, _| seen.push(id));
        // Three literals and two boolean nodes: every node is reachable.
        assert_eq!(seen.len(), 5);
        assert!(seen.contains(&a) && seen.contains(&b) && seen.contains(&c));
        assert!(seen.contains(&ab));
    }

    #[test]
    fn a_walk_survives_a_deep_ast() {
        // A thousand-deep chain of `Not` nodes: an iterative walk must not
        // overflow the stack.
        let mut ast = QueryAst::new();
        let mut node = literal(&mut ast, b"deep");
        for _ in 0..1000 {
            node = ast.push(AstNode::Bool {
                op: BoolOp::Not,
                lhs: node,
                rhs: NO_NODE,
            });
        }
        ast.set_root(node);
        let mut count = 0usize;
        ast.walk(|_, _| count += 1);
        assert_eq!(count, 1001);
    }

    #[test]
    fn the_field_bits_match_the_posting_mask() {
        for field in FieldId::ALL {
            assert_eq!(FieldId::from_bit(field.bit()), Some(field));
        }
        assert_eq!(FieldId::from_bit(0), None);
    }

    #[test]
    fn a_full_arena_refuses_rather_than_overwriting() {
        let mut ast = QueryAst::with_max_nodes(8);
        for _ in 0..8 {
            assert_ne!(literal(&mut ast, b"x"), NO_NODE);
        }
        assert_eq!(ast.push(AstNode::Terms(InlineVec::new())), NO_NODE);
        assert_eq!(ast.len(), 8);
        assert_eq!(ast.max_nodes(), 8);
    }

    #[test]
    fn an_ast_is_small_on_the_stack() {
        // The AST's storage is on the heap: an AST must be cheap to hold,
        // because a caller may hold one per query on a stack-constrained
        // thread.
        let ast = QueryAst::new();
        assert!(core::mem::size_of::<QueryAst>() <= 64);
        let _ = ast;
    }

    #[test]
    fn a_long_literal_spills_rather_than_failing() {
        let mut ast = QueryAst::new();
        let long = vec![b'x'; 1000];
        let id = literal(&mut ast, &long);
        assert_ne!(id, NO_NODE);
        match ast.get(id) {
            Some(AstNode::Literal { bytes, .. }) => {
                assert_eq!(bytes.as_slice().len(), 1000);
            }
            _ => panic!("the literal is not there"),
        }
    }
}
