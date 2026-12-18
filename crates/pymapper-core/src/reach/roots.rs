//! Root sets: the nodes that are live without being called.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::analysis::testfiles::{integration_test, is_excluded, is_test_file};
use crate::config::{EntrypointMatcher, Mode};
use crate::extract::events::Receiver;
use crate::extract::facts::{DefKind, FileView, NameBinding, call_flags, def_flags, file_flags, import_flags};
use crate::index::{FileId, Index, NodeId, NodeKind};
use crate::intern::{FxHashSet, Sym};
use crate::resolve::{Global, Imports, ResolvedCalls, res_flags};
use crate::roots::{Origin, ProjectUnits};

/// Why a node is a root (bit flags; a node can have several).
pub mod root_kind {
    /// The `<module>` pseudo-scope of a file (import-time code).
    pub const MODULE: u8 = 1 << 0;
    /// A module with an `if __name__ == "__main__":` block, or a `__main__` module.
    pub const MAIN: u8 = 1 << 1;
    /// A test (test function, `Test*` class, unittest/pytest hook, conftest function).
    pub const TEST: u8 = 1 << 2;
    /// Matched an entrypoint decorator glob.
    pub const DECORATOR: u8 = 1 << 3;
    /// Matched an entrypoint name glob.
    pub const NAME: u8 = 1 << 4;
    /// A subclass (or method of a subclass) of an entrypoint base class.
    pub const BASE: u8 = 1 << 5;
    /// A script, plugin entry point or literal runtime command target.
    pub const SCRIPT: u8 = 1 << 6;
    /// Public API (library mode).
    pub const PUBLIC: u8 = 1 << 7;

    /// Names of the bits, lowest first.
    pub const NAMES: [&str; 8] = ["module", "main", "test", "decorator", "name", "base", "script", "public"];
}

/// Which roots to collect. [`RootOptions::application`] and [`RootOptions::library`] are the
/// two dead-code modes (design: dead code (e)).
#[derive(Clone, Copy, Debug)]
pub struct RootOptions<'a> {
    /// Bit `1 << origin as u8` set: files of that [`Origin`] contribute roots. Default:
    /// first-party only (third-party and stdlib code is live only through first-party code).
    pub origins: u8,
    /// Every `<module>` pseudo-scope is a root (module-level code runs on import).
    pub modules: bool,
    /// `__main__` guards and `__main__` modules.
    pub main: bool,
    /// Test files ([`is_test_file`]) and in them functions and methods named `test*`,
    /// `integrate_test_*` or `integration_test_*`, classes named
    /// `Test*`, unittest / pytest hooks, and every module-level function of `conftest.py`
    /// (fixtures and hooks are found by name). Deliberately lenient: `test*` methods of any
    /// class of a test file are roots, not only of `Test*` / `unittest.TestCase` classes.
    pub tests: bool,
    /// Omit entire files as root sources, including module bodies and public re-exports.
    pub excluded: &'a [bool],
    /// Library mode: the public API is live (see [`roots`]); with `modes`, only in the files
    /// of library-mode units.
    pub public_api: bool,
    /// Per-file mode ([`FileModes`]): restricts `public_api` to library-mode files. `None`:
    /// every file.
    pub modes: Option<&'a FileModes>,
    /// Declarative entrypoint rules (decorator, base class and name globs, presets included).
    pub entrypoints: Option<&'a EntrypointMatcher>,
    /// Script targets, `pkg.mod:attr.path` or `pkg.mod` (extras such as `[cli]` and spaces are
    /// ignored), from `[project.scripts]` and `entry_points.txt`.
    pub scripts: &'a [&'a [u8]],
}

impl RootOptions<'_> {
    /// Application mode: modules, `__main__`, tests; no public API.
    pub fn application() -> RootOptions<'static> {
        RootOptions {
            origins: 1 << Origin::FirstParty as u8,
            modules: true,
            main: true,
            tests: true,
            excluded: &[],
            public_api: false,
            modes: None,
            entrypoints: None,
            scripts: &[],
        }
    }

    /// Library mode: application roots plus the public API.
    pub fn library() -> RootOptions<'static> {
        RootOptions { public_api: true, ..RootOptions::application() }
    }

    #[inline]
    fn includes(&self, ix: &Index, f: FileId) -> bool {
        self.origins & (1 << ix.file_origin(f) as u8) != 0 && !is_excluded(self.excluded, f)
    }
}

/// Whole-index mode for callers without project units. Use the same evidence
/// as the ordinary per-unit analysis.
pub fn is_library(ix: &Index, mode: Mode, has_scripts: bool) -> bool {
    match mode {
        Mode::Application => false,
        Mode::Library => true,
        Mode::Auto => FileModes::auto_single(ix, has_scripts).unit_is_library(0),
    }
}

/// Whether first-party file `f` has a `__main__` guard or is a `__main__` module (the guard
/// is a root either way: code under a real guard runs).
#[inline]
fn is_main_file(ix: &Index, f: FileId) -> bool {
    ix.file_origin(f) == Origin::FirstParty
        && (ix.file_facts(f).has(file_flags::MAIN_GUARD) || ix.name(ix.file_node(f)) == b"__main__")
        && !ix.file_path(f).as_os_str().as_bytes().ends_with(b".pyi")
}

/// Directories whose `__main__` guards are helpers, not the entry points of a package.
const HELPER_DIRS: &[&[u8]] = &[
    b"scripts", b"tools", b"examples", b"docs", b"benchmarks",
    // Test helpers can live above an import root, outside the dotted module name.
    b"tests", b"test", b"testing", b"conftest",
];

/// Whether the `__main__` guard / module of file `f` is a plausible entry point for
/// `mode = "auto"`: exclude test files, private segments below `unit_dir` (the module path
/// without a unit directory, dunders such as `__main__` excepted) and helper directories.
pub fn plausible_entry(ix: &Index, f: FileId, unit_dir: Option<&[u8]>) -> bool {
    if is_test_file(ix, f) {
        return false;
    }
    let launcher = is_launcher(ix.name(ix.file_node(f)));
    let bad_seg = |seg: &[u8], dir: bool| {
        if launcher && dir && matches!(seg, b"tools" | b"scripts") {
            return false;
        }
        (seg.starts_with(b"_") && !is_dunder(seg)) || (dir && (seg.starts_with(b"test_") || HELPER_DIRS.contains(&seg)))
    };
    match unit_dir {
        Some(dir) => {
            let path = ix.file_path(f).as_os_str().as_bytes();
            let rel = path.strip_prefix(dir).map_or(path, |r| r.strip_prefix(b"/").unwrap_or(r));
            let mut segs = rel.split(|&c| c == b'/').filter(|s| !s.is_empty()).peekable();
            while let Some(seg) = segs.next() {
                let last = segs.peek().is_none();
                let seg = if last { seg.strip_suffix(b".pyi").or_else(|| seg.strip_suffix(b".py")).unwrap_or(seg) } else { seg };
                if bad_seg(seg, !last) {
                    return false;
                }
            }
            true
        }
        None => {
            let m = ix.file_node(f);
            let d = ix.depth(m);
            (1..=d).all(|k| !bad_seg(ix.name(ix.ancestor_at(m, k)), k < d))
        }
    }
}

fn is_launcher(name: &[u8]) -> bool {
    matches!(name, b"__main__" | b"main" | b"cli" | b"app" | b"run")
}

/// Explicit package exports are stronger public API evidence than an
/// ordinary implementation module's wildcard list.
fn public_package(ix: &Index, f: FileId) -> bool {
    let ff = ix.file_facts(f);
    let m = ix.file_node(f);
    if is_test_file(ix, f) || !module_is_public(ix, m) {
        return false;
    }
    let public = |n| !ix.str(n).starts_with(b"_") && ix.str(n) != b"main";
    let view = ix.file_view(f);
    if ff.has(file_flags::ALL_DEFINED) {
        return view.exports().iter().copied().any(public);
    }
    let defs = &ix.facts().defs;
    if ff.defs.range().skip(1).any(|r| defs.parent[r] == 0 && defs.name[r].is_some_and(public)) {
        return true;
    }
    let imports = &ix.facts().imports;
    ff.imports.range().any(|r| {
        imports.scope[r] == 0 && imports.flags[r] & import_flags::TYPE_CHECKING == 0
            && (imports.level[r] > 0 || view.import_module(r).first() == Some(&ix.name_sym(m))
                || imports.alias[r].is_some() && imports.alias[r] == imports.name[r])
            && imports.alias[r].or(imports.name[r]).is_some_and(public)
    })
}

/// A distribution can ship a sibling command that delegates to its public
/// package, either directly under the guard or through a single main function.
fn sibling_command(ix: &Index, f: FileId, package: FileId) -> bool {
    let ff = ix.file_facts(f);
    if ix.file_facts(package).exports.is_empty() || ff.defs.len > 2 {
        return false;
    }
    let main = (ff.defs.len == 2).then(|| ix.def_node(f, 1));
    if main.is_some_and(|v| ix.kind(v) != NodeKind::Function || ix.name(v) != b"main") {
        return false;
    }
    let main = main.map(|v| ix.name_sym(v));
    let view = ix.file_view(f);
    let name = ix.name_sym(ix.file_node(package));
    let (imports, calls) = (&ix.facts().imports, &ix.facts().calls);
    // The guard runs after module setup. A later assignment can replace
    // either main itself or a command referenced inside its body.
    let mut bindings = view.runtime_bindings();
    let mut commands = FxHashSet::default();
    while let Some((scope, bound, binding)) = bindings.before(u32::MAX) {
        if scope == 0 && Some(bound) == main {
            return false;
        }
        if let NameBinding::Import(i) = binding
            && imports.level[i] == 0 && imports.flags[i] & import_flags::NAME_USE != 0
            && view.import_module(i).first() == Some(&name)
        {
            commands.insert(bound);
        } else {
            commands.remove(&bound);
        }
    }
    for r in ff.params.range() {
        commands.remove(&ix.facts().params.name[r]);
    }
    if commands.is_empty() {
        return false;
    }
    let mut entered = main.is_none();
    let mut delegates = false;
    for r in ff.calls.range() {
        if calls.flags[r] & (call_flags::TYPE_CHECKING | call_flags::LAMBDA) != 0
            || !matches!(calls.receiver(r), Receiver::None | Receiver::Dotted)
        {
            continue;
        }
        let chain = view.call_chain(r);
        if calls.scope[r] == 0 {
            if calls.flags[r] & call_flags::MAIN_GUARD == 0 {
                continue;
            }
            if let Some(name) = main {
                entered |= chain == [name];
                continue;
            }
        }
        if let [head, rest @ ..] = chain {
            delegates |= commands.contains(head) && !rest.iter().any(|&part| is_dunder(ix.str(part)));
        }
    }
    entered && delegates
}

/// Why a unit got its mode ([`FileModes::reason`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeReason {
    /// The mode was forced (`mode = "application"` / `"library"`, `--mode`).
    Forced,
    /// Explicit override for this project-relative directory.
    UnitMode,
    /// A library with executable helpers or a bundled command.
    PublicApi(FileId, u32),
    /// Its `pyproject.toml` declares script targets (`[project.scripts]`, entry points).
    Scripts,
    /// A plausible `__main__` guard (file, line).
    MainGuard(FileId, u32),
    /// A plausible `__main__` module.
    MainModule(FileId),
    /// No entry point: library.
    NoEntryPoints,
}

/// Library or application mode of each file (dead code (e)), decided per project unit
/// ([`ProjectUnits`]): a unit id per file plus one flag per unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileModes {
    /// Unit of each file (0 for files that are not first-party).
    unit: Vec<u32>,
    /// Library mode, per unit.
    library: Vec<bool>,
    /// Why, per unit.
    reason: Vec<ModeReason>,
    /// Per unit: `__main__` guards / modules ignored by `auto` (tests, private, helpers), and
    /// the first such file.
    ignored: Vec<(u32, FileId)>,
    /// Whether the mode was forced (`application` / `library`) rather than resolved per unit.
    forced: bool,
}

impl FileModes {
    /// The same mode for every file (one unit); `forced`: see [`FileModes::forced`].
    pub fn uniform(library: bool, forced: bool) -> FileModes {
        let reason = if forced { ModeReason::Forced } else if library { ModeReason::NoEntryPoints } else { ModeReason::Scripts };
        FileModes { unit: Vec::new(), library: vec![library], reason: vec![reason], ignored: vec![(0, 0)], forced }
    }

    pub fn auto_single(ix: &Index, has_scripts: bool) -> FileModes {
        Self::automatic(ix, Vec::new(), None, has_scripts)
    }

    pub fn resolve(ix: &Index, mode: Mode, units: &ProjectUnits, use_scripts: bool) -> FileModes {
        Self::configured(ix, mode, units, use_scripts, &[])
    }

    /// Global explicit modes win. In auto mode overrides match exact unit
    /// directories, never descendant packages or similarly named siblings.
    pub fn configured(ix: &Index, mode: Mode, units: &ProjectUnits, use_scripts: bool, overrides: &[(PathBuf, Mode)]) -> FileModes {
        let n = units.len() as usize;
        let mut unit = Vec::with_capacity(ix.file_count() as usize);
        let mut last: Option<(&[u8], u32)> = None;
        for f in 0..ix.file_count() {
            if ix.file_origin(f) != Origin::FirstParty {
                unit.push(0);
                continue;
            }
            let b = ix.file_path(f).as_os_str().as_bytes();
            let dir = &b[..b.iter().rposition(|&c| c == b'/').unwrap_or(0)];
            let u = match last {
                Some((d, u)) if d == dir => u,
                _ => units.unit_of_dir(dir),
            };
            last = Some((dir, u));
            unit.push(u);
        }
        if mode != Mode::Auto {
            return FileModes {
                unit,
                library: vec![mode == Mode::Library; n],
                reason: vec![ModeReason::Forced; n],
                ignored: vec![(0, 0); n],
                forced: true,
            };
        }
        let mut modes = Self::automatic(ix, unit, Some(units), use_scripts);
        for (dir, mode) in overrides {
            if *mode != Mode::Auto && let Some(u) = units.unit_at(dir) {
                modes.library[u as usize] = *mode == Mode::Library;
                modes.reason[u as usize] = ModeReason::UnitMode;
                modes.ignored[u as usize] = (0, 0);
            }
        }
        modes
    }

    fn automatic(ix: &Index, unit: Vec<u32>, units: Option<&ProjectUnits>, scripts: bool) -> FileModes {
        let n = units.map_or(1, |u| u.len() as usize);
        let owner = |f: FileId| unit.get(f as usize).copied().unwrap_or(0) as usize;
        let mut reason: Vec<_> = (0..n).map(|u| {
            if scripts && units.is_none_or(|p| p.app_scripts(u as u32) > 0) {
                ModeReason::Scripts
            } else {
                ModeReason::NoEntryPoints
            }
        }).collect();
        let mut ignored = vec![(0u32, 0); n];
        let mut files = vec![0u32; n];
        let mut api = vec![(0u32, 0); n];
        let mut entries = Vec::new();
        for f in 0..ix.file_count() {
            if ix.file_origin(f) != Origin::FirstParty {
                continue;
            }
            let u = owner(f);
            if !is_test_file(ix, f) {
                files[u] += 1;
            }
            if is_main_file(ix, f) {
                entries.push(f);
            }
            let m = ix.file_node(f);
            if ix.kind(m) != NodeKind::Package || ix.depth(m) != 1 || !public_package(ix, f) {
                continue;
            }
            if api[u].0 == 0 {
                api[u].1 = f;
            }
            api[u].0 += 1;
            // A console script is still a root when distributed alongside a
            // library. Only the package supplying the command can decide this.
            if reason[u] == ModeReason::Scripts && let Some(p) = units {
                let targets = &p.scripts(u as u32)[..p.app_scripts(u as u32) as usize];
                if targets.iter().any(|s| s.split(['.', ':']).next().is_some_and(|part| part.as_bytes() == ix.name(m))) {
                    reason[u] = ModeReason::PublicApi(f, 1);
                }
            }
        }
        for f in entries {
            let u = owner(f);
            let dir = units.map(|p| p.dir(u as u32).as_os_str().as_bytes());
            let m = ix.file_node(f);
            let name = ix.name(m);
            let launcher = is_launcher(name);
            let ff = ix.file_facts(f);
            let demo = !launcher && (ff.exports.len != 0
                || (files[u] > 1 && (ix.depth(m) > 1 || is_dunder(name) || name == b"demo" || name == b"example"
                    || name.starts_with(b"demo_") || name.ends_with(b"_demo"))));
            let (count, surface) = api[u];
            let sibling = count == 1 && !launcher && ix.depth(m) == 1 && sibling_command(ix, f, surface);
            let bundled = sibling || count > 0 && !(launcher && ix.depth(m) == 1)
                && (count > 1 || ix.is_descendant(ix.file_node(surface), m));
            if demo || bundled || !plausible_entry(ix, f, dir) {
                // A separate declared command remains application evidence.
                let own_command = sibling && reason[u] == ModeReason::Scripts && units.is_some_and(|p| {
                    let targets = &p.scripts(u as u32)[..p.app_scripts(u as u32) as usize];
                    targets.iter().all(|t| t.as_bytes().strip_suffix(b":main") == Some(name))
                });
                if bundled && (reason[u] == ModeReason::NoEntryPoints || own_command) {
                    reason[u] = ModeReason::PublicApi(surface, count);
                }
                if ignored[u].0 == 0 {
                    ignored[u].1 = f;
                }
                ignored[u].0 += 1;
            } else if matches!(reason[u], ModeReason::NoEntryPoints | ModeReason::PublicApi(..))
                && !(scripts && units.is_some_and(|p| p.app_scripts(u as u32) > 0))
            {
                reason[u] = if ff.has(file_flags::MAIN_GUARD) {
                    ModeReason::MainGuard(f, ff.main_line)
                } else {
                    ModeReason::MainModule(f)
                };
            }
        }
        let library = reason.iter().map(|r| matches!(r, ModeReason::NoEntryPoints | ModeReason::PublicApi(..))).collect();
        FileModes { unit, library, reason, ignored, forced: false }
    }

    /// Why unit `u` got its mode.
    pub fn reason(&self, u: u32) -> ModeReason {
        self.reason.get(u as usize).copied().unwrap_or(ModeReason::NoEntryPoints)
    }

    /// `__main__` guards / modules of unit `u` that `auto` ignored, and the first such file.
    pub fn ignored_guards(&self, u: u32) -> (u32, FileId) {
        self.ignored.get(u as usize).copied().unwrap_or((0, 0))
    }

    /// Writes one line describing unit `u`'s mode and its deciding evidence, e.g.
    /// `library (no [project.scripts] and no plausible __main__ guard; ignored 2 __main__
    /// guards in test/private/helper files, first pkg/tests/gen.py)` or `application (__main__ guard at app/cli.py:40)`. Paths are relative
    /// to `root` when below it.
    pub fn describe(&self, ix: &Index, units: &ProjectUnits, root: &Path, u: u32, out: &mut String) {
        use std::fmt::Write;
        let rel = |p: &Path| -> String {
            let p = p.strip_prefix(root).unwrap_or(p);
            p.display().to_string()
        };
        let mode = if self.unit_is_library(u) { "library" } else { "application" };
        let _ = match self.reason(u) {
            ModeReason::Forced => write!(out, "{mode} (forced by `mode`)"),
            ModeReason::UnitMode => write!(out, "{mode} (configured by `unit-modes`)"),
            ModeReason::PublicApi(f, 1) => write!(out, "{mode} (public package exports in {})", rel(ix.file_path(f))),
            ModeReason::PublicApi(f, n) => write!(out, "{mode} ({n} public package APIs, first {})", rel(ix.file_path(f))),
            ModeReason::Scripts => write!(out, "{mode} ([project.scripts] in {})", rel(&units.dir(u).join("pyproject.toml"))),
            ModeReason::MainGuard(f, line) => write!(out, "{mode} (__main__ guard at {}:{line})", rel(ix.file_path(f))),
            ModeReason::MainModule(f) => write!(out, "{mode} (__main__ module {})", rel(ix.file_path(f))),
            ModeReason::NoEntryPoints => write!(out, "{mode} (no [project.scripts] and no plausible __main__ guard)"),
        };
        let (n, first) = self.ignored_guards(u);
        if n > 0 && !self.forced {
            out.pop();
            let _ = write!(
                out,
                "; ignored {n} __main__ guard{} for mode selection, first {})",
                if n == 1 { "" } else { "s" },
                rel(ix.file_path(first))
            );
        }
    }

    /// Whether file `f` is analysed in library mode.
    #[inline]
    pub fn library(&self, f: FileId) -> bool {
        self.library[self.unit(f) as usize]
    }

    /// Unit of file `f`.
    #[inline]
    pub fn unit(&self, f: FileId) -> u32 {
        self.unit.get(f as usize).copied().unwrap_or(0)
    }

    /// Number of units.
    pub fn units(&self) -> u32 {
        self.library.len() as u32
    }

    /// Whether unit `u` is in library mode.
    pub fn unit_is_library(&self, u: u32) -> bool {
        self.library[u as usize]
    }

    /// Number of units in library mode.
    pub fn library_units(&self) -> u32 {
        self.library.iter().filter(|&&l| l).count() as u32
    }

    /// The mode was forced for every unit (not `auto`).
    pub fn forced(&self) -> bool {
        self.forced
    }

    /// Heap bytes (capacity).
    pub fn heap_bytes(&self) -> usize {
        self.unit.capacity() * 4
            + self.library.capacity()
            + self.reason.capacity() * std::mem::size_of::<ModeReason>()
            + self.ignored.capacity() * 8
    }
}

/// The roots of an index: one [`root_kind`] byte per node (0 = not a root).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootSet {
    kinds: Vec<u8>,
    count: u32,
    /// Script targets that matched no node (as given).
    unmatched: Vec<u32>,
}

impl RootSet {
    /// An empty root set over `n` nodes.
    pub fn new(n: u32) -> RootSet {
        RootSet { kinds: vec![0; n as usize], count: 0, unmatched: Vec::new() }
    }

    /// Marks `v` as a root of kind `kind` (a [`root_kind`] bit).
    #[inline]
    pub fn add(&mut self, v: NodeId, kind: u8) {
        let k = &mut self.kinds[v as usize];
        if *k == 0 && kind != 0 {
            self.count += 1;
        }
        *k |= kind;
    }

    fn script(&mut self, ix: &Index, module: NodeId, target: NodeId) {
        self.add(module, root_kind::SCRIPT);
        self.add(target, root_kind::SCRIPT);
        if let Some(f) = ix.file(target) {
            self.add(ix.file_node(f), root_kind::SCRIPT);
        }
    }

    /// Command discovery is independent of mode selection. A project-root
    /// launcher can name a member. A member's launcher stays in that unit.
    pub(crate) fn commands(&mut self, ix: &Index, imp: &Imports, modes: &FileModes, units: &ProjectUnits, excluded: &[bool]) -> Vec<NodeId> {
        let mut uncertain = Vec::new();
        for (&(u, test), cmds) in &units.commands {
            if test && !excluded.is_empty() {
                continue;
            }
            let local = |m| ix.file(m).is_some_and(|f| !is_excluded(excluded, f) && ix.file_origin(f) == Origin::FirstParty && (u == 0 || modes.unit(f) == u));
            for target in &cmds.targets {
                if let Some((m, v)) = script_target(ix, Some(imp), target.as_bytes()) && local(m)
                    && !ix.file(v).is_some_and(|f| is_excluded(excluded, f))
                {
                    self.script(ix, m, v);
                }
            }
            for module in &cmds.dynamic {
                if let Some(m) = ix.find(module.as_bytes()) && local(m) {
                    uncertain.push(m);
                }
            }
        }
        uncertain
    }

    /// [`root_kind`] bits of `v` (0 if `v` is not a root).
    #[inline]
    pub fn kind(&self, v: NodeId) -> u8 {
        self.kinds[v as usize]
    }

    #[inline]
    pub fn contains(&self, v: NodeId) -> bool {
        self.kinds[v as usize] != 0
    }

    /// Number of nodes the set covers (roots or not).
    #[inline]
    pub fn node_count(&self) -> u32 {
        self.kinds.len() as u32
    }

    /// Number of roots.
    #[inline]
    pub fn len(&self) -> u32 {
        self.count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Roots, ascending.
    pub fn iter(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.kinds.iter().enumerate().filter(|(_, k)| **k != 0).map(|(v, _)| v as NodeId)
    }

    /// Indices into [`RootOptions::scripts`] of targets that matched no node.
    pub fn unmatched_scripts(&self) -> &[u32] {
        &self.unmatched
    }

    /// Heap bytes (capacity).
    pub fn heap_bytes(&self) -> usize {
        self.kinds.capacity() + self.unmatched.capacity() * 4
    }
}

/// unittest / pytest hooks that run without being called by the code (methods or functions of
/// test files).
const TEST_HOOKS: &[&[u8]] = &[
    b"setUp",
    b"tearDown",
    b"setUpClass",
    b"tearDownClass",
    b"setUpModule",
    b"tearDownModule",
    b"asyncSetUp",
    b"asyncTearDown",
    b"setup_method",
    b"teardown_method",
    b"setup_class",
    b"teardown_class",
    b"setup_module",
    b"teardown_module",
    b"setup_function",
    b"teardown_function",
    b"setup",
    b"teardown",
];

/// Reused per-file buffers of [`roots`].
#[derive(Default)]
struct Scratch {
    /// Dotted names / qualified ids being matched.
    buf: Vec<u8>,
    /// Per def of the current file: is public API (library mode).
    public: Vec<bool>,
    /// Sorted `__all__` of the current file.
    exports: Vec<Sym>,
}

/// Collects the roots of `ix` (see [`RootOptions`]). O(files + defs + decorators), plus, with
/// base-class entrypoint rules, O(classes + bases + MRO entries) and one qualified name per
/// class. Nothing is allocated per node besides the result (one byte per node).
///
/// - `<module>` roots are the package/module nodes of files.
/// - Library mode (`public_api`): a module is public when no package/module on its path
///   starts with `_` (dunders such as `__main__` excepted); its node is a root, and so is every
///   module-level class/function that is not private, restricted to `__all__` when the module
///   defines a static one, then recursively every non-private method of a public class. With
///   `imp`, targets of a public module's re-exports (`from ._impl import x` listed in
///   `__all__`, `import x as x`, public names of an `__init__` without `__all__`) are roots
///   too, wherever they are defined.
/// - Entrypoint rules: a decorator glob matches the decorator's dotted name as written
///   (`app.route`); a name glob the simple name or the qualified id. Base-class globs need
///   `calls` (class MROs): a class is a root when one of its written bases, expanded through
///   the file's imports with `imp` (`models.Model` after `from django.db import models` is
///   `django.db.models.Model`), or a loaded ancestor's dotted name (`pkg.mod.Class`) matches;
///   its methods are roots too.
/// - Script targets are looked up as qualified ids ([`Index::find`]), then, with `imp`,
///   through module-level bindings (re-exports in an `__init__`); the target, the module
///   named by the target and the module defining the target are roots.
pub fn roots(ix: &Index, imp: Option<&Imports>, calls: Option<&ResolvedCalls>, opts: &RootOptions<'_>) -> RootSet {
    let mut set = RootSet::new(ix.node_count());
    let mut sc = Scratch::default();
    let matcher = opts.entrypoints.filter(|m| !m.is_empty());
    for f in 0..ix.file_count() {
        if opts.includes(ix, f) {
            file_roots(ix, imp, f, opts, matcher, &mut set, &mut sc);
        }
    }
    if let (Some(mt), Some(calls)) = (matcher, calls)
        && mt.has_bases()
    {
        base_roots(ix, imp, calls, mt, opts, &mut set, &mut sc.buf);
    }
    for (i, s) in opts.scripts.iter().enumerate() {
        sc.buf.clear();
        let target = s.split(|&c| c == b'[').next().unwrap_or(&[]);
        sc.buf.extend(target.iter().copied().filter(|c| !c.is_ascii_whitespace()));
        match script_target(ix, imp, &sc.buf) {
            Some((m, v)) => {
                if [m, v].iter().any(|&n| ix.file(n).is_some_and(|f| is_excluded(opts.excluded, f))) {
                    continue;
                }
                set.script(ix, m, v);
            }
            None => set.unmatched.push(i as u32),
        }
    }
    set
}

/// Resolves script target `pkg.mod[:attr.path]` (whitespace and extras removed) to its module
/// node and its target node. The attribute path is first looked up as a qualified id
/// ([`Index::find`]). Failing that, each segment is resolved, with `imp`, as a module-level
/// binding of the current module (`Imports::global`: re-exports such as `from .cli import main`
/// in `pkg/__init__.py`, aliases, star imports), else as a child (a def of a class or module,
/// a submodule of a package). Targets that are
/// not `module[:path]` (empty, `@group`, several `:`) match nothing.
fn script_target(ix: &Index, imp: Option<&Imports>, target: &[u8]) -> Option<(NodeId, NodeId)> {
    if target.is_empty() || target[0] == b'@' || target.iter().filter(|&&c| c == b':').count() > 1 {
        return None;
    }
    let (module, path) = match target.iter().position(|&c| c == b':') {
        Some(i) => (&target[..i], Some(&target[i + 1..])),
        None => (target, None),
    };
    let m = ix.find(module)?;
    if !matches!(ix.kind(m), NodeKind::Package | NodeKind::Module) {
        return None;
    }
    let Some(path) = path else { return Some((m, m)) };
    if let Some(v) = ix.find(target) {
        return Some((m, v));
    }
    let mut cur = m;
    for seg in path.split(|&c| c == b'.') {
        let sym = ix.strings().get(seg)?;
        let module_like = matches!(ix.kind(cur), NodeKind::Package | NodeKind::Module);
        let via_binding = match (module_like, imp) {
            (true, Some(imp)) => match ix.file(cur).and_then(|f| imp.global(ix, f, sym)) {
                Some(Global::Def(n) | Global::Module(n)) => Some(n),
                _ => None,
            },
            _ => None,
        };
        cur = match via_binding {
            Some(n) => n,
            // A def of a class, or a submodule of a package (`from pkg import sub` semantics).
            None => ix.children(cur).find(|&c| (ix.kind(c).is_def() || module_like) && ix.name_sym(c) == sym)?,
        };
    }
    Some((m, cur))
}

/// A dunder name (`__x__`).
#[inline]
fn is_dunder(name: &[u8]) -> bool {
    name.len() > 4 && name.starts_with(b"__") && name.ends_with(b"__")
}

/// No package/module on the path of module node `m` is private.
fn module_is_public(ix: &Index, m: NodeId) -> bool {
    (1..=ix.depth(m)).all(|k| {
        let name = ix.name(ix.ancestor_at(m, k));
        !name.starts_with(b"_") || is_dunder(name)
    })
}

/// Joins a name chain with `.` into `buf` (appending).
fn push_dotted(ix: &Index, chain: &[Sym], buf: &mut Vec<u8>) {
    for (i, &s) in chain.iter().enumerate() {
        if i > 0 {
            buf.push(b'.');
        }
        buf.extend_from_slice(ix.str(s));
    }
}

#[allow(clippy::too_many_arguments)]
fn file_roots(
    ix: &Index,
    imp: Option<&Imports>,
    f: FileId,
    opts: &RootOptions<'_>,
    matcher: Option<&EntrypointMatcher>,
    set: &mut RootSet,
    sc: &mut Scratch,
) {
    let m = ix.file_node(f);
    let ff = ix.file_facts(f);
    let view = ix.file_view(f);
    let defs = &ix.facts().defs;
    let base = ff.defs.start as usize;
    let n = ff.defs.len as usize;
    let mname = ix.name(m);
    if opts.modules {
        set.add(m, root_kind::MODULE);
    }
    if opts.main && (ff.has(file_flags::MAIN_GUARD) || mname == b"__main__"
        || (n > 0 && defs.flags[base] & def_flags::INTERACTIVE != 0) || crate::extract::notebook::is_notebook(ix.file_path(f)))
    {
        set.add(m, root_kind::MAIN);
    }
    let test_file = opts.tests && is_test_file(ix, f);
    let conftest = test_file && mname == b"conftest";
    if test_file {
        // The test runner imports test modules.
        set.add(m, root_kind::TEST);
    }
    let lib = opts.public_api && opts.modes.is_none_or(|md| md.library(f)) && module_is_public(ix, m);
    let restrict = lib && ff.has(file_flags::ALL_DEFINED) && !ff.has(file_flags::ALL_DYNAMIC);
    if lib {
        set.add(m, root_kind::PUBLIC);
        sc.public.clear();
        sc.public.resize(n, false);
        sc.public[0] = true;
        if restrict {
            sc.exports.clear();
            sc.exports.extend_from_slice(view.exports());
            sc.exports.sort_unstable();
        }
    }
    for d in 1..n {
        let row = base + d;
        let v = m + d as u32;
        let kind = DefKind::from_u8(defs.kind[row]);
        let flags = defs.flags[row];
        let parent = defs.parent[row] as usize;
        let at_module = parent == 0;
        let in_class = !at_module && DefKind::from_u8(defs.kind[base + parent]) == DefKind::Class;
        let name = ix.name(v);
        if test_file {
            let hit = match kind {
                DefKind::Class => at_module && name.starts_with(b"Test"),
                DefKind::Function => {
                    (at_module || in_class)
                        && (name.starts_with(b"test")
                            || integration_test(name)
                            || TEST_HOOKS.contains(&name)
                            || (at_module && (conftest || name.starts_with(b"pytest_")))
                            || is_fixture(ix, &view, d as u32, defs.decorators_len[row]))
                }
                DefKind::Module => false,
            };
            if hit {
                set.add(v, root_kind::TEST);
            }
        }
        if lib && flags & def_flags::PRIVATE == 0 {
            let public = if at_module {
                !restrict || defs.name[row].is_some_and(|s| sc.exports.binary_search(&s).is_ok())
            } else {
                in_class && sc.public[parent]
            };
            if public {
                sc.public[d] = true;
                set.add(v, root_kind::PUBLIC);
            }
        }
        if let Some(mt) = matcher {
            if defs.decorators_len[row] > 0 {
                for r in view.decorators(d as u32) {
                    let chain = view.decorator_chain(r);
                    if chain.is_empty() {
                        continue;
                    }
                    sc.buf.clear();
                    push_dotted(ix, chain, &mut sc.buf);
                    if mt.decorator(&sc.buf) {
                        set.add(v, root_kind::DECORATOR);
                        break;
                    }
                }
            }
            // Both sides run (no short circuit) so the matcher records every user pattern
            // that matches, for its "matches nothing" warnings.
            let by_simple = mt.simple_name(name);
            let by_qualified = mt.has_qualified_names() && {
                sc.buf.clear();
                ix.qid(v, &mut sc.buf);
                mt.qualified_name(&sc.buf)
            };
            if by_simple || by_qualified {
                set.add(v, root_kind::NAME);
            }
        }
    }
    if lib && let Some(imp) = imp {
        for row in ff.imports.range() {
            if imp.flags(row) & res_flags::EXPORTED != 0
                && let Some(t) = imp.target(row)
                && ix.kind(t) != NodeKind::Distribution
                && !ix.file(t).is_some_and(|f| is_excluded(opts.excluded, f))
            {
                set.add(t, root_kind::PUBLIC);
            }
        }
    }
}

/// Def `d` has a decorator whose last segment is `fixture` (`@pytest.fixture`, `@fixture`,
/// `@pytest.fixture(scope=...)`).
fn is_fixture(ix: &Index, view: &FileView<'_>, d: u32, decorators: u8) -> bool {
    decorators > 0 && view.decorators(d).any(|r| view.decorator_chain(r).last().is_some_and(|&s| ix.str(s) == b"fixture"))
}

/// Dotted name of a node for base matching: its qualified id with `:` as `.`.
fn push_node_dotted(ix: &Index, v: NodeId, buf: &mut Vec<u8>) {
    let at = buf.len();
    ix.qid(v, buf);
    for c in &mut buf[at..] {
        if *c == b':' {
            *c = b'.';
        }
    }
}

/// A written base chain of a class in file `f`, its head expanded through the file's
/// module-level bindings (see [`roots`]).
fn push_expanded_base(ix: &Index, imp: Option<&Imports>, f: FileId, chain: &[Sym], buf: &mut Vec<u8>) {
    let head = chain[0];
    let ff = ix.file_facts(f);
    match imp.and_then(|i| i.global(ix, f, head)) {
        Some(Global::Def(n) | Global::Module(n)) => push_node_dotted(ix, n, buf),
        Some(Global::Unresolved(row)) if ff.imports.range().contains(&(row as usize)) => {
            let row = row as usize;
            let st = &ix.facts().imports;
            let view = ix.file_view(f);
            let module = view.import_module(row);
            if st.flags[row] & import_flags::FROM == 0 {
                if st.alias[row].is_some() {
                    push_dotted(ix, module, buf);
                } else {
                    buf.extend_from_slice(ix.str(head));
                }
            } else {
                push_dotted(ix, module, buf);
                if let Some(name) = st.name[row] {
                    if !module.is_empty() {
                        buf.push(b'.');
                    }
                    buf.extend_from_slice(ix.str(name));
                }
            }
        }
        _ => buf.extend_from_slice(ix.str(head)),
    }
    for &s in &chain[1..] {
        buf.push(b'.');
        buf.extend_from_slice(ix.str(s));
    }
}

/// Base-class entrypoint roots (see [`roots`]).
fn base_roots(
    ix: &Index,
    imp: Option<&Imports>,
    calls: &ResolvedCalls,
    mt: &EntrypointMatcher,
    opts: &RootOptions<'_>,
    set: &mut RootSet,
    buf: &mut Vec<u8>,
) {
    const SELF_NAME: u8 = 1;
    const WRITTEN_BASE: u8 = 2;
    let cl = calls.classes();
    let st = &ix.facts().bases;
    let mut hit = vec![0u8; cl.len() as usize];
    for c in 0..cl.len() {
        let v = cl.node(c);
        buf.clear();
        push_node_dotted(ix, v, buf);
        if mt.base(buf) {
            hit[c as usize] |= SELF_NAME;
        }
        let Some(f) = ix.file(v) else { continue };
        let view = ix.file_view(f);
        for r in view.bases(v - ix.file_node(f)) {
            let chain = view.base_chain(r);
            if st.keyword[r].is_some() || chain.is_empty() {
                continue;
            }
            buf.clear();
            push_expanded_base(ix, imp, f, chain, buf);
            if mt.base(buf) {
                hit[c as usize] |= WRITTEN_BASE;
                break;
            }
        }
    }
    for c in 0..cl.len() {
        let v = cl.node(c);
        if !ix.file(v).is_some_and(|f| opts.includes(ix, f)) {
            continue;
        }
        let live = hit[c as usize] & WRITTEN_BASE != 0 || cl.mro(c).iter().skip(1).any(|&a| hit[a as usize] != 0);
        if live {
            set.add(v, root_kind::BASE);
            for ch in ix.children(v) {
                if ix.kind(ch) == NodeKind::Function {
                    set.add(ch, root_kind::BASE);
                }
            }
        }
    }
}
