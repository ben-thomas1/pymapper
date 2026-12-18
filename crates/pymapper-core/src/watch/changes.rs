//! From a [`Batch`] of raw paths to what an incremental update needs: which loaded files
//! changed contents, whether the file set may have changed (walk again), and whether the
//! configuration may have changed (load again).
//!
//! ```text
//!   path (relative to the watched root)           ->  outcome
//!   any component `.git`                              ignored
//!   pyproject.toml, pymapper.toml (outside hidden     reload   (config, project units, roots)
//!   directories and __pycache__)
//!   .gitignore, .ignore (same), .git/info/exclude     rewalk   (the walk's file set)
//!   loaded first-party .py/.pyi that exists           changed  (re-extract)
//!   loaded first-party .py/.pyi that is gone          rewalk
//!   other .py/.pyi that exists, outside hidden dirs   rewalk   (a new file, unless excluded)
//!   and __pycache__
//!   directory event outside hidden dirs               rewalk   (moved / created / deleted trees)
//!   known evidence or external report                 refresh  (no Python update needed)
//!   new / removed evidence candidate                  rewalk   (ignore rules decide membership)
//!   anything else (temp files, caches, gone files)    ignored
//!   batch.rescan()                                    rewalk + every first-party file changed
//! ```
//!
//! A rewalk is conservative: when the walk finds the same files, the update plans nothing
//! for them (same paths, no changed contents). Only first-party files are tracked: edits of
//! third-party / stdlib files on disk are not picked up (their distributions are loaded
//! from their `RECORD`s; reload to see a new install).
//!
//! Cost per batch: one `lstat` per Python path, and membership tests against the loaded
//! first-party paths: a scan per path for small batches (up to 8 Python paths: O(files) byte
//! comparisons each), else one hash set over the paths (borrowed from the index).

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::queue::{Batch, FLAG_DIR};
use crate::config::{Config, Project, PYPROJECT_FILE, STANDALONE_FILE, normalize};
use crate::incremental::{IndexDiff, Program, UpdateStats};
use crate::index::{Index, Inputs};
use crate::intern::FxHashSet;
use crate::roots::Origin;
use crate::rules::{Pass, RuleEngine};
use crate::walk::{PathList, is_config, is_python};

/// What a batch means for the loaded program (see the module docs).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes<'b> {
    /// Loaded files whose contents changed (paths as in the index), sorted.
    pub changed: Vec<&'b Path>,
    /// The file set may have changed: walk again and pass the new inputs to the update.
    pub rewalk: bool,
    /// Configuration files changed: load again from scratch.
    pub reload: bool,
    /// Events were lost: treat every first-party file as changed (implies `rewalk`).
    pub all: bool,
    /// An already listed config-evidence file changed.
    pub evidence: bool,
    /// A configured coverage report changed.
    pub coverage: bool,
    /// The baseline changed.
    pub baseline: bool,
    /// Paths that did not matter.
    pub ignored: u32,
}

impl Changes<'_> {
    /// Nothing to update.
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && !self.rewalk && !self.reload && !self.all && !self.evidence && !self.coverage && !self.baseline
    }
}

/// Files named like this change the configuration.
const CONFIG_NAMES: [&[u8]; 4] = [PYPROJECT_FILE.as_bytes(), STANDALONE_FILE.as_bytes(), b"setup.cfg", b"setup.py"];
/// Files named like this change what the walker lists.
const IGNORE_NAMES: [&[u8]; 2] = [b".gitignore", b".ignore"];

/// Watch the ordinary project tree and explicitly configured inputs. Watching
/// the parent of an external report handles editors that replace it by rename.
#[derive(Debug, PartialEq, Eq)]
pub struct ProjectWatch {
    trees: Vec<PathBuf>,
    settings: Option<PathBuf>,
    coverage: Option<PathBuf>,
    native: Vec<PathBuf>,
    baseline: Option<PathBuf>,
    commands: bool,
    globs: Vec<String>,
}

impl ProjectWatch {
    pub fn new(project: &Project, config: &Config) -> Self {
        let mut trees = vec![project.root.clone()];
        for path in &config.paths {
            let covered = path.strip_prefix(&project.root).is_ok_and(|p| !hidden(p.as_os_str().as_bytes()));
            if !covered && path.is_dir() {
                trees.push(path.clone());
            }
        }
        trees.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));
        let engine = RuleEngine::new(config);
        let dead = engine.should_run(Pass::DeadCode);
        let a = &config.analysis;
        let mut watch = Self {
            trees,
            settings: None,
            coverage: None,
            native: Vec::new(),
            baseline: None,
            commands: crate::roots::runtime::needed(&engine),
            globs: if dead && a.config_evidence && a.name_fallback { a.config_evidence_globs.clone() } else { Vec::new() },
        };
        watch.settings = project.config_file.as_ref().map(|(p, _)| watch.event_path(p));
        if dead {
            watch.native = a.native_files.iter().map(|p| watch.event_path(p)).collect();
        }
        watch.coverage = a.coverage.as_deref().filter(|_| dead).map(|p| watch.event_path(p));
        watch.baseline = config.baseline.as_deref().map(|p| watch.event_path(p));
        watch
    }

    /// The backend reports a path using its watched root's spelling. Match
    /// aliases of that root (e.g. macOS /tmp and /private/tmp) only at setup.
    pub fn event_path(&self, path: &Path) -> PathBuf {
        let path = normalize(path);
        if self.trees.iter().any(|root| path.starts_with(root)) {
            return path;
        }
        let Ok(real) = path.canonicalize() else { return path };
        for root in &self.trees {
            if let Ok(dir) = root.canonicalize() && let Ok(rel) = real.strip_prefix(dir) {
                return root.join(rel);
            }
        }
        real
    }

    pub fn start(&self) -> Result<super::Watcher, super::WatchError> {
        let mut dirs = self.trees.clone();
        for file in [&self.settings, &self.coverage, &self.baseline].into_iter().flatten().chain(&self.native) {
            if let Some(dir) = file.parent()
                && !self.trees.iter().any(|r| dir.strip_prefix(r).is_ok_and(|rest| !hidden(rest.as_os_str().as_bytes())))
                && !dirs.iter().any(|p| p == dir)
            {
                dirs.push(dir.to_path_buf());
            }
        }
        super::Watcher::start(&dirs, self.trees.len(), super::WatchOptions::default())
    }

    /// The output file may match evidence globs and share a batch with real edits.
    pub fn classify<'b>(&self, batch: &'b Batch, ix: &Index, configs: &PathList, output: Option<&Path>) -> Changes<'b> {
        classify_inner(batch, ix, &self.trees, Some((self, configs)), output)
    }
}

/// Classifies `batch` against the files loaded in `ix`. `root`: the watched directory the
/// batch's paths lie under (components above it are not inspected, so a project inside a
/// hidden directory works).
pub fn classify<'b>(batch: &'b Batch, ix: &Index, root: &Path) -> Changes<'b> {
    classify_inner(batch, ix, &[root], None, None)
}

fn classify_inner<'b>(
    batch: &'b Batch,
    ix: &Index,
    roots: &[impl AsRef<Path>],
    project: Option<(&ProjectWatch, &PathList)>,
    output: Option<&Path>,
) -> Changes<'b> {
    let mut out = Changes::default();
    if batch.rescan() {
        out.rewalk = true;
        out.all = true;
        if let Some((w, _)) = project {
            out.evidence = !w.globs.is_empty();
            out.coverage = w.coverage.is_some();
            out.baseline = w.baseline.is_some();
        }
    }
    let known = Known::new(ix, batch);
    let mut listed = None;
    for i in 0..batch.len() {
        let p = batch.path_bytes(i);
        let path = batch.path(i);
        if output == Some(path) {
            out.ignored += 1;
            continue;
        }
        if let Some((w, _)) = project {
            if w.settings.as_deref() == Some(path) || w.native.iter().any(|p| p == path) {
                out.reload = true;
                continue;
            }
            if w.coverage.as_deref() == Some(path) {
                out.coverage = true;
                continue;
            }
            if w.baseline.as_deref() == Some(path) {
                out.baseline = true;
                continue;
            }
        }
        let Some(rel) = roots.iter().find_map(|root| path.strip_prefix(root).ok()) else {
            // An unrelated neighbour of an external input.
            out.ignored += 1;
            continue;
        };
        let rel = rel.as_os_str().as_bytes();
        let name = rel.rsplit(|&c| c == b'/').next().unwrap_or(rel);
        let mut comps = rel.split(|&c| c == b'/');
        if comps.any(|c| c == b".git") {
            if rel.ends_with(b".git/info/exclude") {
                out.rewalk = true;
            } else {
                out.ignored += 1;
            }
            continue;
        }
        let commands = project.is_some_and(|(w, _)| w.commands);
        let metadata = CONFIG_NAMES.contains(&name) || commands && crate::roots::runtime::is_command_file(name);
        if metadata || IGNORE_NAMES.contains(&name) {
            // Not inside directories the walk skips (a `pyproject.toml` installed in `.venv`).
            if hidden(&rel[..rel.len() - name.len()]) {
                out.ignored += 1;
            } else if metadata || commands {
                out.reload = true;
            } else {
                out.rewalk = true;
            }
            continue;
        }
        if batch.flags(i) & FLAG_DIR == 0 && (is_python(name) || name.ends_with(b".ipynb")) {
            let exists = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
            match (known.contains(p), exists) {
                (true, true) => out.changed.push(path),
                (true, false) => out.rewalk = true,
                (false, true) if !hidden(rel) => out.rewalk = true,
                _ => out.ignored += 1,
            }
            continue;
        }
        let meta = std::fs::symlink_metadata(path).ok();
        let dir = batch.flags(i) & FLAG_DIR != 0 || meta.as_ref().is_some_and(|m| m.is_dir());
        if dir && !rel.is_empty() && !hidden(rel) {
            out.rewalk = true;
        } else if let Some((w, configs)) = project
            && is_config(name, &w.globs) && !hidden(&rel[..rel.len() - name.len()])
        {
            let was_listed = if batch.len() <= SCAN_MAX {
                configs.iter().any(|f| f == path)
            } else {
                listed.get_or_insert_with(|| configs.iter().collect::<FxHashSet<_>>()).contains(path)
            };
            let exists = meta.is_some_and(|m| m.is_file());
            out.evidence |= was_listed;
            // Only a fresh walk can decide whether a new path survives ignores.
            out.rewalk |= was_listed != exists;
        } else {
            out.ignored += 1;
        }
    }
    out
}

/// A relative path with a component the first-party walk skips by default: hidden
/// (`.venv`, `.mypy_cache`) or `__pycache__`.
fn hidden(rel: &[u8]) -> bool {
    rel.split(|&c| c == b'/').any(|c| c.first() == Some(&b'.') || c == b"__pycache__")
}

/// Batches with at most this many Python paths look them up by scanning the first-party
/// paths (a few memcmps per file) instead of hashing every path first.
const SCAN_MAX: usize = 8;

/// Membership in the loaded first-party paths.
enum Known<'a> {
    Scan(&'a Index),
    Set(FxHashSet<&'a [u8]>),
}

impl<'a> Known<'a> {
    fn new(ix: &'a Index, batch: &Batch) -> Known<'a> {
        let python = (0..batch.len()).filter(|&i| batch.flags(i) & FLAG_DIR == 0 && is_python(batch.path_bytes(i))).count();
        if python <= SCAN_MAX {
            return Known::Scan(ix);
        }
        let mut set = FxHashSet::default();
        for f in 0..ix.file_count() {
            if ix.file_origin(f) == Origin::FirstParty {
                set.insert(ix.file_path(f).as_os_str().as_bytes());
            }
        }
        Known::Set(set)
    }

    fn contains(&self, p: &[u8]) -> bool {
        match self {
            Known::Set(s) => s.contains(p),
            Known::Scan(ix) => (0..ix.file_count()).any(|f| ix.file_origin(f) == Origin::FirstParty && ix.file_path(f).as_os_str().as_bytes() == p),
        }
    }
}

/// The inputs `ix` was loaded from (same files, order, groups, module names and statuses):
/// what [`crate::incremental::Program::update`] takes when only contents changed. O(files),
/// no I/O.
pub fn inputs_of(ix: &Index) -> Inputs {
    let mut inputs = Inputs::new();
    inputs.project_root = ix.project_root().to_path_buf();
    for g in ix.groups() {
        inputs.add_group(&g.name, g.origin, g.dist);
    }
    for f in 0..ix.file_count() {
        inputs
            .push(ix.file_path(f).as_os_str().as_bytes(), ix.file_group(f), ix.str(ix.file_module(f)), ix.file_status(f))
            .expect("the paths of a loaded index fit a path list");
    }
    inputs
}

/// Applies `changes` to `program`: the inputs are `rewalk()` when the file set may have
/// changed (else [`inputs_of`] the current index), the changed files those of `changes`
/// (every first-party file of the new inputs after a rescan). `changes.reload` is the
/// caller's business (reload from scratch instead of calling this).
pub fn update(program: &mut Program, changes: &Changes<'_>, rewalk: impl FnOnce() -> Inputs) -> (IndexDiff, UpdateStats) {
    let inputs = if changes.rewalk || changes.all { rewalk() } else { inputs_of(program.index()) };
    if !changes.all {
        return program.update(inputs, &changes.changed);
    }
    let first_party: Vec<u32> = inputs.groups().iter().enumerate().filter(|(_, g)| g.origin == Origin::FirstParty).map(|(i, _)| i as u32).collect();
    let all: Vec<std::path::PathBuf> =
        (0..inputs.len() as u32).filter(|&f| first_party.contains(&inputs.group(f))).map(|f| inputs.path(f).to_path_buf()).collect();
    program.update(inputs, &all)
}
