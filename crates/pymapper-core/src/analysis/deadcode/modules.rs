//! Module levels (PM404): propagation over package/module nodes (see the module docs of
//! `deadcode`).

use super::prop::{Expand, Levels};
use super::{Why, level};
use crate::graph::{CallFilter, ModuleGraph, import_graph, module_call_graph};
use crate::index::{Index, NodeId, NodeKind};
use crate::reach::{RootSet, root_kind};
use crate::resolve::{Confidence, Imports, Reason, ResolvedCalls};

const IMPORTED: u8 = 1;
const TEST_IMPORTER: u8 = 2;

/// Module names (last segment) of files that tools run directly: build scripts, task runners,
/// web server entry modules, Sphinx configuration.
pub const SCRIPT_NAMES: &[&[u8]] =
    &[b"setup", b"manage", b"noxfile", b"fabfile", b"tasks", b"dodo", b"pavement", b"wsgi", b"asgi", b"conftest", b"conf"];

/// Levels of every package/module node.
#[derive(Clone, Debug, Default)]
pub(super) struct ModuleLevels {
    /// Package/module nodes, ascending (local ids).
    nodes: Vec<NodeId>,
    level: Vec<u8>,
    why: Vec<u8>,
    /// See [`Levels::origin`].
    origin: Vec<u32>,
    /// Other modules importing it, distinguishing excluded test importers.
    imported: Vec<u8>,
}

impl ModuleLevels {
    #[inline]
    pub fn local(&self, v: NodeId) -> Option<usize> {
        self.nodes.binary_search(&v).ok()
    }

    pub fn level(&self, v: NodeId) -> Option<u8> {
        self.local(v).map(|i| self.level[i])
    }

    pub fn why(&self, v: NodeId) -> Option<Why> {
        self.local(v).map(|i| Why::from_u8(self.why[i]))
    }

    pub fn origin(&self, v: NodeId) -> Option<Why> {
        self.local(v).map(|i| Why::from_u8(self.why[self.origin[i] as usize]))
    }

    /// Whether another module has an import edge to `v` (from live or unused code).
    pub fn imported(&self, v: NodeId) -> bool {
        self.local(v).is_some_and(|i| self.imported[i] & IMPORTED != 0)
    }

    pub fn test_importer(&self, v: NodeId) -> bool {
        self.local(v).is_some_and(|i| self.imported[i] & TEST_IMPORTER != 0)
    }

    /// Divides the level of module `v` by `div` when it is below [`level::LIVE`] and above 0;
    /// returns whether it changed.
    pub fn lower(&mut self, v: NodeId, div: u8) -> bool {
        match self.local(v) {
            Some(i) if self.level[i] < level::LIVE && self.level[i] > 0 => {
                self.level[i] /= div;
                true
            }
            _ => false,
        }
    }

    pub fn heap_bytes(&self) -> usize {
        self.nodes.capacity() * 4 + self.level.capacity() + self.why.capacity() + self.origin.capacity() * 4 + self.imported.capacity()
    }
}

/// The module graph: imports, lifted calls, parent packages.
pub(super) struct ModGraph<'a> {
    ix: &'a Index,
    excluded: &'a [bool],
    pub(super) imports: ModuleGraph,
    calls: ModuleGraph,
}

impl ModGraph<'_> {
    #[inline]
    fn excluded(&self, m: u32) -> bool {
        !self.excluded.is_empty() && self.ix.file(self.imports.node(m)).is_some_and(|f| self.excluded[f as usize])
    }
}

impl Expand for ModGraph<'_> {
    fn expand(&self, lv: &mut Levels, m: u32, l: u8) {
        if self.excluded(m) {
            return;
        }
        let o = lv.origin[m as usize];
        for &w in self.imports.graph().succ(m) {
            lv.step(w, l, level::LIVE, Why::Import, o);
        }
        let fwd = self.calls.graph().forward();
        let labels = fwd.neighbour_labels(m);
        for (i, &w) in fwd.neighbours(m).iter().enumerate() {
            if labels[i] <= Confidence::Likely as u8 {
                lv.step(w, l, level::LIVE, Why::Call, o);
            } else {
                lv.step(w, l, level::POSSIBLE, Why::PossibleCall, o);
            }
        }
        if let Some(p) = self.ix.parent(self.imports.node(m))
            && let Some(lp) = self.imports.local(p)
        {
            lv.step(lp, l, level::LIVE, Why::Submodule, o);
        }
    }
}

/// Module propagation state between the two phases.
pub(super) struct ModuleProp<'a> {
    pub g: ModGraph<'a>,
    pub lv: Levels,
}

impl<'a> ModuleProp<'a> {
    /// Builds the graphs and seeds the roots (see the module docs of `deadcode`), then runs
    /// the first phase. `included(f)`: the file's roots count.
    pub fn new(ix: &'a Index, imp: &Imports, calls: &ResolvedCalls, roots: &RootSet, included: &[bool], excluded: &'a [bool]) -> ModuleProp<'a> {
        let imports = import_graph(ix, imp, 0);
        let mcalls = module_call_graph(ix, calls, CallFilter::default().without(Reason::Override));
        let g = ModGraph { ix, excluded, imports, calls: mcalls };
        let mut lv = Levels::new(g.imports.len());
        let module_of = |v: NodeId| -> Option<u32> {
            let m = match ix.kind(v) {
                NodeKind::Package | NodeKind::Module => v,
                NodeKind::Distribution => return None,
                _ => ix.file_node(ix.file(v)?),
            };
            g.imports.local(m)
        };
        for v in roots.iter() {
            if roots.kind(v) & !root_kind::MODULE != 0
                && let Some(m) = module_of(v)
            {
                lv.raise(m, level::LIVE, Why::Root);
            }
        }
        for (i, &v) in g.imports.nodes().iter().enumerate() {
            let Some(f) = ix.file(v) else { continue };
            if !included[f as usize] || ix.kind(v) != NodeKind::Module {
                continue;
            }
            if SCRIPT_NAMES.contains(&ix.name(v)) {
                lv.raise(i as u32, level::LIVE, Why::Root);
            } else if ix.parent(v).is_none_or(|p| ix.kind(p) == NodeKind::Distribution || ix.file(p).is_none()) {
                lv.raise(i as u32, level::SCRIPT_LIKE, Why::ScriptLike);
            }
        }
        lv.run(&g);
        ModuleProp { g, lv }
    }

    /// An inferred scan is a possible module load, not evidence that all
    /// definitions in the directory are reachable. Never walk extra files.
    pub fn plugin_scans(&mut self, ix: &Index, imp: &Imports, units: &crate::roots::ProjectUnits,
                        modes: &crate::reach::FileModes, included: &[bool], live: &[u8]) {
        use std::os::unix::ffi::OsStrExt;
        use crate::analysis::testfiles::is_test_file;
        use crate::extract::facts::{DECL_PLUGIN_DIR, DECL_PLUGIN_TREE, DECL_PLUGIN_PACKAGE, DECL_PLUGIN_SUBPACKAGES, DECL_PLUGIN_SIBLINGS, DECL_PLUGIN_PREFIX};
        use crate::intern::FxHashSet;
        use crate::resolve::Global;

        let mut direct = FxHashSet::default();
        let mut recursive = FxHashSet::default();
        let mut siblings = FxHashSet::default();
        let d = &ix.facts().decls;
        for f in 0..ix.file_count() {
            if !included[f as usize] {
                continue;
            }
            let rows = ix.file_facts(f).decls.range();
            for row in rows.clone() {
                let kind = d.kind[row];
                if !matches!(kind, DECL_PLUGIN_DIR | DECL_PLUGIN_TREE | DECL_PLUGIN_PACKAGE | DECL_PLUGIN_SUBPACKAGES | DECL_PLUGIN_SIBLINGS) {
                    continue;
                }
                let scope = d.scope[row];
                if scope == 0 && self.level(ix.file_node(f)).unwrap_or(0) == 0
                    || live[ix.def_node(f, scope) as usize] != level::LIVE
                {
                    continue;
                }
                if kind == DECL_PLUGIN_SIBLINGS {
                    let m = ix.file_node(f);
                    if !is_test_file(ix, f) && (ix.kind(m) == NodeKind::Package || ix.parent(m).is_some_and(|p| ix.kind(p) == NodeKind::Package))
                        && let Some(parent) = ix.file_path(f).parent()
                    {
                        siblings.insert(parent);
                    }
                    continue;
                }
                let dir = if matches!(kind, DECL_PLUGIN_PACKAGE | DECL_PLUGIN_SUBPACKAGES) {
                    let Some(Global::Module(pkg)) = imp.global(ix, f, d.name[row]) else { continue };
                    if ix.kind(pkg) != NodeKind::Package { continue; }
                    let Some(file) = ix.file(pkg) else { continue };
                    if row + 1 < rows.end && d.kind[row + 1] == DECL_PLUGIN_PREFIX && d.name[row + 1] != ix.file_module(file) {
                        continue;
                    }
                    let Some(directory) = ix.file_path(file).parent() else { continue };
                    directory.to_path_buf()
                } else {
                    let root = units.dir(modes.unit(f));
                    let path = std::ffi::OsStr::from_bytes(ix.str(d.name[row]));
                    let dir = crate::config::normalize(&root.join(path));
                    if !dir.starts_with(root) || dir == root { continue; }
                    dir
                };
                if matches!(kind, DECL_PLUGIN_TREE | DECL_PLUGIN_SUBPACKAGES) {
                    recursive.insert(dir);
                } else {
                    direct.insert(dir);
                }
            }
        }
        if direct.is_empty() && recursive.is_empty() && siblings.is_empty() {
            return;
        }
        for f in 0..ix.file_count() {
            if !included[f as usize] { continue; }
            let Some(parent) = ix.file_path(f).parent() else { continue };
            if direct.contains(parent) || (!recursive.is_empty() && parent.ancestors().any(|p| recursive.contains(p)))
                || (siblings.contains(parent) && ix.file_path(f).extension().is_some_and(|e| e == "py") && !is_test_file(ix, f))
            {
                self.raise(ix.file_node(f), level::DYNAMIC, Why::Dynamic);
            }
        }
    }

    /// Level of module node `v` (`None` if `v` is not a package/module).
    pub fn level(&self, v: NodeId) -> Option<u8> {
        self.g.imports.local(v).map(|i| self.lv.level[i as usize])
    }

    /// Raises module node `v` to `l` (call [`ModuleProp::finish`] or `lv.run` afterwards).
    /// False (and nothing done) when `v` is not in the module graph.
    pub fn raise(&mut self, v: NodeId, l: u8, why: Why) -> bool {
        match self.g.imports.local(v) {
            Some(i) => {
                self.lv.raise(i, l, why);
                true
            }
            None => false,
        }
    }

    /// Runs the propagation to completion and returns the levels.
    pub fn finish(mut self) -> (ModuleLevels, u64) {
        self.lv.run(&self.g);
        let nodes = self.g.imports.nodes().to_vec();
        let g = self.g.imports.graph();
        let imported = (0..nodes.len() as u32).map(|m| {
            let mut flags = 0;
            for &w in g.pred(m) {
                if w != m {
                    flags |= if self.g.excluded(w) { TEST_IMPORTER } else { IMPORTED };
                    if self.g.excluded.is_empty() || flags == (IMPORTED | TEST_IMPORTER) {
                        break;
                    }
                }
            }
            flags
        }).collect();
        (ModuleLevels { nodes, level: self.lv.level, why: self.lv.why, origin: self.lv.origin, imported }, self.lv.expansions)
    }
}
