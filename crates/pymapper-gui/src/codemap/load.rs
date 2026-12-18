//! In-process analysis through core: the same load pipeline as the CLI's `check` (config,
//! import roots, walks, index through the cache, import and call resolution), then the
//! rollup base tables and the node aggregates the map needs.
//!
//! ```text
//!   config::load ─> roots::discover ─> walks + RECORDs ─> Inputs ─> Index (cache)
//!                ─> resolve_imports ─> resolve_calls ─> Rollup::build, Aggregates::build
//! ```
//!
//! The walk step mirrors `pymapper-cli/src/pipeline.rs` (the GUI cannot depend on the CLI
//! crate); warnings are collected for the UI instead of printed.
//!
//! Watch mode ([`LoadParams::watch`]) resolves through [`Program`] instead (imports and
//! calls with dependency tracking, 4 bytes per (file, file read) pair) and keeps the config
//! and import roots for walks, so [`Analysis::update`] can apply file changes in place.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::Context;
use pymapper_core::cache::{self, Cache};
use pymapper_core::extract::config::ConfigEvidence;
use pymapper_core::incremental::{IndexDiff, Program, UpdateStats};
use pymapper_core::config::{self, Config, Overrides};
use pymapper_core::graph::CallFilter;
use pymapper_core::index::{self, Index, Inputs, LoadOptions};
use pymapper_core::output::Baseline;
use pymapper_core::resolve::{Attribution, Imports, ResolvedCalls, resolve_calls, resolve_imports};
use pymapper_core::rollup::{Aggregates, Rollup};
use pymapper_core::roots::{self, ProjectUnits, RootOptions, Roots, Source};
use pymapper_core::walk::{self, PathList, WalkOptions};
use pymapper_core::watch::{self, Batch, Changes, ProjectWatch};

/// What to load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadParams {
    /// Project directory (config and project-root discovery start here).
    pub path: PathBuf,
    /// Ignore config files.
    pub isolated: bool,
    /// Include third-party distributions (`Some`: override the config).
    pub deps: Option<bool>,
    /// Include the stdlib (`Some`: override the config).
    pub stdlib: Option<bool>,
    /// Override the cache directory.
    pub cache_dir: Option<PathBuf>,
    /// Disable the cache.
    pub no_cache: bool,
    /// Resolve with dependency tracking so [`Analysis::update`] can apply file changes
    /// incrementally (watch mode).
    pub watch: bool,
}

/// The resolved program: plain, or tracked for incremental updates. One per analysis, so
/// the size difference of the variants (both a few KiB inline) does not matter.
#[allow(clippy::large_enum_variant)]
enum Resolved {
    Plain { index: Index, imports: Imports, calls: ResolvedCalls },
    Tracked(Program),
}

/// What a rewalk needs (watch mode) besides [`Analysis::config`]: the import roots of the load.
struct WalkCtx {
    roots: Roots,
    first_party: WalkOptions,
    watch: ProjectWatch,
    configs: PathList,
}

/// A loaded, resolved project with the tables the map draws from.
pub struct Analysis {
    pub root: PathBuf,
    resolved: Resolved,
    walk: Option<WalkCtx>,
    pub rollup: Rollup,
    pub agg: Aggregates,
    /// Wall time per phase, in order.
    pub phases: Vec<(&'static str, Duration)>,
    /// Non-fatal problems (config notes, unreadable files and directories).
    pub warnings: Vec<String>,
    /// Directory for the layout cache (`None`: cache disabled).
    pub cache_dir: Option<PathBuf>,
    /// The configuration loaded (rules, contracts, entrypoints: the findings overlay).
    pub config: Config,
    /// Project units (dead-code modes, scripts).
    pub units: ProjectUnits,
    /// Dead-code evidence from config files (as `pymapper check`; `None` when disabled).
    pub config_evidence: Option<ConfigEvidence>,
    pub(crate) baseline: Option<Baseline>,
    pub(crate) per_file: Vec<walk::Gitignore>,
}

impl std::fmt::Debug for Analysis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Analysis").field("root", &self.root).field("nodes", &self.index().node_count()).finish_non_exhaustive()
    }
}

impl Analysis {
    #[inline]
    pub fn index(&self) -> &Index {
        match &self.resolved {
            Resolved::Plain { index, .. } => index,
            Resolved::Tracked(p) => p.index(),
        }
    }

    #[inline]
    pub fn imports(&self) -> &Imports {
        match &self.resolved {
            Resolved::Plain { imports, .. } => imports,
            Resolved::Tracked(p) => p.imports(),
        }
    }

    #[inline]
    pub fn calls(&self) -> &ResolvedCalls {
        match &self.resolved {
            Resolved::Plain { calls, .. } => calls,
            Resolved::Tracked(p) => p.calls().expect("watch mode resolves calls"),
        }
    }

    /// Loaded for incremental updates ([`LoadParams::watch`]).
    pub fn watchable(&self) -> bool {
        matches!(self.resolved, Resolved::Tracked(_))
    }

    pub(super) fn start_watch(&self) -> Result<watch::Watcher, watch::WatchError> {
        self.walk.as_ref().expect("watch mode").watch.start()
    }

    pub(super) fn classify<'b>(&self, batch: &'b Batch) -> Changes<'b> {
        let ctx = self.walk.as_ref().expect("watch mode");
        ctx.watch.classify(batch, self.index(), &ctx.configs, None)
    }

    /// Applies a classified batch of file changes (watch mode; `changes.reload` is the
    /// caller's business): walks again when the file set may have changed, updates the
    /// program incrementally, then rebuilds the rollup and the aggregates (O(nodes + edges)).
    /// Walk problems are appended to `warnings`.
    ///
    /// # Panics
    /// If the analysis was not loaded with [`LoadParams::watch`].
    pub fn update(&mut self, changes: &Changes<'_>, warnings: &mut Vec<String>) -> (IndexDiff, UpdateStats, Duration) {
        let Resolved::Tracked(program) = &mut self.resolved else { panic!("Analysis::update needs a watch-mode load") };
        let ctx = self.walk.as_mut().expect("watch mode keeps the walk context");
        let config = &self.config;
        if changes.baseline && let Some(path) = &config.baseline {
            match read_baseline(path) {
                Ok(b) => self.baseline = Some(b),
                Err(e) => warnings.push(format!("{e:#}. Keeping the previous baseline.")),
            }
        }
        let mut evidence = changes.evidence;
        let (diff, st) = if changes.rewalk || !changes.changed.is_empty() {
            watch::update(program, changes, || {
                let (files, _, configs) = collect_files(&ctx.roots, config, &ctx.first_party, warnings);
                evidence |= configs != ctx.configs;
                ctx.configs = configs;
                Inputs::from_roots(&ctx.roots, &files)
            })
        } else {
            let mut diff = IndexDiff::default();
            diff.node_map.extend(0..program.index().node_count());
            (diff, UpdateStats::default())
        };
        if evidence && self.config_evidence.is_some() {
            self.config_evidence = Some(cache::config_evidence(&ctx.configs, Cache::from_config(config).as_ref()));
        }
        if st.reextracted == 0 && st.added == 0 && st.removed == 0 {
            return (diff, st, Duration::ZERO);
        }
        let t = Instant::now();
        let (ix, imp) = (program.index(), program.imports());
        self.rollup = Rollup::build(ix, imp, program.calls().expect("watch mode resolves calls"), CallFilter::default(), 0);
        self.agg = Aggregates::build(ix);
        (diff, st, t.elapsed())
    }
}

fn read_baseline(path: &Path) -> anyhow::Result<Baseline> {
    let data = std::fs::read(path).with_context(|| format!("cannot read baseline {}", path.display()))?;
    Baseline::parse(&data).with_context(|| format!("invalid baseline {}", path.display()))
}

/// Loads and resolves the project at `p.path`. Errors are configuration errors; unreadable
/// files are warnings.
pub fn load(p: &LoadParams, progress: &dyn Fn(&'static str)) -> anyhow::Result<Analysis> {
    let mut phases = Vec::new();
    let mut t = Instant::now();
    let mut lap = |name: &'static str, phases: &mut Vec<(&'static str, Duration)>| {
        let now = Instant::now();
        phases.push((name, now - t));
        t = now;
    };
    progress("config");
    let cwd = std::env::current_dir()?;
    let overrides = Overrides {
        isolated: p.isolated,
        paths: vec![p.path.clone()],
        include_deps: p.deps,
        include_stdlib: p.stdlib,
        cache_dir: p.cache_dir.clone(),
        cache: p.no_cache.then_some(false),
        ..Overrides::default()
    };
    let loaded = config::load(&cwd, &overrides)?;
    let mut warnings = loaded.warnings;
    let config = loaded.config;
    let watch = p.watch.then(|| ProjectWatch::new(&loaded.project, &config));
    let baseline = config.baseline.as_deref().map(read_baseline).transpose()?;
    let mut per_file = Vec::new();
    for e in &config.rules.per_file_ignores {
        let pattern = e.pattern.as_bytes();
        walk::Gitignore::check_pattern(pattern)
            .map_err(|e| anyhow::anyhow!("invalid per-file-ignores pattern {}: {e}", String::from_utf8_lossy(pattern)))?;
        per_file.push(walk::Gitignore::from_patterns(&[pattern]));
    }
    let root = loaded.project.root;
    lap("config", &mut phases);

    progress("walk");
    let mut roots = roots::discover(&root, &RootOptions::from_config(&config));
    warnings.extend(roots.diagnostics.iter().map(ToString::to_string));
    let mut first_party = WalkOptions::first_party(&config, &root);
    first_party.explicit = loaded.scope.into();
    let (files, pyprojects, configs) = collect_files(&roots, &config, &first_party, &mut warnings);
    let (units, diags) = ProjectUnits::discover(&roots.project_root, roots.pyproject.as_ref(), &pyprojects);
    drop(pyprojects);
    warnings.extend(diags.iter().map(ToString::to_string));
    roots.add_unit_roots(&units);
    let inputs = Inputs::from_roots(&roots, &files);
    drop(files);
    lap("walk", &mut phases);

    progress("index");
    let opts = LoadOptions::default();
    let cache = Cache::from_config(&config);
    let index = match &cache {
        Some(c) => {
            let (ix, cs, _) = cache::load_with(inputs, Some(&roots), c, &opts);
            if let Some(e) = &cs.write_error {
                warnings.push(format!("cannot write the cache in {}: {e}", c.dir().display()));
            }
            ix
        }
        None => index::load_with(inputs, &opts).0,
    };
    if let Some(e) = index.read_errors().first() {
        warnings.push(format!(
            "{} file(s) could not be read (first: {}: {})",
            index.read_errors().len(),
            index.file_path(e.file).display(),
            std::io::Error::from(e.kind)
        ));
    }
    lap("index", &mut phases);

    progress("resolve");
    let attr = Attribution::from_roots(&roots);
    let resolved = if p.watch {
        // Imports and calls with dependency tracking, in one step.
        let program = Program::from_parts(index, attr, true);
        lap("resolve (tracked)", &mut phases);
        Resolved::Tracked(program)
    } else {
        let imports = resolve_imports(&index, &attr);
        lap("resolve imports", &mut phases);
        let calls = resolve_calls(&index, &imports);
        lap("resolve calls", &mut phases);
        Resolved::Plain { index, imports, calls }
    };

    progress("rollup");
    let config_evidence =
        (config.analysis.config_evidence && config.analysis.name_fallback).then(|| cache::config_evidence(&configs, cache.as_ref()));
    let mut a = Analysis {
        root,
        resolved,
        walk: watch.map(|watch| WalkCtx { roots, first_party, watch, configs }),
        rollup: Rollup::default(),
        agg: Aggregates::default(),
        phases: Vec::new(),
        warnings,
        cache_dir: cache.map(|c| c.dir().to_path_buf()),
        config,
        units,
        config_evidence,
        baseline,
        per_file,
    };
    a.rollup = Rollup::build(a.index(), a.imports(), a.calls(), CallFilter::default(), 0);
    a.agg = Aggregates::build(a.index());
    lap("rollup + aggregates", &mut phases);
    a.phases = phases;
    Ok(a)
}

/// Every file to load, the first-party `pyproject.toml` files and the config files read for
/// dead-code evidence, as the CLI pipeline's `collect_files`.
fn collect_files(roots: &Roots, config: &Config, first_party: &WalkOptions, warnings: &mut Vec<String>) -> (PathList, PathList, PathList) {
    let mut files = PathList::default();
    let mut projects = PathList::default();
    let mut configs = PathList::default();
    let mut full = false;
    let mut pending: Vec<PathBuf> = Vec::new();
    let mut pending_opts: Option<WalkOptions> = None;
    let mut buf = Vec::new();
    for src in roots.sources(&config.paths, first_party) {
        match src {
            Source::Walk { path, opts, .. } => {
                if pending_opts.as_ref() != Some(&opts) {
                    flush(&mut pending, pending_opts.as_ref(), &mut files, &mut projects, &mut configs, warnings, &mut full);
                    pending_opts = Some(opts);
                }
                pending.push(path);
            }
            Source::Record { dist } => {
                flush(&mut pending, pending_opts.as_ref(), &mut files, &mut projects, &mut configs, warnings, &mut full);
                let site = roots.dists.site_path(dist).as_os_str().as_encoded_bytes();
                for rel in roots.dists.owned_files(dist) {
                    buf.clear();
                    buf.extend_from_slice(site);
                    buf.push(b'/');
                    buf.extend_from_slice(rel);
                    if files.push(&buf).is_err() {
                        full = true;
                        break;
                    }
                }
            }
        }
    }
    flush(&mut pending, pending_opts.as_ref(), &mut files, &mut projects, &mut configs, warnings, &mut full);
    if full {
        warnings.push("more than 4 GiB of file paths: the remaining files were dropped".to_owned());
    }
    if let Some(report) = &config.analysis.coverage {
        configs.exclude_file(report);
    }
    (files, projects, configs)
}

fn flush(
    pending: &mut Vec<PathBuf>,
    opts: Option<&WalkOptions>,
    files: &mut PathList,
    projects: &mut PathList,
    configs: &mut PathList,
    warnings: &mut Vec<String>,
    full: &mut bool,
) {
    let Some(opts) = opts else { return };
    if pending.is_empty() {
        return;
    }
    let w = walk::walk(pending, opts);
    warnings.extend(w.diagnostics.iter().map(ToString::to_string));
    for i in 0..w.files.len() {
        if files.push(w.files.get_bytes(i)).is_err() {
            *full = true;
            break;
        }
    }
    for i in 0..w.projects.len() {
        if projects.push(w.projects.get_bytes(i)).is_err() {
            break;
        }
    }
    for i in 0..w.configs.len() {
        if configs.push(w.configs.get_bytes(i)).is_err() {
            break;
        }
    }
    pending.clear();
}
