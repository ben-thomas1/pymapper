//! Widest-path propagation of liveness levels (bucket queue) and the def-level step rules.

use super::{Why, level};
use crate::graph::Graph;
use crate::index::{Index, NodeId, NodeKind};
use crate::intern::FxHashMap;
use crate::resolve::{Confidence, Imports, Reason, ResolvedCalls};

/// Levels 0..=100 and why, per node of some graph, with the pending queue.
pub(super) struct Levels {
    pub level: Vec<u8>,
    pub why: Vec<u8>,
    /// The node that supplied the seed or weakest step on the best path.
    /// Direct evidence points to the node itself.
    pub origin: Vec<u32>,
    /// One stack per level; a node is pushed each time its level rises.
    queue: Vec<Vec<u32>>,
    pub expansions: u64,
}

/// What a node's expansion does: raise its successors (see the module docs of `deadcode`).
pub(super) trait Expand {
    fn expand(&self, lv: &mut Levels, v: u32, l: u8);
}

impl Levels {
    pub fn new(n: u32) -> Levels {
        Levels {
            level: vec![0; n as usize],
            why: vec![Why::Dead as u8; n as usize],
            origin: (0..n).collect(),
            queue: (0..=level::LIVE).map(|_| Vec::new()).collect(),
            expansions: 0,
        }
    }

    /// Raises `v` to level `l` (no-op unless higher), queueing it for expansion; `why` is
    /// also its origin (a seed).
    #[inline]
    pub fn raise(&mut self, v: u32, l: u8, why: Why) {
        self.raise_with(v, l, why, v);
    }

    /// Raises `v` to `l` with an explicit origin.
    #[inline]
    pub fn raise_with(&mut self, v: u32, l: u8, why: Why, origin: u32) {
        let cur = &mut self.level[v as usize];
        if l > *cur {
            *cur = l;
            self.why[v as usize] = why as u8;
            self.origin[v as usize] = origin;
            self.queue[l as usize].push(v);
        }
    }

    /// A step from a source at level `l` with origin `origin`, capped at `cap`: the target
    /// gets `min(l, cap)`, and the cap becomes its origin when it is the binding constraint.
    #[inline]
    pub fn step(&mut self, v: u32, l: u8, cap: u8, why: Why, origin: u32) {
        if cap < l {
            self.raise(v, cap, why);
        } else {
            self.raise_with(v, l, why, origin);
        }
    }

    /// Expands queued nodes, highest level first, until the queue is empty. A node popped at
    /// level `l` has its final level `l` (every step caps the target at the source's level, and
    /// higher levels were all expanded before), so the result is the widest-path level from
    /// the seeds. Stale entries (the node rose since) are skipped. Can be called again after
    /// more seeds are raised: levels only rise.
    pub fn run(&mut self, g: &impl Expand) {
        for l in (1..=level::LIVE).rev() {
            while let Some(v) = self.queue[l as usize].pop() {
                if self.level[v as usize] != l {
                    continue;
                }
                self.expansions += 1;
                g.expand(self, v, l);
            }
        }
    }

    /// Nodes at `level::LIVE`.
    pub fn live_count(&self) -> u64 {
        self.level.iter().filter(|&&l| l == level::LIVE).count() as u64
    }
}

// Parallel edges take the minimum label: a known call is stronger than a
// value reference, which in turn is stronger than a speculative call.
pub(super) const CALL: u8 = 0;
const READ: u8 = 1;
const POSSIBLE: u8 = 2;

/// The def-level graph: calls, overrides, members, siblings and child seeds.
pub(super) struct DefGraph<'a> {
    pub ix: &'a Index,
    /// Test files have no outgoing edges in production-only review.
    pub excluded: &'a [bool],
    pub resolved: &'a ResolvedCalls,
    /// Calls, decorators and mixed value references. The strongest edge wins.
    pub calls: Graph,
    /// Override edges: base method -> overriding method.
    pub over: Graph,
    /// Per node: the [`Why`] of its child seed (0 = none), applied when its parent expands.
    pub seed: Vec<u8>,
    /// Next def in a ring of same-name siblings (only defs that have one).
    pub siblings: FxHashMap<NodeId, NodeId>,
}

impl<'a> DefGraph<'a> {
    /// The call and override graphs of `calls` (seeds and siblings are filled by `seeds`).
    pub fn new(ix: &'a Index, calls: &'a ResolvedCalls, imp: &Imports, fallback: bool, excluded: &'a [bool]) -> DefGraph<'a> {
        let n = ix.node_count();
        let reads = if fallback { calls.value_reads(ix, imp) } else { Vec::new() };
        let edges = calls.edges();
        let cg = Graph::build_labelled(n, || {
            let calls = edges.iter().filter(|e| e.reason != Reason::Override).map(|e| {
                (e.src, e.dst, if e.conf <= Confidence::Likely { CALL } else { POSSIBLE })
            });
            calls.chain(reads.iter().flatten().map(|&(s, d)| (s, d, READ)))
        });
        let over = Graph::build(n, || edges.iter().filter(|e| e.reason == Reason::Override).map(|e| (e.src, e.dst)));
        DefGraph {
            ix,
            excluded,
            resolved: calls,
            calls: cg,
            over,
            seed: vec![0; n as usize],
            siblings: FxHashMap::default(),
        }
    }

    #[inline]
    pub fn excluded(&self, v: NodeId) -> bool {
        !self.excluded.is_empty() && self.ix.file(v).is_some_and(|f| self.excluded[f as usize])
    }

    /// Heap bytes (capacity) of the graphs and seeds.
    pub fn heap_bytes(&self) -> usize {
        self.calls.heap_bytes() + self.over.heap_bytes() + self.seed.capacity() + self.siblings.capacity() * 9
    }
}

impl Expand for DefGraph<'_> {
    fn expand(&self, lv: &mut Levels, v: u32, l: u8) {
        if self.excluded(v) {
            return;
        }
        let ix = self.ix;
        let o = lv.origin[v as usize];
        let fwd = self.calls.forward();
        let labels = fwd.neighbour_labels(v);
        for (i, &w) in fwd.neighbours(v).iter().enumerate() {
            match labels[i] {
                CALL => lv.step(w, l, level::LIVE, Why::Call, o),
                READ => lv.step(w, l, level::LINKED, Why::Value, o),
                _ => lv.step(w, l, level::POSSIBLE, Why::PossibleCall, o),
            }
        }
        let kind = ix.kind(v);
        if kind != NodeKind::Distribution {
            for c in ix.children(v) {
                let s = self.seed[c as usize];
                if s != 0 {
                    let why = Why::from_u8(s);
                    lv.step(c, l, why.seed_strength(), why, o);
                }
            }
        }
        match kind {
            NodeKind::Class => {
                let classes = self.resolved.classes();
                if let Some(c) = classes.id(ix, v) {
                    for &b in classes.bases(c) {
                        lv.step(classes.node(b), l, level::LIVE, Why::Subclass, o);
                    }
                }
                // Methods overriding a live base method are live as far as the class is.
                for m in ix.children(v) {
                    let (mut best, mut best_o) = (0, o);
                    for &b in self.over.pred(m) {
                        if lv.level[b as usize] > best {
                            best = lv.level[b as usize];
                            best_o = lv.origin[b as usize];
                        }
                    }
                    if best > 0 {
                        let origin = if best < l { best_o } else { o };
                        lv.raise_with(m, l.min(best), Why::Override, origin);
                    }
                }
            }
            NodeKind::Function => {
                for &m in self.over.succ(v) {
                    if let Some(c) = ix.parent(m) {
                        let lc = lv.level[c as usize];
                        let origin = if lc < l { lv.origin[c as usize] } else { o };
                        lv.raise_with(m, l.min(lc), Why::Override, origin);
                    }
                }
                for &b in self.over.pred(v) {
                    lv.step(b, l, level::LIVE, Why::Override, o);
                }
            }
            _ => {}
        }
        if kind.is_def()
            && let Some(p) = ix.parent(v)
            && ix.kind(p) == NodeKind::Class
            && lv.level[p as usize] < l
        {
            // A bare method name shared by unrelated classes cannot identify its owner.
            let weak = matches!(
                Why::from_u8(lv.why[o as usize]),
                Why::LinkedSame | Why::Linked | Why::Evidence | Why::TestLinked | Why::TestEvidence | Why::Value
            );
            // Check the source even for a helper reached through that method.
            if !weak || ix.parent(o) != Some(p) || !self.resolved.shared_method(ix.name_sym(o)) {
                lv.step(p, l, level::LIVE, Why::Method, o);
            }
        }
        if let Some(&t) = self.siblings.get(&v) {
            lv.step(t, l, level::LIVE, Why::Sibling, o);
        }
    }
}
