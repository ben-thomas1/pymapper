//! Program summary: counts per origin, resolution rates, cycles and top hotspots.
//!
//! One pass over the nodes and files (counts), the resolution statistics already kept by
//! [`Imports`](crate::resolve::Imports) and [`ResolvedCalls`](crate::resolve::ResolvedCalls),
//! the SCCs of the cycle import graph (shared with [`Query::import_cycles`]) and bounded heaps
//! for the rankings. O(V + E), no allocation per node.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::{Query, edge};
use crate::analysis::hotspot::{Metric, top_functions};
use crate::analysis::testfiles;
use crate::index::{FileId, NodeId, NodeKind, NONE};
use crate::resolve::{Confidence, ImportStatus};
use crate::roots::Origin;

/// Options of [`Query::summary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SummaryOptions {
    /// Entries per ranking.
    pub top: usize,
    /// Rank only first-party code (counts always cover every origin).
    pub first_party_only: bool,
    /// Rank test code too.
    pub include_tests: bool,
    /// Include generated files for an explicit path query.
    pub include_generated: bool,
}

impl Default for SummaryOptions {
    fn default() -> Self {
        SummaryOptions { top: 10, first_party_only: true, include_tests: false, include_generated: false }
    }
}

/// Counts of one origin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OriginCounts {
    pub files: u32,
    pub lines: u64,
    /// Packages, namespace packages included.
    pub packages: u32,
    pub modules: u32,
    pub classes: u32,
    pub functions: u32,
}

/// One ranked node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ranked {
    pub node: NodeId,
    pub value: u32,
}

/// Disjoint groups of callers or callees. A dispatch link is not a call site.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CallCounts {
    pub certain: u32,
    pub likely: u32,
    pub possible: u32,
    pub dispatch_only: u32,
}

impl CallCounts {
    pub fn resolved(self) -> u32 {
        self.certain + self.likely
    }

    /// A missing call confidence denotes a link reachable only through dispatch.
    pub fn record(&mut self, call: Option<Confidence>) {
        match call {
            Some(Confidence::Certain) => self.certain += 1,
            Some(Confidence::Likely) => self.likely += 1,
            Some(Confidence::Possible) => self.possible += 1,
            Some(Confidence::Unresolved) => {}
            None => self.dispatch_only += 1,
        }
    }
}

/// Result of [`Query::summary`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    /// Indexed by [`Origin`] as `usize` (first-party, third-party, stdlib).
    pub origins: [OriginCounts; 3],
    pub import_rows: u64,
    /// Counts indexed by [`ImportStatus`]. Every import row has one final status.
    pub import_by_status: [u64; 10],
    /// Unknown external, dynamic, missing and invalid relative imports.
    pub unresolved_imports: u64,
    /// Module import edges.
    pub import_edges: u64,
    pub call_sites: u64,
    /// Call sites per [`Confidence`](crate::resolve::Confidence) of their best edge.
    pub calls_by_conf: [u64; 4],
    /// Distinct (caller, callee) pairs.
    pub call_edges: u64,
    pub pair_counts: CallCounts,
    /// Cyclic components of the cycle import graph and the size of the largest.
    pub import_cycles: u32,
    pub largest_import_cycle: u32,
    /// Functions with the highest cognitive / cyclomatic complexity.
    pub cognitive: Vec<Ranked>,
    pub cyclomatic: Vec<Ranked>,
    /// Classes and functions with the most distinct certain or likely callers.
    pub most_called: Vec<Ranked>,
    /// Packages and modules with the most importing modules.
    pub most_imported: Vec<Ranked>,
}

impl Summary {
    /// Mutually exclusive counts covering all `import_rows`.
    pub fn import_breakdown(&self) -> [(&'static str, u64); 7] {
        use ImportStatus::*;
        let n = |status: ImportStatus| self.import_by_status[status as usize];
        [
            ("loaded", n(Module) + n(Symbol) + n(Variable)),
            ("known_external", n(Stdlib) + n(ThirdParty)),
            ("unknown_external", n(External)),
            ("dynamic", n(Dynamic)),
            ("missing_name", n(MissingName)),
            ("missing_module", n(MissingModule)),
            ("invalid_relative", n(BeyondTop)),
        ]
    }
}

/// Bounded top-k by (value desc, node asc).
struct TopK {
    k: usize,
    heap: BinaryHeap<Reverse<(u32, Reverse<NodeId>)>>,
}

impl TopK {
    fn new(k: usize) -> TopK {
        TopK { k, heap: BinaryHeap::with_capacity(k + 1) }
    }

    #[inline]
    fn push(&mut self, node: NodeId, value: u32) {
        if self.k == 0 || value == 0 {
            return;
        }
        let item = Reverse((value, Reverse(node)));
        if self.heap.len() < self.k {
            self.heap.push(item);
        } else if let Some(mut weakest) = self.heap.peek_mut()
            && item < *weakest
        {
            *weakest = item;
        }
    }

    fn into_vec(self) -> Vec<Ranked> {
        self.heap.into_sorted_vec().into_iter().map(|Reverse((value, Reverse(node)))| Ranked { node, value }).collect()
    }
}

impl Query<'_> {
    /// Direct callers of this node. Keep real calls when an override connects
    /// the same pair, and exclude recursion just as a caller walk does.
    pub fn caller_counts(&self, target: NodeId) -> CallCounts {
        let g = self.call_graph().reverse();
        let mut counts = CallCounts::default();
        for (&v, &l) in g.neighbours(target).iter().zip(g.neighbour_labels(target)) {
            if v != target {
                counts.record(edge(l, false).map(|(c, _)| c));
            }
        }
        counts
    }

    /// Summary of the whole program (see [`Summary`]).
    pub fn summary(&self, opts: &SummaryOptions) -> Summary {
        self.summary_where(opts, |_| true)
    }

    /// [`Query::summary`] with rankings restricted to the files `keep` accepts (counts still
    /// cover the whole program). Namespace packages rank if a file below them is eligible.
    pub fn summary_where(&self, opts: &SummaryOptions, keep: impl Fn(FileId) -> bool) -> Summary {
        let ix = self.ix;
        let mut s = Summary::default();
        // Check file eligibility once, including permissions for generated markers.
        let mut eligible = Vec::with_capacity(ix.file_count() as usize);
        for f in 0..ix.file_count() {
            let c = &mut s.origins[ix.file_origin(f) as usize];
            c.files += 1;
            c.lines += u64::from(ix.file_facts(f).lines);
            eligible.push(opts.top > 0 && (!opts.first_party_only || ix.file_origin(f) == Origin::FirstParty)
                && keep(f) && (opts.include_tests || !testfiles::is_test_file(ix, f))
                && (opts.include_generated || !crate::rules::skip_generated(ix, f, &[])));
        }
        // Origin of every distribution node, sorted by node (distributions precede their
        // subtree in pre-order).
        let mut dists: Vec<(NodeId, Origin)> =
            ix.groups().iter().enumerate().map(|(g, gr)| (ix.group_node(g as u32), gr.origin)).collect();
        dists.sort_unstable_by_key(|d| d.0);
        let rankable = |f: FileId| eligible[f as usize];
        let top = opts.top.min(ix.node_count() as usize);
        let mut called = TopK::new(top);
        let mut origin = Origin::FirstParty;
        let mut next_dist = 0;
        for v in 0..ix.node_count() {
            let kind = ix.kind(v);
            if kind == NodeKind::Distribution {
                while next_dist < dists.len() && dists[next_dist].0 <= v {
                    origin = dists[next_dist].1;
                    next_dist += 1;
                }
                continue;
            }
            let c = &mut s.origins[origin as usize];
            match kind {
                NodeKind::Package => c.packages += 1,
                NodeKind::Module => c.modules += 1,
                NodeKind::Class => c.classes += 1,
                _ => c.functions += 1,
            }
            if top > 0 && kind.is_def() && ix.file(v).is_some_and(rankable) {
                called.push(v, self.caller_counts(v).resolved());
            }
        }
        let ist = self.imp.stats();
        s.import_rows = ist.rows;
        s.import_edges = ist.module_edges;
        s.import_by_status = ist.by_status;
        s.unresolved_imports = s.import_breakdown()[2..].iter().map(|(_, n)| n).sum();
        let cst = self.calls().stats();
        s.call_sites = cst.calls;
        s.calls_by_conf = cst.by_conf;
        s.call_edges = u64::from(self.call_graph().edge_count());
        for &l in self.call_graph().forward().labels() {
            s.pair_counts.record(edge(l, false).map(|(c, _)| c));
        }
        let (cg, scc) = self.cycle_graph();
        for c in 0..scc.count() {
            if scc.is_cyclic(cg.graph(), c) {
                s.import_cycles += 1;
                s.largest_import_cycle = s.largest_import_cycle.max(scc.size(c));
            }
        }
        let to_ranked = |v: Vec<(NodeId, u32)>| v.into_iter().map(|(node, value)| Ranked { node, value }).collect();
        if top == 0 {
            return s;
        }
        s.cognitive = to_ranked(top_functions(ix, Metric::Cognitive, top, rankable));
        s.cyclomatic = to_ranked(top_functions(ix, Metric::Mccabe, top, rankable));
        s.most_called = called.into_vec();
        let mg = self.import_graph();
        let mut imported = TopK::new(top);
        // Module ids are in pre-order. The next eligible file lies inside
        // a namespace exactly when it precedes the end of its subtree.
        let mut next_file = NONE;
        for m in (0..mg.len()).rev() {
            let v = mg.node(m);
            let ok = match ix.file(v) {
                Some(f) if rankable(f) => {
                    next_file = v;
                    true
                }
                Some(_) => false,
                None => next_file < ix.subtree(v).end,
            };
            if ok {
                imported.push(v, mg.graph().reverse().degree(m));
            }
        }
        s.most_imported = imported.into_vec();
        s
    }
}
