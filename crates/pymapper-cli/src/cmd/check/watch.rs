//! `pymapper check --watch`: check once, then again after every change, updating the loaded
//! program incrementally instead of loading it again.
//!
//! ```text
//!   config ──> Setup ──> Watcher (project root) ──> load (cache) ──> Program (tracked resolution)
//!     ▲                                                                 │
//!     │ pyproject.toml / pymapper.toml changed                          ▼
//!     └──────── reload ◀── classify ◀── debounced batch ◀── wait     check + report
//!                              │                                        ▲
//!                              └─> rewalk? ──> Program::update ─────────┘
//! ```
//!
//! Each cycle prints a full report, like a fresh `check` (on a terminal the screen is cleared
//! first), followed by one status line on stderr with the edit-to-report latency. The exit
//! code is that of the last check when the output pipe closes; Ctrl-C ends the process.
//!
//! Limitations: duplication (`PM501`, `analysis.dupes`) is not run in watch mode (the update
//! does not maintain fingerprints); third-party and stdlib files are not watched; a changed
//! worker thread count (`threads`) needs a restart.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Context;
use pymapper_core::analysis::deadcode::coverage::CoverageError;
use pymapper_core::analysis::dupes::DupesParams;
use pymapper_core::incremental::{Program, UpdateStats};
use pymapper_core::resolve::Attribution;
use pymapper_core::timing;
use pymapper_core::watch::{self, Batch, ProjectWatch, Wait, Watcher};

use super::{Args, Done, Extra, Input, OutputArgs, Setup, print_stats};
use crate::cmd::config::load_overrides;
use crate::pipeline::{self, warn};

/// Runs `check --watch` (see the module docs). Errors of the first load are fatal; later
/// configuration errors are printed and the next change is awaited.
pub fn run(mut args: Args) -> anyhow::Result<ExitCode> {
    if args.output.stats {
        timing::enable(true);
    }
    let cwd = std::env::current_dir().context("cannot determine the working directory")?;
    let explicit = !args.paths.is_empty();
    let overrides = args.config.into_overrides(args.paths);
    args.output.explain_args = crate::cmd::config::explain_args(&cwd, &overrides);
    let tty = args.output.output_file.is_none() && !crate::quiet() && is_tty();
    let mut threads = false;
    let mut previous: Option<(Watcher, PathBuf)> = None;
    let mut batch = Batch::new();
    loop {
        let t0 = Instant::now();
        let mut setup = match load_setup(&cwd, &overrides, explicit, args.baseline.as_deref()) {
            Ok(s) => s,
            Err(e) if let Some((watcher, root)) = &previous => {
                let _ = writeln!(io::stderr().lock(), "pymapper: error: {e:#}");
                wait_for_change(watcher, root, &mut batch)?;
                continue;
            }
            Err(e) => return Err(e),
        };
        if !threads {
            pipeline::configure_threads(setup.config().threads)?;
            threads = true;
        }
        let root = setup.root().to_path_buf();
        // Watch before loading: edits made during the load are picked up by the first update.
        let paths = ProjectWatch::new(&setup.loaded.project, setup.config());
        let watcher = paths.start()?;
        let reloading = previous.take().is_some();
        let mut session = Session::load(&setup, args.output.output_file.as_deref());
        if tty {
            clear_screen();
        }
        if let Some(done) = session.check(&setup, t0, &args.output, reloading)? {
            status_line(format_args!("watching {} for changes (Ctrl-C to stop); checked in {} ms", root.display(), t0.elapsed().as_millis()));
            if done.closed {
                return Ok(ExitCode::from(done.status.code()));
            }
        }
        // The report can itself match a config-evidence glob. Resolve it after its first
        // write so that a new path and a symlink both match the watcher's absolute paths.
        let report = args.output.output_file.as_ref().map(|p| p.canonicalize()).transpose()
            .context("cannot resolve watched output file")?.map(|p| paths.event_path(&p));
        loop {
            match watcher.wait(&mut batch, None) {
                Wait::Ready => {}
                Wait::Timeout => continue,
                Wait::Stopped => anyhow::bail!("file watching stopped unexpectedly"),
            }
            let t0 = batch.first_event().unwrap_or_else(Instant::now);
            let changes = session.classify(&paths, &batch, report.as_deref());
            if changes.reload {
                break;
            }
            let Some((st, n)) = session.update(&mut setup, &changes, report.as_deref()) else { continue };
            if tty {
                clear_screen();
            }
            let Some(done) = session.check(&setup, t0, &args.output, true)? else { continue };
            if args.output.stats {
                print_update(&st);
            }
            status_line(format_args!(
                "{n} file(s) changed; updated in {} ms, reported {} ms after the first event. Watching for changes",
                st.total.as_millis(),
                t0.elapsed().as_millis()
            ));
            if done.closed {
                return Ok(ExitCode::from(done.status.code()));
            }
        }
        // A failed reload must still see repairs in the same project, including
        // saves that happened while parsing the bad configuration.
        previous = Some((watcher, root));
    }
}

pub(super) fn load_setup(cwd: &Path, overrides: &pymapper_core::config::Overrides, explicit: bool, baseline: Option<&Path>) -> anyhow::Result<Setup> {
    let loaded = timing::time("config", || load_overrides(cwd, overrides))?;
    let setup = Setup::new(loaded, cwd, explicit, baseline, false)?;
    if DupesParams::from_engine(&setup.engine).is_some() {
        if setup.plan.ran == 1 {
            anyhow::bail!("duplication (PM501) cannot run in watch mode");
        }
        warn(format_args!("duplication (PM501, `analysis.dupes`) is not checked in watch mode"));
    }
    Ok(setup)
}

/// Blocks until something changes under `dir` (after a failed reload).
fn wait_for_change(w: &Watcher, dir: &Path, batch: &mut Batch) -> anyhow::Result<()> {
    status_line(format_args!("fix the configuration; watching {} for changes", dir.display()));
    loop {
        match w.wait(batch, None) {
            Wait::Ready if !batch.is_empty() => return Ok(()),
            Wait::Stopped => anyhow::bail!("file watching stopped unexpectedly"),
            _ => {}
        }
    }
}

/// The loaded program and what the checks need besides it.
pub(super) struct Session {
    program: Program,
    meta: Meta,
}

/// The parts of [`pipeline::Unresolved`] that outlive the index.
struct Meta {
    units: pymapper_core::roots::ProjectUnits,
    roots: pymapper_core::roots::Roots,
    cache: Option<pymapper_core::cache::CacheStats>,
    walk_errors: usize,
    config_evidence: Option<pymapper_core::extract::config::ConfigEvidence>,
    configs: pymapper_core::walk::PathList,
}

impl Session {
    pub(super) fn load(setup: &Setup, report: Option<&Path>) -> Session {
        let mut u = pipeline::load_unresolved(&setup.loaded, Default::default());
        if let Some(path) = report && let Ok(path) = path.canonicalize() {
            let n = u.configs.len();
            u.configs.exclude_file(&path);
            if u.configs.len() != n {
                u.config_evidence = pipeline::load_config_evidence(setup.config(), &u.configs);
            }
        }
        let attr = Attribution::from_roots(&u.roots);
        let program = timing::time("incremental.load", || Program::from_parts(u.index, attr, setup.needs_calls()));
        let meta = Meta { units: u.units, roots: u.roots, cache: u.cache, walk_errors: u.walk_errors, config_evidence: u.config_evidence, configs: u.configs };
        Session { program, meta }
    }

    pub(super) fn classify<'a>(&self, paths: &ProjectWatch, batch: &'a Batch, report: Option<&Path>) -> watch::Changes<'a> {
        paths.classify(batch, self.program.index(), &self.meta.configs, report)
    }

    pub(super) fn input(&self) -> Input<'_> {
        let m = &self.meta;
        Input {
            ix: self.program.index(),
            imp: self.program.imports(),
            calls: self.program.calls(),
            units: &m.units,
            roots: Some(&m.roots),
            config_evidence: m.config_evidence.as_ref(),
            walk_errors: m.walk_errors,
        }
    }

    fn check(&self, setup: &Setup, t0: Instant, output: &OutputArgs, retry: bool) -> anyhow::Result<Option<Done>> {
        let m = &self.meta;
        let input = self.input();
        // Coverage and contracts can become invalid after any edit, including
        // removal of a source file. Output I/O errors remain fatal.
        let done = match setup.check(&input, None, None, output) {
            Err(e) if retry && (e.is::<CoverageError>() || !e.is::<io::Error>()) => {
                let _ = writeln!(io::stderr().lock(), "pymapper: error: {e:#}");
                status_line(format_args!("waiting for the next change to retry"));
                return Ok(None);
            }
            result => result?,
        };
        if output.stats {
            let extra = Extra { cache: m.cache.as_ref(), walk_errors: m.walk_errors, config_evidence: m.config_evidence.as_ref() };
            print_stats(t0, setup, &input, &done, &extra);
        }
        Ok(Some(done))
    }

    /// Returns None when no input changed after applying the walk's filters.
    pub(super) fn update(&mut self, setup: &mut Setup, changes: &watch::Changes<'_>, report: Option<&Path>) -> Option<(UpdateStats, usize)> {
        if changes.is_empty() {
            return None;
        }
        if changes.baseline && let Some(path) = setup.config().baseline.as_deref() {
            match super::read_baseline(path) {
                Ok(b) => setup.baseline = Some(b),
                Err(e) => warn(format_args!("{e:#}; keeping the previous baseline")),
            }
        }
        let m = &mut self.meta;
        let mut evidence = changes.evidence;
        // A registry edit alone needs no program update.
        let st = if changes.rewalk || !changes.changed.is_empty() {
            watch::update(&mut self.program, changes, || {
                let (inputs, mut configs, errors) = pipeline::rewalk(&m.roots, &setup.loaded);
                if let Some(path) = report {
                    configs.exclude_file(path);
                }
                m.walk_errors = errors;
                evidence |= configs != m.configs;
                m.configs = configs;
                inputs
            }).1
        } else {
            UpdateStats::default()
        };
        if evidence {
            m.config_evidence = pipeline::load_config_evidence(setup.config(), &m.configs);
        }
        if st.reextracted == 0 && st.added == 0 && st.removed == 0 && !evidence && !changes.coverage && !changes.baseline {
            return None;
        }
        let n = if changes.all { st.reextracted as usize } else { changes.changed.len() + (st.added + st.removed) as usize };
        Some((st, n))
    }
}

/// `--stats` line of one incremental update.
fn print_update(st: &UpdateStats) {
    let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
    let _ = writeln!(
        io::stderr().lock(),
        "  update: {} re-extracted, {} added, {} removed, imports re-resolved for {} file(s), calls for {}{}; plan {:.1} ms, extract {:.1} ms, patch {:.1} ms, resolve {:.1} + {:.1} ms, diff {:.1} ms",
        st.reextracted,
        st.added,
        st.removed,
        st.reresolved_imports,
        st.reresolved_calls,
        if st.full_resolve { " (full resolve)" } else { "" },
        ms(st.plan),
        ms(st.extract),
        ms(st.patch),
        ms(st.resolve_imports),
        ms(st.resolve_calls),
        ms(st.diff),
    );
}

fn status_line(msg: std::fmt::Arguments<'_>) {
    if !crate::quiet() {
        let _ = writeln!(io::stderr().lock(), "pymapper: {msg}");
    }
}

fn is_tty() -> bool {
    // SAFETY: isatty only inspects the descriptor.
    unsafe { libc::isatty(libc::STDOUT_FILENO) == 1 }
}

/// Clears the terminal and its scrollback, cursor home (as `ruff check --watch`).
fn clear_screen() {
    let mut out = io::stdout().lock();
    let _ = out.write_all(b"\x1b[2J\x1b[3J\x1b[H");
    let _ = out.flush();
}
