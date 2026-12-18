//! Child seeds and same-name sibling rings of the def graph (see the module docs of `deadcode`).

use super::Why;
use super::prop::DefGraph;
use crate::config::EntrypointMatcher;
use crate::extract::facts::{DECL_GETATTR_PREFIX, DefKind, FileView, def_flags, file_flags, import_flags};
use crate::intern::{FxHashMap, FxHashSet};
use crate::roots::Origin;
use crate::index::{FileId, Index, NONE, NodeId};
use crate::reach::{BitSet, FileModes};
use crate::intern::Sym;
use crate::resolve::{Imports, class_flags, res_flags};

/// Decorators that wrap a function without registering it anywhere: the decorated def is still
/// only live when called. Matched on the last segment of the decorator's dotted name.
pub const WRAPPERS: &[&[u8]] = &[
    b"wraps",
    b"lru_cache",
    b"cache",
    b"cached_property",
    b"total_ordering",
    b"dataclass",
    b"contextmanager",
    b"asynccontextmanager",
    b"final",
    b"deprecated",
    b"no_type_check",
    b"runtime_checkable",
    b"unique",
    b"singledispatch",
    b"singledispatchmethod",
    b"jit",
    b"njit",
];

/// Per-file facts shared by the def and import passes.
pub(super) struct FileInfo {
    /// The file contributes (origin selected, runtime `.py` file).
    pub included: Vec<bool>,
    /// The module namespace is inspected dynamically.
    pub dynamic: Vec<bool>,
    /// Re-exported imports selected by a dictionary key or a configuration path.
    pub referenced_imports: Vec<u32>,
}

/// Interned names the seed pass compares against.
struct Names<'a> {
    cells: &'a BitSet,
    /// Member rules ([`EntrypointMatcher::member`]), when any.
    members: Option<&'a EntrypointMatcher>,
    protocol: Option<Sym>,
    override_: Option<Sym>,
    wrappers: Vec<Sym>,
}

impl<'a> Names<'a> {
    fn new(ix: &Index, members: Option<&'a EntrypointMatcher>, cells: &'a BitSet) -> Names<'a> {
        let g = |s: &[u8]| ix.strings().get(s);
        let mut wrappers: Vec<Sym> = WRAPPERS.iter().filter_map(|w| g(w)).collect();
        wrappers.sort_unstable();
        Names {
            cells,
            members: members.filter(|m| m.has_members()),
            protocol: g(b"Protocol"),
            override_: g(b"override"),
            wrappers,
        }
    }
}

/// Raises `seed` to `why` when that is a stronger seed.
#[inline]
fn put(seed: &mut u8, why: Why) {
    if why.seed_strength() > Why::from_u8(*seed).seed_strength() {
        *seed = why as u8;
    }
}

/// Reused per-file buffers.
#[derive(Default)]
struct Scratch {
    /// Per def row of the file: Protocol class, public.
    marks: Vec<u8>,
    /// `(parent row, name, node)` of the file's defs, for sibling rings.
    named: Vec<(u32, Sym, NodeId)>,
    /// Dotted decorator names being matched.
    buf: Vec<u8>,
}

const PROTOCOL: u8 = 1;
const PUBLIC: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Lookup<'a> {
    prefix: &'a [u8],
    suffix: &'a [u8],
    called: bool,
    test: bool,
    /// The caller supplied the part before an underscore.
    stem: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Forward<'a> {
    /// The first parameter is the receiver. The key has fixed affixes.
    Receiver(Lookup<'a>),
    /// The second parameter supplies the first part of the key.
    Stem,
    /// A method reads the key from a positional parameter.
    Argument(u8),
}

fn lookup(ix: &Index, f: FileId, row: usize) -> (Lookup<'_>, usize) {
    use crate::extract::facts::{DECL_GETATTR_SUFFIX, DECL_LOOKUP_CALL};
    let d = &ix.facts().decls;
    let end = ix.file_facts(f).decls.range().end;
    let mut i = row + 1;
    let mut part = |kind| {
        if i < end && d.kind[i] == kind {
            i += 1;
            ix.str(d.name[i - 1])
        } else {
            &[][..]
        }
    };
    let pattern = Lookup {
        prefix: part(DECL_GETATTR_PREFIX),
        suffix: part(DECL_GETATTR_SUFFIX),
        called: d.kind[row] == DECL_LOOKUP_CALL,
        test: crate::analysis::testfiles::is_test_file(ix, f),
        stem: false,
    };
    (pattern, i)
}

/// A computed attribute applies to its receiver and, for methods, its subclasses.
/// Unknown receivers never turn a name pattern into a project-wide exemption.
fn dynamic_lookups(ix: &Index, imp: &Imports, g: &mut DefGraph<'_>, info: &mut FileInfo) {
    use crate::extract::facts::{DECL_DICT_KEY, DECL_LOOKUP, DECL_LOOKUP_CALL, DECL_LOOKUP_CHAIN, DECL_LOOKUP_KEY, DECL_LOOKUP_STEM, DECL_PASS_BOTH, DECL_PASS_KEY, DECL_SCAN_BASE};
    use crate::resolve::Global;
    let mut lookups: FxHashMap<NodeId, Vec<Lookup<'_>>> = FxHashMap::default();
    let mut helpers: FxHashMap<NodeId, Vec<Forward<'_>>> = FxHashMap::default();
    let d = &ix.facts().decls;
    let classes = g.resolved.classes();
    let included = &info.included;
    g.resolved.lookup_targets(ix, imp, |f, row, owner| {
        if !included[f as usize] {
            return;
        }
        let end = ix.file_facts(f).decls.range().end;
        let i = row + 1;
        if i < end && d.kind[i] == DECL_DICT_KEY {
            if let Some(import) = owner.and_then(|v| ix.file(v)).and_then(|file| imp.global_import(file, d.name[i])) {
                info.referenced_imports.push(import);
            }
            return;
        }
        if i < end && d.kind[i] == DECL_SCAN_BASE {
            let Some(module) = owner else { return };
            let base = imp.global(ix, f, d.name[i]).or_else(|| imp.global(ix, ix.file(module)?, d.name[i]));
            let Some(Global::Def(v)) = base else { return };
            let Some(base) = classes.id(ix, v) else { return };
            for child in ix.children(module) {
                if let Some(c) = classes.id(ix, child) && classes.inherits(c, base) {
                    put(&mut g.seed[child as usize], Why::Dynamic);
                }
            }
            return;
        }
        let (pattern, next) = lookup(ix, f, row);
        // An unconstrained test parameter can denote any attribute. It is
        // not evidence for every method in the production hierarchy.
        if pattern.test && pattern.prefix.is_empty() && pattern.suffix.is_empty() {
            return;
        }
        let mut record = |target| {
            let list = lookups.entry(target).or_default();
            if !list.contains(&pattern) {
                list.push(pattern);
            }
        };
        let params = || ix.file_view(f).params(d.scope[row]).map(|p| ix.facts().params.name[p]);
        let mut helper = |kind| {
            let list = helpers.entry(ix.def_node(f, d.scope[row])).or_default();
            if !list.contains(&kind) {
                list.push(kind);
            }
        };
        if let Some(target) = owner {
            if next < end && d.kind[next] == DECL_LOOKUP_KEY && matches!(ix.str(d.name[row]), b"self" | b"cls")
                && let Some(slot) = params().skip(1).take(8).position(|p| p == d.name[next])
            {
                helper(Forward::Argument(DECL_PASS_KEY + slot as u8));
            }
            record(target);
        } else if matches!(d.kind[row], DECL_LOOKUP | DECL_LOOKUP_CALL) && params().next() == Some(d.name[row]) {
            if pattern.prefix.len().max(pattern.suffix.len()) >= 3 {
                helper(Forward::Receiver(pattern));
            } else if next < end && params().nth(1) == Some(d.name[next]) {
                match d.kind[next] {
                    DECL_LOOKUP_STEM => helper(Forward::Stem),
                    DECL_LOOKUP_KEY => helper(Forward::Argument(DECL_PASS_BOTH)),
                    _ => {}
                }
            }
        } else if d.kind[row] == DECL_LOOKUP_CHAIN && !pattern.test
            && pattern.prefix.len().max(pattern.suffix.len()) >= 3
        {
            // For a delegate such as self.array, consider only classes the
            // caller explicitly imports and references.
            let view = ix.file_view(f);
            for r in ix.file_facts(f).imports.range() {
                if let Some(t) = imp.target(r)
                    && ix.kind(t) == crate::index::NodeKind::Class
                    && view.has_evidence(ix.name(t))
                {
                    record(t);
                }
            }
        }
    });
    if !helpers.is_empty() {
        forward(ix, g, included, &helpers, &mut lookups);
    }
    if lookups.is_empty() {
        return;
    }
    let mut shared = FxHashSet::default();
    for f in 0..ix.file_count() {
        if !included[f as usize] {
            continue;
        }
        let module = ix.file_node(f);
        if let Some(list) = lookups.get(&module) {
            seed_matches(ix, &mut g.seed, module, list, false);
        }
        for c in classes.file_classes(f) {
            for &base in classes.mro(c) {
                if let Some(list) = lookups.get(&classes.node(base)) {
                    seed_matches(ix, &mut g.seed, classes.node(c), list, c != base);
                    // A dispatcher and its implementations can be supplied
                    // by different bases of the same concrete class.
                    if classes.bases(c).len() > 1 {
                        for &mixin in classes.mro(c).iter().skip(1) {
                            if mixin != base && !classes.inherits(base, mixin) && shared.insert((base, mixin)) {
                                seed_matches(ix, &mut g.seed, classes.node(mixin), list, true);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Join only direct positional arguments with a matching lookup in the
/// resolved callee. A spelling alone must not protect unrelated classes.
fn forward<'a>(
    ix: &'a Index,
    g: &DefGraph<'_>,
    included: &[bool],
    helpers: &FxHashMap<NodeId, Vec<Forward<'a>>>,
    lookups: &mut FxHashMap<NodeId, Vec<Lookup<'a>>>,
) {
    use crate::extract::facts::{DECL_PASS_BOTH, DECL_PASS_KEY, DECL_PASS_RECEIVER};
    use crate::resolve::{Confidence, Reason};
    let mut passed = FxHashMap::default();
    let d = &ix.facts().decls;
    for f in 0..ix.file_count() {
        if !included[f as usize] {
            continue;
        }
        passed.clear();
        for i in ix.file_facts(f).decls.range() {
            if d.kind[i] == DECL_PASS_RECEIVER || (DECL_PASS_KEY..=DECL_PASS_BOTH).contains(&d.kind[i]) {
                let key = (ix.def_node(f, d.scope[i]), d.name[i]);
                let args = passed.entry(key).or_insert_with(Vec::new);
                if args.len() < 32 {
                    args.push(i);
                }
            }
        }
        if passed.is_empty() {
            continue;
        }
        let view = ix.file_view(f);
        for e in g.resolved.file_edges(f) {
            if e.conf > Confidence::Likely || matches!(e.reason, Reason::Override | Reason::Decorator) {
                continue;
            }
            let Some(patterns) = helpers.get(&e.dst) else { continue };
            let chain = view.call_chain(e.site as usize);
            let Some(&name) = chain.last() else { continue };
            let Some(args) = passed.get(&(e.src, name)) else { continue };
            let Some(class) = ix.parent(e.src).filter(|&v| ix.kind(v) == crate::index::NodeKind::Class) else { continue };
            for &i in args {
                let (arg, _) = lookup(ix, f, i);
                for &spec in patterns {
                    let p = match spec {
                        Forward::Receiver(p) if chain.len() == 1 && d.kind[i] == DECL_PASS_RECEIVER =>
                            Lookup { test: p.test || arg.test, ..p },
                        Forward::Stem if chain.len() == 1 && d.kind[i] == DECL_PASS_RECEIVER && !arg.prefix.is_empty() =>
                            Lookup { stem: true, ..arg },
                        Forward::Argument(kind) if d.kind[i] == kind => arg,
                        _ => continue,
                    };
                    let list = lookups.entry(class).or_default();
                    if !list.contains(&p) {
                        list.push(p);
                    }
                }
            }
        }
    }
}

fn seed_matches(ix: &Index, seeds: &mut [u8], owner: NodeId, list: &[Lookup<'_>], inherited: bool) {
    let class = ix.kind(owner) == crate::index::NodeKind::Class;
    for v in ix.children(owner) {
        if !ix.kind(v).is_def() {
            continue;
        }
        let name = ix.name(v);
        for p in list {
            if !name.starts_with(p.prefix) || !name.ends_with(p.suffix) || name.len() < p.prefix.len() + p.suffix.len()
                || p.stem && name.get(p.prefix.len()) != Some(&b'_')
            {
                continue;
            }
            let why = if !p.prefix.is_empty() {
                Why::DynamicPrefix
            } else if !p.suffix.is_empty() {
                Why::DynamicSuffix
            } else {
                // Reading an arbitrary attribute can execute a property. It
                // does not by itself imply dispatch to every ordinary method.
                if class && !p.called && !ix.def_row(v).is_some_and(|r| ix.facts().defs.flags[r] & def_flags::PROPERTY != 0) {
                    continue;
                }
                if inherited { Why::DynamicBase } else { Why::Dynamic }
            };
            put(&mut seeds[v as usize], if p.test { Why::TestEvidence } else { why });
        }
    }
}

/// Fills the child seeds and sibling rings of `g` for the files `include` selects, and returns
/// the per-file facts. Files in library mode (`modes`) get library-mode public seeds, the
/// others application-mode exported seeds. O(defs + decorators of decorated defs + bases of
/// classes + import rows).
pub(super) fn fill(
    ix: &Index,
    imp: &Imports,
    g: &mut DefGraph<'_>,
    modes: &FileModes,
    members: Option<&EntrypointMatcher>,
    cells: &BitSet,
    include: impl Fn(FileId) -> bool,
) -> FileInfo {
    let names = Names::new(ix, members, cells);
    let files = ix.file_count();
    let mut info = FileInfo { included: Vec::with_capacity(files as usize), dynamic: Vec::with_capacity(files as usize), referenced_imports: Vec::new() };
    let mut sc = Scratch::default();
    for f in 0..files {
        let inc = include(f);
        info.included.push(inc);
        info.dynamic.push(inc && ix.file_facts(f).has(file_flags::OPEN_NAMESPACE));
    }
    dynamic_lookups(ix, imp, g, &mut info);
    for f in 0..files {
        if info.included[f as usize] {
            file_seeds(ix, imp, g, f, modes.library(f), info.dynamic[f as usize], &names, &mut sc);
        }
    }
    external_overrides(ix, imp, g, &info.included);
    if modes.library_units() > 0 {
        star_exports(ix, imp, g, &info.included, modes);
    }
    if modes.library_units() < modes.units() {
        // Application mode: re-export targets, wherever they are defined.
        let st = ix.facts();
        for f in 0..files {
            if !info.included[f as usize] || modes.library(f) {
                continue;
            }
            for row in ix.file_facts(f).imports.range() {
                if imp.flags(row) & res_flags::EXPORTED != 0
                    && st.imports.scope[row] == 0
                    && let Some(t) = imp.target(row)
                    && ix.kind(t).is_def()
                {
                    put(&mut g.seed[t as usize], Why::Exported);
                }
            }
        }
    }
    info
}

/// No package/module on the path of module node `m` is private (dunders such as `__main__`
/// excepted), as for the library-mode roots.
fn module_is_public(ix: &Index, m: NodeId) -> bool {
    (1..=ix.depth(m)).all(|k| {
        let name = ix.name(ix.ancestor_at(m, k));
        !name.starts_with(b"_") || (name.len() > 4 && name.ends_with(b"__"))
    })
}

/// Library mode: the module-level defs that a public module of a library-mode file re-exports
/// through a module-level `from m import *` of a loaded module (its `__all__` when static, else
/// its public names).
fn star_exports(ix: &Index, imp: &Imports, g: &mut DefGraph<'_>, included: &[bool], modes: &FileModes) {
    let st = ix.facts();
    for f in 0..ix.file_count() {
        if !included[f as usize] || !modes.library(f) || !module_is_public(ix, ix.file_node(f)) {
            continue;
        }
        for row in ix.file_facts(f).imports.range() {
            if st.imports.flags[row] & import_flags::STAR == 0 || st.imports.scope[row] != 0 {
                continue;
            }
            let m = imp.module_node(row);
            let Some(src) = (m != NONE).then(|| ix.file(m)).flatten() else { continue };
            if !included[src as usize] || ix.file_node(src) != m {
                continue;
            }
            let ff = ix.file_facts(src);
            let restrict = ff.has(file_flags::ALL_DEFINED) && !ff.has(file_flags::ALL_DYNAMIC);
            let base = ff.defs.start as usize;
            for d in 1..ff.defs.len as usize {
                let r = base + d;
                if st.defs.parent[r] != 0 {
                    continue;
                }
                let exported = match st.defs.name[r] {
                    Some(s) if restrict => imp.in_all(src, s),
                    Some(_) => st.defs.flags[r] & (def_flags::PRIVATE | def_flags::DUNDER) == 0,
                    None => false,
                };
                if exported {
                    put(&mut g.seed[m as usize + d], Why::StarExport);
                }
            }
        }
    }
}

/// Methods of first-party classes that override a method of a third-party or stdlib class
/// later in the MRO of some first-party class (directly, through a subclass, or as a mixin
/// before the external base: `class C(Mixin, ExtBase)`): the framework calls them, so they
/// are live with their class ([`Why::ExternalOverride`]). When a base is unknown, methods
/// of the class and base-less first-party mixins get [`Why::ExternalBase`]. O(classes with an external ancestor
/// x (MRO + methods of the classes in it) x log).
fn external_overrides(ix: &Index, imp: &Imports, g: &mut DefGraph<'_>, included: &[bool]) {
    let cl = g.resolved.classes();
    let contracts = super::frameworks::contracts(ix, imp, cl);
    let external = |k: u32| ix.file(cl.node(k)).is_some_and(|f| ix.file_origin(f) != Origin::FirstParty);
    let mut names: Vec<Sym> = Vec::new();
    for c in 0..cl.len() {
        if !ix.file(cl.node(c)).is_some_and(|f| included[f as usize]) {
            continue;
        }
        let contract = contracts[c as usize];
        let unknown = contract.unknown() && cl.flags(c) & class_flags::INCOMPLETE != 0;
        if contract.known() || unknown {
            for &k in std::iter::once(&c).chain(cl.bases(c)) {
                let kv = cl.node(k);
                if k != c && (!cl.bases(k).is_empty() || cl.flags(k) & class_flags::INCOMPLETE != 0
                    || !ix.file(kv).is_some_and(|f| included[f as usize]))
                {
                    continue;
                }
                for m in ix.children(kv) {
                    if ix.kind(m) != crate::index::NodeKind::Function {
                        continue;
                    }
                    if contract.hook(ix.name(m)) {
                        put(&mut g.seed[m as usize], Why::Member);
                    } else if unknown {
                        put(&mut g.seed[m as usize], Why::ExternalBase);
                    }
                }
            }
        }
        let mro = cl.mro(c);
        if !mro.iter().skip(1).any(|&k| external(k)) {
            continue;
        }
        names.clear();
        // From the most basic class up: the external names seen so far are overridden by the
        // first-party classes before them.
        for &k in mro.iter().rev() {
            let kv = cl.node(k);
            if external(k) {
                let at = names.len();
                for ch in ix.children(kv) {
                    if ix.kind(ch) == crate::index::NodeKind::Function {
                        names.push(ix.name_sym(ch));
                    }
                }
                if names.len() > at {
                    names.sort_unstable();
                    names.dedup();
                }
            } else if !names.is_empty() && ix.file(kv).is_some_and(|f| included[f as usize]) {
                for m in ix.children(kv) {
                    if ix.kind(m) == crate::index::NodeKind::Function && names.binary_search(&ix.name_sym(m)).is_ok() {
                        put(&mut g.seed[m as usize], Why::ExternalOverride);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn file_seeds(
    ix: &Index,
    imp: &Imports,
    g: &mut DefGraph<'_>,
    f: FileId,
    library: bool,
    dynamic: bool,
    names: &Names<'_>,
    sc: &mut Scratch,
) {
    let m = ix.file_node(f);
    if m == NONE {
        return;
    }
    let ff = ix.file_facts(f);
    let view = ix.file_view(f);
    let defs = &ix.facts().defs;
    let importable = library && ff.has(file_flags::ALL_DEFINED) && module_is_public(ix, m);
    let base = ff.defs.start as usize;
    let n = ff.defs.len as usize;
    sc.marks.clear();
    sc.marks.resize(n, 0);
    sc.marks[0] = PUBLIC;
    let mut has_dups = false;
    for d in 1..n {
        let row = base + d;
        let v = m + d as u32;
        has_dups |= ix.dup(v) > 0;
        let kind = DefKind::from_u8(defs.kind[row]);
        let flags = defs.flags[row];
        let parent = defs.parent[row] as usize;
        let pmark = sc.marks[parent];
        let in_class = parent != 0 && DefKind::from_u8(defs.kind[base + parent]) == DefKind::Class;
        let mut mark = 0;
        if kind == DefKind::Class {
            for r in view.bases(d as u32) {
                if ix.facts().bases.keyword[r].is_none() && view.base_chain(r).last().copied() == names.protocol && names.protocol.is_some() {
                    mark |= PROTOCOL;
                }
            }
        }
        if flags & def_flags::PRIVATE == 0 && (parent == 0 || (in_class && pmark & PUBLIC != 0)) {
            mark |= PUBLIC;
        }
        sc.marks[d] = mark;
        let seed = &mut g.seed[v as usize];
        if flags & def_flags::EXPECTED_EXCEPTION != 0 && crate::analysis::testfiles::is_test_file(ix, f) {
            put(seed, Why::Member);
        }
        if in_class {
            if kind == DefKind::Class
                || flags & (def_flags::DUNDER | def_flags::ABSTRACT) != 0
                || pmark & PROTOCOL != 0
            {
                put(seed, Why::Member);
            }
            if let Some(mt) = names.members
                && kind == DefKind::Function
                && is_member(ix, &view, mt, d as u32, defs.name[row], defs.decorators_len[row], &mut sc.buf)
            {
                put(seed, Why::Member);
            }
        } else if flags & def_flags::DUNDER != 0 {
            put(seed, Why::Member);
        }
        if flags & def_flags::OTHER_DECORATOR != 0 {
            for r in view.decorators(d as u32) {
                let chain = view.decorator_chain(r);
                match chain.last() {
                    Some(&s) if Some(s) == names.override_ => put(seed, Why::Member),
                    Some(s) if names.wrappers.binary_search(s).is_ok() => {}
                    _ => put(seed, Why::Decorated),
                }
            }
        }
        if dynamic && parent == 0 {
            put(seed, Why::Dynamic);
        }
        if library {
            if mark & PUBLIC != 0 {
                put(seed, if importable && parent == 0 { Why::Importable } else { Why::LibraryPublic });
            }
            if in_class && kind == DefKind::Function && flags & (def_flags::PRIVATE | def_flags::DUNDER) == 0 {
                put(seed, Why::ApiMethod);
            }
        }
        // Explicit exports remain evidence in private library modules, where
        // the module path alone supplies no public-API roots.
        if parent == 0 && ff.has(file_flags::ALL_DEFINED)
            && let Some(s) = defs.name[row]
            && imp.in_all(f, s)
        {
            put(seed, Why::Exported);
        }
    }
    if has_dups {
        siblings(ix, g, f, sc, names.cells);
    }
}

/// Whether method `d` of a file matches a member rule by name or by a decorator's dotted name.
fn is_member(ix: &Index, view: &FileView<'_>, mt: &EntrypointMatcher, d: u32, name: Option<Sym>, decorators: u8, buf: &mut Vec<u8>) -> bool {
    if name.is_some_and(|s| mt.member(ix.str(s))) {
        return true;
    }
    if decorators == 0 {
        return false;
    }
    for r in view.decorators(d) {
        buf.clear();
        for (i, &s) in view.decorator_chain(r).iter().enumerate() {
            if i > 0 {
                buf.push(b'.');
            }
            buf.extend_from_slice(ix.str(s));
        }
        if !buf.is_empty() && mt.member(buf) {
            return true;
        }
    }
    false
}

/// Links same-name siblings of file `f` into rings.
fn siblings(ix: &Index, g: &mut DefGraph<'_>, f: FileId, sc: &mut Scratch, cells: &BitSet) {
    let ff = ix.file_facts(f);
    let defs = &ix.facts().defs;
    let m = ix.file_node(f);
    sc.named.clear();
    for d in 1..ff.defs.len as usize {
        let row = ff.defs.start as usize + d;
        if let Some(s) = defs.name[row] && (cells.is_empty() || !cells.contains(m + d as u32)) {
            sc.named.push((defs.parent[row], s, m + d as u32));
        }
    }
    sc.named.sort_unstable();
    let mut i = 0;
    while i < sc.named.len() {
        let mut j = i + 1;
        while j < sc.named.len() && sc.named[j].0 == sc.named[i].0 && sc.named[j].1 == sc.named[i].1 {
            j += 1;
        }
        if j - i > 1 {
            for k in i..j {
                let next = if k + 1 < j { sc.named[k + 1].2 } else { sc.named[i].2 };
                g.siblings.insert(sc.named[k].2, next);
            }
        }
        i = j;
    }
}
