//! Layering contract analysis (design: Goals; rules PM302 `layer-violation`, PM303
//! `forbidden-import`, PM304 `independence-violation`).
//!
//! import-linter-style contracts from `[[contracts]]` ([`Contract`]), checked against every
//! import row of the index:
//!
//! ```text
//!   contracts ──> compile        per contract: module names -> ModId (trie lookups) -> a role
//!                 (compile.rs)   (slot) per module of the module space (nearest listed
//!                                ancestor-or-self), forbidden names that are not loaded,
//!                                ignore-imports patterns
//!             ──> reach          transitive contracts only: reverse multi-source BFS over the
//!                 (reach.rs)     import graph through unlisted modules
//!             ──> check          per file in parallel: rows -> imported module (as the module
//!                                graph sees it) -> role lookups -> findings in file order
//! ```
//!
//! # Semantics
//!
//! - A contract module covers its submodules; a module gets the role of its nearest listed
//!   ancestor-or-self. Imports are checked as the module graph sees them (see
//!   [`Imports::module_node`]): `from pkg import sub` imports `pkg.sub`, a
//!   symbol import imports the module it is imported from.
//! - `layers`: highest layer first. A module of layer `i` importing a module of layer `j < i`
//!   of the same container is a PM302. With `independent-siblings`, importing a sibling of the
//!   same layer is a PM304. With `containers`, each container has its own layers (named
//!   `container.layer`) and imports between containers are not checked.
//! - `forbidden`: a `source` module importing a `forbidden` module is a PM303. Forbidden
//!   modules that are not loaded (third-party, stdlib, excluded files) match unresolved imports by
//!   dotted prefix (`import a.b.c` and `from a.b import c` both match `a.b`).
//! - `independence`: a module of one entry importing a module of another is a PM304.
//! - `allow-type-checking` (default on) exempts `if TYPE_CHECKING:` imports; `ignore-imports`
//!   exempts `importer -> imported` pairs (exact dotted names; `*` one segment, `**` zero or
//!   more), including interior edges of transitive chains. Stub-shadowed `.py` files count; `.pyi` stubs
//!   (they never run), shadowed and non-importable files do not.
//! - `transitive`: also an import of an unlisted module that reaches a violating module
//!   through unlisted modules only, reported at that import with the module reached (chains
//!   through other listed modules are reported where they leave a listed module).
//! - One finding per violating import statement and imported module: rows of one statement
//!   (`from m import a, b`) are reported once.
//!
//! # Cost class: O(V + E)
//!
//! Compilation is O(modules x depth) hash lookups per contract plus one role array (`4`
//! bytes per module, two for `forbidden`). The check reads every import row once (one binary
//! search for the imported module) and costs O(1) per row and contract; files whose module has
//! no source role in any contract are skipped without reading their rows. Transitive
//! contracts share a graph per `allow-type-checking` setting unless they exempt specific
//! edges. Each runs one linear BFS per contract, per container for layers (`4` bytes per
//! module and container, `8` for independence).

mod compile;
mod reach;
#[cfg(test)]
mod tests;

pub use compile::MissingModule;

use rayon::prelude::*;

use compile::{Compiled, ExtName, Kind, NO_ROLE, Space, compile, pattern_matches};
use reach::Reach;

use super::cycles::runtime_file;
use crate::config::Contract;
use crate::graph::{Graph, ModuleGraph, import_graph_where};
use crate::index::{FileId, Index, NONE, NodeKind};
use crate::intern::Sym;
use crate::resolve::{ImportStatus, Imports, ModuleTable};
use crate::rules::codes::{FORBIDDEN_IMPORT, INDEPENDENCE_VIOLATION, LAYER_VIOLATION};
use crate::rules::{self, Arg, Findings, Location, Rule, SymbolId};

/// Files per parallel work unit of the check.
const CHUNK: usize = 256;

/// Outcome of [`analyse`] besides the findings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayersReport {
    /// Contract module names that match nothing (a typo, or code that is not analysed): the
    /// contract silently checks less than written, so callers should warn.
    pub missing: Vec<MissingModule>,
    /// Import rows of files with a source role in some contract.
    pub rows_checked: u64,
    /// Findings emitted.
    pub violations: u64,
    /// Peak heap bytes of the compiled contracts and transitive tables.
    pub heap_bytes: usize,
}

/// Whether the imports of file `f` are checked: importable implementation files (stub-shadowed
/// `.py` files included), never `.pyi` stubs, which do not run (import-linter skips them too,
/// and checking both halves of an `x.py` + `x.pyi` pair would report every violation twice).
#[inline]
pub fn contract_file(ix: &Index, f: FileId) -> bool {
    runtime_file(ix, f, false)
}

/// Checks every contract against the imports of `ix` and appends the findings to `out`, in
/// file order (see the module docs). `contracts` is the config list: findings refer to
/// contracts by their index in it.
pub fn analyse(ix: &Index, imp: &Imports, contracts: &[Contract], out: &mut Findings) -> LayersReport {
    let mut report = LayersReport::default();
    if contracts.is_empty() {
        return report;
    }
    let table = imp.modules();
    let space = Space::build(ix, table);
    let compiled: Vec<Compiled> = contracts
        .iter()
        .enumerate()
        .map(|(i, c)| compile(ix, table, &space, i as u32, c, &mut report.missing))
        .filter(Compiled::any_source)
        .collect();
    if compiled.is_empty() {
        return report;
    }
    // Transitive tables; import graphs shared per exclude mask.
    let mut graphs: [Option<ModuleGraph>; 2] = [None, None];
    let mut cx = Cx { ix, imp, table, space: &space, compiled: &compiled, reach: Vec::with_capacity(compiled.len()) };
    let mut scratch_heap = 0;
    for c in &compiled {
        if !c.transitive {
            cx.reach.push(None);
            continue;
        }
        let (filtered, seeds) = cx.indirect_inputs(c);
        let g = match &filtered {
            Some(g) => {
                scratch_heap = scratch_heap.max(g.heap_bytes());
                g
            }
            None => {
                let slot = usize::from(c.exclude != 0);
                graphs[slot].get_or_insert_with(|| import_graph_where(ix, imp, c.exclude, |f| contract_file(ix, f))).graph()
            }
        };
        cx.reach.push(Some(match c.kind {
            Kind::Layers { .. } => reach::layers(c, g),
            Kind::Independence => reach::independence(c, g),
            Kind::Forbidden => reach::forbidden(c, g, &seeds),
        }));
    }
    let heap = space.nodes.capacity() * 8
        + compiled.iter().map(|c| (c.src.capacity() + c.dst.capacity()) * 4).sum::<usize>()
        + cx.reach.iter().flatten().map(Reach::heap_bytes).sum::<usize>()
        + graphs.iter().flatten().map(ModuleGraph::heap_bytes).sum::<usize>()
        + scratch_heap;
    drop(graphs);
    let files = ix.file_count() as usize;
    let chunks: Vec<(Findings, u64)> = (0..files.div_ceil(CHUNK))
        .into_par_iter()
        .map(|k| {
            let mut sc = Scratch::default();
            let mut buf = Findings::new();
            let mut rows = 0u64;
            for f in k * CHUNK..((k + 1) * CHUNK).min(files) {
                rows += cx.check_file(f as FileId, &mut sc, &mut buf);
            }
            (buf, rows)
        })
        .collect();
    let before = out.len();
    for (mut buf, rows) in chunks {
        report.rows_checked += rows;
        out.append(&mut buf);
    }
    report.violations = (out.len() - before) as u64;
    report.heap_bytes = heap;
    report
}

/// Raw `Sym` naming module `v` (local id) in PM303 messages: the file's dotted module name,
/// else (namespace package) the dotted name if interned, else its last segment.
fn module_name(ix: &Index, table: &ModuleTable, space: &Space, v: u32) -> u32 {
    let node = space.nodes[v as usize];
    if let Some(f) = ix.file(node) {
        return ix.file_module(f).to_raw();
    }
    let m = space.mods[v as usize];
    if m != NONE {
        let mut buf = Vec::new();
        table.dotted(ix, m, &mut buf);
        if let Some(s) = ix.strings().get(&buf) {
            return s.to_raw();
        }
    }
    ix.name_sym(node).to_raw()
}

/// Per-chunk scratch of the check.
#[derive(Default)]
struct Scratch<'a> {
    /// Contracts (indices into the compiled list) in which the current file has a role.
    active: Vec<usize>,
    /// Last finding of each active contract in the current file.
    last: Vec<Option<Last>>,
    /// Dotted names for `ignore-imports` checks.
    importer: Vec<&'a [u8]>,
    imported: Vec<&'a [u8]>,
    path: Vec<Sym>,
}

/// Read-only context of the check.
struct Cx<'a> {
    ix: &'a Index,
    imp: &'a Imports,
    table: &'a ModuleTable,
    space: &'a Space,
    compiled: &'a [Compiled],
    reach: Vec<Option<Reach>>,
}

/// What a violating row imports, for the message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    /// A module (local id).
    Module(u32),
    /// Index into this contract's unloaded targets.
    External(u32),
}

/// The last finding emitted for the current file, to report a statement's rows once.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Last {
    contract: u32,
    rule: Rule,
    line: u32,
    target: Target,
}

impl<'a> Cx<'a> {
    /// An unresolved suffix can name an excluded child even when its parent was loaded.
    /// A resolved symbol or re-export already has a known owner.
    fn edge(&self, c: &Compiled, f: FileId, row: usize, d: u32, sc: &mut Scratch<'a>) -> Option<Target> {
        if !c.ext.is_empty() {
            let status = self.imp.status(row);
            let missing = matches!(status, ImportStatus::MissingName | ImportStatus::MissingModule);
            if (missing || status.is_external()) && self.imp.via(row).is_none()
                && let Some(i) = self.external(f, row, &c.ext, &mut sc.path)
            {
                return Some(Target::External(i));
            }
        }
        (d != NONE).then_some(Target::Module(d))
    }

    /// Match the most specific forbidden prefix. Keep the full import path for exemptions.
    fn external(&self, f: FileId, row: usize, ext: &[ExtName], path: &mut Vec<Sym>) -> Option<u32> {
        let ix = self.ix;
        let st = &ix.facts().imports;
        path.clear();
        if st.level[row] != 0 {
            let node = ix.file_node(f);
            let up = u32::from(st.level[row]) - u32::from(ix.kind(node) == NodeKind::Package);
            let depth = ix.depth(node).checked_sub(up)?;
            path.extend((1..=depth).map(|k| ix.name_sym(ix.ancestor_at(node, k))));
        }
        path.extend_from_slice(ix.file_view(f).import_module(row));
        for (i, e) in ext.iter().enumerate() {
            if path.starts_with(&e.segs) {
                return Some(i as u32);
            }
            // Only extend a `from` import with its final name when it names a banned child.
            if let Some(&name) = st.name[row].as_ref()
                && e.segs.strip_prefix(&path[..]) == Some(&[name][..])
            {
                path.push(name);
                return Some(i as u32);
            }
        }
        None
    }

    /// The shared module graph already handles the type-only filter. Contracts with
    /// edge exemptions need their own graph so no ignored hop can seed a violation.
    fn indirect_inputs(&self, c: &Compiled) -> (Option<Graph>, Vec<(u32, u32)>) {
        let filter = !c.ignore.is_empty();
        let mut seeds = Vec::new();
        if !filter && c.ext.is_empty() {
            return (None, seeds);
        }
        let mut sc = Scratch::default();
        let mut edges = Vec::new();
        for f in 0..self.ix.file_count() {
            if !contract_file(self.ix, f) {
                continue;
            }
            let s = self.space.local(self.ix.file_node(f));
            if s == NONE || c.src[s as usize] != NO_ROLE {
                continue;
            }
            for row in self.ix.file_facts(f).imports.range() {
                if self.imp.flags(row) & c.exclude != 0 {
                    continue;
                }
                let d = if filter { self.space.local(self.imp.module_node(row)) } else { NONE };
                let Some(edge) = self.edge(c, f, row, d, &mut sc) else { continue };
                if edge == Target::Module(s) || self.ignored(c, s, edge, &mut sc) {
                    continue;
                }
                match edge {
                    Target::Module(d) => edges.push((s, d)),
                    Target::External(i) => {
                        seeds.push((s, i));
                        break;
                    }
                }
            }
        }
        (filter.then(|| Graph::from_edges(self.space.len() as u32, &edges)), seeds)
    }

    /// Checks the import rows of file `f`; returns the number of rows read.
    fn check_file(&self, f: FileId, sc: &mut Scratch<'a>, out: &mut Findings) -> u64 {
        let ix = self.ix;
        if !contract_file(ix, f) {
            return 0;
        }
        let src_node = ix.file_node(f);
        let s = self.space.local(src_node);
        if s == NONE {
            return 0;
        }
        sc.active.clear();
        for (i, c) in self.compiled.iter().enumerate() {
            if c.src[s as usize] != NO_ROLE {
                sc.active.push(i);
            }
        }
        if sc.active.is_empty() {
            return 0;
        }
        sc.last.clear();
        sc.last.resize(sc.active.len(), None);
        let st = ix.facts();
        let rows = ix.file_facts(f).imports.range();
        let n = rows.len() as u64;
        for row in rows {
            let d = self.space.local(self.imp.module_node(row));
            let flags = self.imp.flags(row);
            for k in 0..sc.active.len() {
                let ci = sc.active[k];
                let c = &self.compiled[ci];
                if flags & c.exclude != 0 {
                    continue;
                }
                let Some(edge) = self.edge(c, f, row, d, sc) else { continue };
                let Some((rule, target)) = self.violation(ci, s, edge) else { continue };
                let line = st.imports.line[row];
                let now = Last { contract: c.index, rule, line, target };
                if sc.last[k] == Some(now) || self.ignored(c, s, edge, sc) {
                    continue;
                }
                sc.last[k] = Some(now);
                let to = match target {
                    Target::Module(v) if rule == FORBIDDEN_IMPORT => Arg::Name(module_name(ix, self.table, self.space, v)),
                    Target::Module(v) => Arg::Symbol(SymbolId(self.space.nodes[v as usize])),
                    Target::External(i) => Arg::Forbidden(c.ext[i as usize].member),
                };
                let loc = Location::new(rules::FileId(f), line, st.imports.col[row] + 1);
                out.push(rule, loc, SymbolId(src_node), 100, &[Arg::Symbol(SymbolId(src_node)), to, Arg::Contract(c.index)]);
            }
        }
        n
    }

    /// The rule broken by the immediate edge and the target reached.
    fn violation(&self, ci: usize, s: u32, edge: Target) -> Option<(Rule, Target)> {
        let Target::Module(d) = edge else { return Some((FORBIDDEN_IMPORT, edge)) };
        if s == d {
            return None;
        }
        let c = &self.compiled[ci];
        let reach = self.reach[ci].as_ref();
        let ss = c.slots[c.src[s as usize] as usize];
        match c.kind {
            Kind::Layers { siblings, .. } => {
                let dr = c.src[d as usize];
                if dr != NO_ROLE {
                    let ds = c.slots[dr as usize];
                    if ds.group != ss.group {
                        return None;
                    }
                    if ds.layer < ss.layer {
                        return Some((LAYER_VIOLATION, Target::Module(d)));
                    }
                    if siblings && ds.layer == ss.layer && ds.member != ss.member {
                        return Some((INDEPENDENCE_VIOLATION, Target::Module(d)));
                    }
                    return None;
                }
                let h = reach?.layer_hit(ss.group, d);
                (h != NONE && c.slots[c.src[h as usize] as usize].layer < ss.layer)
                    .then_some((LAYER_VIOLATION, Target::Module(h)))
            }
            Kind::Independence => {
                let dr = c.src[d as usize];
                if dr != NO_ROLE {
                    return (c.slots[dr as usize].member != ss.member)
                        .then_some((INDEPENDENCE_VIOLATION, Target::Module(d)));
                }
                let h = reach?.independence_hit(c, d, ss.member);
                (h != NONE).then_some((INDEPENDENCE_VIOLATION, Target::Module(h)))
            }
            Kind::Forbidden => {
                if c.dst[d as usize] != NO_ROLE {
                    return Some((FORBIDDEN_IMPORT, Target::Module(d)));
                }
                if c.src[d as usize] != NO_ROLE {
                    return None;
                }
                reach?.forbidden_hit(d).map(|target| (FORBIDDEN_IMPORT, target))
            }
        }
    }

    fn ignored(&self, c: &Compiled, s: u32, edge: Target, sc: &mut Scratch<'a>) -> bool {
        if c.ignore.is_empty() {
            return false;
        }
        let ix = self.ix;
        let segments = |v: u32| {
            let node = self.space.nodes[v as usize];
            (1..=ix.depth(node)).map(move |k| ix.name(ix.ancestor_at(node, k)))
        };
        sc.importer.clear();
        sc.importer.extend(segments(s));
        sc.imported.clear();
        match edge {
            Target::Module(d) => sc.imported.extend(segments(d)),
            Target::External(_) => sc.imported.extend(sc.path.iter().map(|&s| ix.str(s))),
        }
        c.ignore.iter().any(|p| pattern_matches(&p.importer, &sc.importer) && pattern_matches(&p.imported, &sc.imported))
    }
}
