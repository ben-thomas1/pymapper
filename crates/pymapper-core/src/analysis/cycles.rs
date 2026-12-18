//! Import cycle analysis (design: Goals, Semantics; rule PM301 `import-cycle`).
//!
//! ```text
//!   Index + Imports ──> module import graph     first-party, runtime files only (no .pyi,
//!                       (import_graph_where)    no shadowed / non-importable files); edges
//!                                               whose rows are all TYPE_CHECKING dropped
//!                   ──> Scc (iterative Tarjan)  one cycle per cyclic component and, where
//!                                               necessary, a second pass over eager edges
//!                   ──> witness per component   BFS through the first member of an eager
//!                                               cycle if available, else the first member
//!                   ──> PM301 per component     at the import that closes the witness
//! ```
//!
//! # Cost class: O(V + E)
//!
//! The graph build is two passes over the module edges of [`Imports`] (no temporary edge
//! list), Tarjan is linear, and the witness searches visit every module and edge of a cyclic
//! component at most once (each component is searched once, from one module). Scratch is one
//! `u32` per module (BFS parents, reset after each search) plus the BFS queue. The filtered
//! SCC pass reuses the graph. Locating witness edges scans each participating file once.
//!
//! # Semantics
//!
//! - Nodes are package/module nodes of the index; an edge `a -> b` exists when a file of `a`
//!   imports `b` (see [`crate::resolve`]: `from pkg import sub` targets the submodule, symbols
//!   target the module they are imported from). Implicit parent-package imports (`import a.b`
//!   also runs `a/__init__`) are not edges, as in import-linter and pylint.
//! - Only edges of first-party files count by default ([`CycleOptions::first_party_only`]).
//!   Stub files (`.pyi`) never run and are skipped; so are shadowed and non-importable files.
//! - An edge is excluded when every import row behind it carries one of
//!   [`CycleOptions::exclude`]'s flags: by default [`res_flags::TYPE_ONLY`] (`if
//!   TYPE_CHECKING:` imports), unless `analysis.type-checking-cycles` is set. Function-level
//!   (lazy) imports still count: they are dependencies even when they do not run at import
//!   time.
//! - A witness starts at the lowest eligible node (deterministic) and is a shortest
//!   cycle through that node (not necessarily the shortest cycle of the component: finding
//!   that is O(V E)). It is rotated to start at the module whose import closes it, so a
//!   finding `a -> b -> c -> a` is located at `a`'s import of `b`.
//!
//! [`call_cycles`] runs the same search on the module-level call graph (no findings: for
//! queries and overlays).

#[cfg(test)]
pub(crate) mod tests;

use std::os::unix::ffi::OsStrExt;

use crate::config::Config;
use crate::extract::facts::import_flags;
use crate::graph::{CallFilter, Graph, ModuleGraph, Scc, import_graph_where, module_call_graph};
use crate::index::{FileId, Index, NONE, NodeId};
use crate::resolve::{Imports, ResolvedCalls, res_flags};
use crate::roots::{FileStatus, Origin};
use crate::rules::codes::IMPORT_CYCLE;
use crate::rules::{self, Arg, Findings, Location, SymbolId};

/// Which import edges the cycle search sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CycleOptions {
    /// An edge is dropped when its preferred site has one of these [`res_flags`]
    /// (`TYPE_ONLY` by default; `0` keeps every edge).
    pub exclude: u8,
    /// Only imports made by first-party files (the default).
    pub first_party_only: bool,
}

impl Default for CycleOptions {
    fn default() -> Self {
        CycleOptions { exclude: res_flags::TYPE_ONLY, first_party_only: true }
    }
}

impl CycleOptions {
    /// Options of `config`: `analysis.type-checking-cycles` keeps type-only edges.
    pub fn from_config(config: &Config) -> CycleOptions {
        let exclude = if config.analysis.type_checking_cycles { 0 } else { res_flags::TYPE_ONLY };
        CycleOptions { exclude, ..CycleOptions::default() }
    }
}

/// The cyclic components of a module graph: members and a witness cycle per component, as
/// index nodes. Components are in topological order of the condensation (importers first).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cycles {
    /// Members of cycle `i`: `members[member_start[i]..member_start[i + 1]]`, ascending.
    members: Vec<NodeId>,
    member_start: Vec<u32>,
    /// Witness of cycle `i`, without repeating its first module at the end.
    witness: Vec<NodeId>,
    witness_start: Vec<u32>,
    /// For import cycles, number of members in at least one eager cycle.
    eager: Vec<u32>,
    /// Modules and edges of the searched graph.
    modules: u32,
    edges: u32,
}

impl Cycles {
    /// Number of cycles (cyclic components).
    #[inline]
    pub fn len(&self) -> usize {
        self.member_start.len().saturating_sub(1)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Modules of cycle `i` (its strongly connected component), ascending.
    #[inline]
    pub fn members(&self, i: usize) -> &[NodeId] {
        &self.members[self.member_start[i] as usize..self.member_start[i + 1] as usize]
    }

    /// A concrete cycle through members of cycle `i`: each module imports (calls) the next,
    /// and the last one the first. A self loop is a one-module witness.
    #[inline]
    pub fn witness(&self, i: usize) -> &[NodeId] {
        &self.witness[self.witness_start[i] as usize..self.witness_start[i + 1] as usize]
    }

    /// Modules in the searched graph.
    #[inline]
    pub fn module_count(&self) -> u32 {
        self.modules
    }

    /// Edges in the searched graph.
    #[inline]
    pub fn edge_count(&self) -> u32 {
        self.edges
    }

    /// Heap bytes (capacity).
    pub fn heap_bytes(&self) -> usize {
        (self.members.capacity() + self.member_start.capacity() + self.witness.capacity() + self.witness_start.capacity()
            + self.eager.capacity()) * 4
    }
}

/// Cyclic components of `g` with a witness each, in local ids (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalCycles {
    pub members: Vec<u32>,
    pub member_start: Vec<u32>,
    pub witness: Vec<u32>,
    pub witness_start: Vec<u32>,
}

/// Finds every cyclic component of `g` and a witness cycle for each. O(V + E).
pub fn find_cycles(g: &Graph) -> LocalCycles {
    find(g, false).0
}

/// Only import graphs have timing labels. Reuse the ordinary components if
/// all edges are eager or there are no cycles to classify.
pub(crate) fn eager_components(g: &Graph, scc: &Scc) -> Option<Scc> {
    (scc.nontrivial().next().is_some() && g.forward().labels().iter().any(|f| f & res_flags::EDGE_ALL != 0))
        .then(|| Scc::excluding(g, res_flags::EDGE_ALL))
}

/// Count distinct members that participate in eager cycles, including cycles
/// disjoint from the selected witness. A symbol-scoped witness stays in scope.
pub(crate) fn preferred_start(members: &[u32], eager: &Scc, eligible: impl Fn(u32) -> bool) -> (u32, Option<u32>) {
    let mut count = 0;
    let mut start = None;
    for &v in members {
        if eager.size(eager.comp(v)) > 1 {
            count += 1;
            if start.is_none() && eligible(v) {
                start = Some(v);
            }
        }
    }
    (count, start)
}

fn find(g: &Graph, imports: bool) -> (LocalCycles, Vec<u32>) {
    let scc = Scc::of(g);
    let eager = if imports { eager_components(g, &scc) } else { None };
    let mut counts = Vec::new();
    let mut out = LocalCycles { member_start: vec![0], witness_start: vec![0], ..LocalCycles::default() };
    // BFS parents (NONE = unvisited), reset after each search through the queue.
    let mut parent: Vec<u32> = Vec::new();
    let mut queue: Vec<u32> = Vec::new();
    for c in 0..scc.count() {
        if !scc.is_cyclic(g, c) {
            continue;
        }
        if parent.is_empty() {
            parent = vec![NONE; g.node_count() as usize];
        }
        let members = scc.members(c);
        out.members.extend_from_slice(members);
        out.member_start.push(out.members.len() as u32);
        let preferred = if imports {
            let (count, start) = preferred_start(members, eager.as_ref().unwrap_or(&scc), |_| true);
            counts.push(count);
            start
        } else {
            None
        };
        witness(g, &scc, preferred.is_some(), preferred.unwrap_or(members[0]), &mut parent, &mut queue, &mut out.witness);
        out.witness_start.push(out.witness.len() as u32);
    }
    (out, counts)
}

/// Appends a shortest cycle through `s` inside component `c`, rotated to start at the node
/// whose edge closes it (`u -> s`): `u, s, ..., parent(u)`.
pub(crate) fn witness(g: &Graph, scc: &Scc, eager: bool, s: u32, parent: &mut [u32], queue: &mut Vec<u32>, out: &mut Vec<u32>) {
    let c = scc.comp(s);
    if g.has_edge(s, s) {
        out.push(s);
        return;
    }
    queue.clear();
    queue.push(s);
    parent[s as usize] = s;
    let mut head = 0;
    let mut closing = NONE;
    'bfs: while head < queue.len() {
        let u = queue[head];
        head += 1;
        let fwd = g.forward();
        for i in fwd.range(u) {
            if eager && fwd.labels()[i] & res_flags::EDGE_ALL != 0 {
                continue;
            }
            let w = fwd.targets()[i];
            if w == s {
                closing = u;
                break 'bfs;
            }
            if parent[w as usize] == NONE && scc.comp(w) == c {
                parent[w as usize] = u;
                queue.push(w);
            }
        }
    }
    // `s` is in a cyclic component without a self loop: some member reaches it back.
    debug_assert!(closing != NONE);
    if closing != NONE {
        // `closing, parent(closing), ..., s` reversed is `s .. closing`; emit `closing` first.
        out.push(closing);
        let base = out.len();
        let mut v = closing;
        while v != s {
            v = parent[v as usize];
            out.push(v);
        }
        out[base..].reverse();
    }
    for &v in queue.iter() {
        parent[v as usize] = NONE;
    }
}

impl Cycles {
    /// Maps local cycles of `mg` to index nodes.
    fn from_local(mg: &ModuleGraph, lc: LocalCycles, eager: Vec<u32>) -> Cycles {
        let LocalCycles { mut members, member_start, mut witness, witness_start } = lc;
        for m in members.iter_mut().chain(witness.iter_mut()) {
            *m = mg.node(*m);
        }
        Cycles { members, member_start, witness, witness_start, eager, modules: mg.len(), edges: mg.graph().edge_count() }
    }
}

/// Whether file `f` contributes import edges to the cycle search: an importable runtime file
/// (not a stub, not shadowed), first-party unless `first_party_only` is off.
pub fn runtime_file(ix: &Index, f: FileId, first_party_only: bool) -> bool {
    matches!(ix.file_status(f), FileStatus::Active | FileStatus::StubShadowed)
        && !(first_party_only && ix.file_origin(f) != Origin::FirstParty)
        && !ix.file_path(f).as_os_str().as_bytes().ends_with(b".pyi")
}

/// The module import graph searched by [`import_cycles`].
pub fn cycle_graph(ix: &Index, imp: &Imports, opts: &CycleOptions) -> ModuleGraph {
    // Once per file rather than per edge (the builder visits every edge twice).
    let keep: Vec<bool> = (0..ix.file_count()).map(|f| runtime_file(ix, f, opts.first_party_only)).collect();
    import_graph_where(ix, imp, opts.exclude, |f| keep[f as usize])
}

/// Import cycles of `ix` (see the module docs). O(V + E).
pub fn import_cycles(ix: &Index, imp: &Imports, opts: &CycleOptions) -> Cycles {
    let mg = cycle_graph(ix, imp, opts);
    let (lc, eager) = find(mg.graph(), true);
    Cycles::from_local(&mg, lc, eager)
}

/// Cycles of the module-level call graph (calls the filter keeps, calls within one module
/// ignored). No findings: for queries and overlays. O(V + E) after call resolution.
pub fn call_cycles(ix: &Index, calls: &ResolvedCalls, filter: CallFilter) -> Cycles {
    let mg = module_call_graph(ix, calls, filter);
    let lc = find_cycles(mg.graph());
    Cycles::from_local(&mg, lc, Vec::new())
}

/// Timing of a particular import site, never a mixture of flags from several rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImportKind {
    TopLevel,
    ClassBody,
    Conditional,
    Try,
    Local,
    Lazy,
    TypeOnly,
}

impl ImportKind {
    pub fn of(ix: &Index, imp: &Imports, row: usize) -> ImportKind {
        let flags = imp.flags(row);
        let imports = &ix.facts().imports;
        if flags & res_flags::TYPE_ONLY != 0 {
            Self::TypeOnly
        } else if imports.flags[row] & import_flags::LAZY != 0 {
            Self::Lazy
        } else if flags & res_flags::LAZY != 0 {
            Self::Local
        } else if flags & res_flags::TRY != 0 {
            Self::Try
        } else if flags & res_flags::CONDITIONAL != 0 {
            Self::Conditional
        } else if imports.scope[row] != 0 {
            Self::ClassBody
        } else {
            Self::TopLevel
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TopLevel => "top-level",
            Self::ClassBody => "class-body",
            Self::Conditional => "conditional",
            Self::Try => "try",
            Self::Local => "function-local",
            Self::Lazy => "lazy",
            Self::TypeOnly => "TYPE_CHECKING",
        }
    }

    pub fn timing(self) -> &'static str {
        match self {
            Self::TopLevel | Self::ClassBody => "eager",
            Self::Conditional | Self::Try => "guarded",
            Self::Local | Self::Lazy => "deferred",
            Self::TypeOnly => "type-only",
        }
    }
}

/// The real row used by one witness edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportSite {
    pub loc: Location,
    pub kind: ImportKind,
}

pub fn import_site(ix: &Index, imp: &Imports, f: FileId, dst: NodeId, exclude: u8) -> Option<ImportSite> {
    let mut best = None;
    let mut priority = u8::MAX;
    for row in ix.file_facts(f).imports.range() {
        let flags = imp.flags(row);
        let rank = res_flags::site_priority(flags);
        if flags & exclude != 0 || rank >= priority || imp.module_node(row) != dst {
            continue;
        }
        best = Some(row);
        priority = rank;
        if rank == 0 {
            break;
        }
    }
    let row = best?;
    let st = &ix.facts().imports;
    let loc = Location::new(rules::FileId(f), st.line[row], st.col[row] + 1);
    Some(ImportSite { loc, kind: ImportKind::of(ix, imp, row) })
}

pub fn import_location(ix: &Index, imp: &Imports, f: FileId, dst: NodeId, exclude: u8) -> Option<Location> {
    import_site(ix, imp, f, dst, exclude).map(|site| site.loc)
}

pub(crate) fn witness_sites<'a>(ix: &'a Index, imp: &'a Imports, w: &'a [NodeId], exclude: u8) -> impl Iterator<Item = ImportSite> + 'a {
    w.iter().enumerate().filter_map(move |(i, &src)| import_site(ix, imp, ix.file(src)?, w[(i + 1) % w.len()], exclude))
}

/// Extra data following the PM301 member list. Does not contribute to baseline identity.
pub struct Details<'a> {
    pub eager_modules: u32,
    edges: &'a [Arg],
}

impl<'a> Details<'a> {
    pub fn from_extra(extra: &'a [Arg], size: u32) -> Option<Details<'a>> {
        let [Arg::U32(eager_modules), edges @ ..] = extra.get(size as usize..)? else { return None };
        Some(Details { eager_modules: *eager_modules, edges })
    }

    pub fn sites(&self) -> impl Iterator<Item = ImportSite> + '_ {
        use ImportKind::*;
        const KINDS: &[ImportKind] = &[TopLevel, ClassBody, Conditional, Try, Local, Lazy, TypeOnly];
        self.edges.as_chunks::<4>().0.iter().filter_map(|a| {
            let [Arg::File(file), Arg::U32(line), Arg::U32(col), Arg::U32(k)] = *a else { return None };
            Some(ImportSite { loc: Location::new(file, line, col), kind: *KINDS.get(k as usize)? })
        })
    }

    pub fn timing(&self) -> &'static str {
        self.sites().map(|s| s.kind).max().map_or("unknown", ImportKind::timing)
    }
}

/// Appends one PM301 finding per cycle of `cycles` to `out`: at the import closing its
/// witness, `import cycle (N modules): a -> b -> ... -> a`, symbol the first module of the
/// witness. The component's members (ascending node order) are the finding's extra arguments
/// (JSON `cycle.members`).
pub fn findings(ix: &Index, imp: &Imports, cycles: &Cycles, opts: &CycleOptions, out: &mut Findings) {
    let mut args: Vec<Arg> = Vec::new();
    let mut extra: Vec<Arg> = Vec::new();
    for i in 0..cycles.len() {
        let w = cycles.witness(i);
        let a = w[0];
        let members = cycles.members(i);
        let size = members.len() as u32;
        args.clear();
        args.extend([Arg::U32(size), Arg::Phrase(u32::from(size != 1))]);
        args.extend(w.iter().map(|&v| Arg::Symbol(SymbolId(v))));
        args.push(Arg::Symbol(SymbolId(a)));
        extra.clear();
        extra.extend(members.iter().map(|&v| Arg::Symbol(SymbolId(v))));
        extra.push(Arg::U32(cycles.eager[i]));
        let mut loc = Location::new(rules::FileId::NONE, 0, 0);
        for (k, site) in witness_sites(ix, imp, w, opts.exclude).enumerate() {
            if k == 0 {
                loc = site.loc;
            }
            extra.extend([Arg::File(site.loc.file), Arg::U32(site.loc.line), Arg::U32(site.loc.col), Arg::U32(site.kind as u32)]);
        }
        debug_assert_eq!(extra.len(), members.len() + 1 + 4 * w.len());
        out.push_ext(IMPORT_CYCLE, loc, loc.line, SymbolId(a), 100, &args, &extra);
    }
}

/// Runs the import cycle analysis and appends its findings to `out`.
pub fn analyse(ix: &Index, imp: &Imports, opts: &CycleOptions, out: &mut Findings) -> Cycles {
    let cycles = import_cycles(ix, imp, opts);
    findings(ix, imp, &cycles, opts, out);
    cycles
}
