//! `pymapper check` subcommand: load the project, run the enabled analyses, report findings.
//!
//! ```text
//!   config ──> roots ──> walk ───> index (cache) ──> imports ──┬─> hotspot      (PM1xx)
//!                                                             ├─> cycles       (PM301)
//!                                                             ├─> layers       (PM302-304, contracts)
//!                                                             ├─> coupling     (PM201-204; call graph for PM204)
//!                                                             ├─> dead code    (PM4xx; call resolution)
//!                                                             ├─> duplication  (PM501, gated)
//!                                                             └─> dependencies (PM6xx)
//!   findings ──> filter (selection, per-file-ignores, suppressions, confidence)
//!            ──> report (sorted) ──> baseline ──> output ──> exit 0 clean / 1 findings / 2 error
//! ```
//!
//! Positional paths filter the report after whole-project analysis. An explicitly named
//! path can also bring an ignored or otherwise uncovered input into the project.
//!
//! Analyses run only when one of their rules is enabled (`RuleEngine::should_run`), and call
//! resolution only when an enabled rule needs it (dead code, god classes).

mod hygiene;
pub(crate) mod plan;
pub(crate) mod server;
mod watch;

use std::io::{self, IsTerminal, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Context;
use pymapper_core::analysis::deadcode::coverage::{Coverage, CoverageStats};
use pymapper_core::analysis::deadcode::{self, DeadCode, DeadCodeOptions, DeadCodeStats, unit_flags};
use pymapper_core::analysis::dupes::{self, DupesParams, Fingerprints};
use pymapper_core::analysis::{coupling, cycles, hotspot, layers};
use pymapper_core::cache::CacheStats;
use pymapper_core::config::{Config, ContractKind, Loaded, OutputFormat, RuleSelector};
use pymapper_core::deps::{HygieneContext, HygieneStats};
use pymapper_core::extract::config::ConfigEvidence;
use pymapper_core::index::Index;
use pymapper_core::output::{self, Baseline, IndexContext, Options, Outcome, Report, RunNotes, Summary};
use pymapper_core::resolve::{Imports, ResolvedCalls, resolve_calls};
use pymapper_core::roots::{Origin, ProjectUnits, Roots};
use pymapper_core::rules::codes::{FORBIDDEN_IMPORT, GOD_CLASS, INDEPENDENCE_VIOLATION, LAYER_VIOLATION};
use pymapper_core::rules::{self, BadCodeKind, FileId, FilterStats, Findings, Pass, RuleEngine};
use pymapper_core::timing;
use pymapper_core::walk::{Gitignore, Match};

pub(crate) use self::hygiene::Hygiene;
use self::plan::{CodeList, Footnote, RulePlan, check_selectors};
use super::config::ConfigArgs;
use crate::pipeline::{self, warn};

#[derive(clap::Args)]
pub struct Args {
    /// Files or directories to report on (default: project root).
    #[arg(value_name = "PATH")]
    paths: Vec<PathBuf>,
    /// Recheck when project files change.
    #[arg(short = 'w', long)]
    watch: bool,
    /// List all Python files loaded for analysis.
    #[arg(long, conflicts_with_all = ["show_settings", "statistics", "watch"])]
    show_files: bool,
    /// Show the effective configuration.
    #[arg(long, conflicts_with_all = ["output_file", "statistics", "watch"])]
    show_settings: bool,
    #[command(flatten)]
    config: ConfigArgs,
    #[command(flatten)]
    output: OutputArgs,
    /// Report only findings missing from this baseline.
    #[arg(long, value_name = "FILE", help_heading = "Baseline")]
    baseline: Option<PathBuf>,
    /// Write the current findings to the baseline (default: .pymapper-baseline.json).
    #[arg(long, help_heading = "Baseline", conflicts_with_all = ["watch", "show_files", "show_settings", "statistics", "output_file"])]
    update_baseline: bool,
    #[arg(long, hide = true, conflicts_with_all = ["watch", "show_files", "show_settings", "update_baseline", "statistics", "output_file", "baseline"])]
    save_baseline: Option<PathBuf>,
}

#[derive(clap::Args)]
struct OutputArgs {
    /// Exit successfully even when checks find problems.
    #[arg(short = 'e', long, help_heading = "Miscellaneous")]
    exit_zero: bool,
    /// An explicitly watched file can disappear briefly during a save.
    #[arg(skip)]
    watching: bool,
    /// Shell arguments for verification hints. None when a value needs redaction.
    #[arg(skip)]
    explain_args: Option<String>,
    /// Write the report to a file instead of stdout.
    #[arg(short = 'o', long, value_name = "FILE", help_heading = "Output")]
    output_file: Option<PathBuf>,
    /// Show finding counts by rule (text or JSON).
    #[arg(long, help_heading = "Output")]
    statistics: bool,
    /// Print phase timings, counters and peak RSS to stderr.
    #[arg(long, hide_short_help = true, help_heading = "Miscellaneous")]
    stats: bool,
}

/// Runs `check`. Configuration, baseline and output errors, paths that do not exist, unknown
/// rule selectors and selections of which no rule can run are fatal (exit 2); unreadable files
/// and directories are warnings. With `--watch`, see [`watch`].
pub fn run(mut args: Args) -> anyhow::Result<ExitCode> {
    args.output.stats |= crate::verbose();
    if args.watch {
        args.output.watching = true;
        let exit_zero = args.output.exit_zero;
        let code = watch::run(args)?;
        return Ok(if exit_zero { ExitCode::SUCCESS } else { code });
    }
    let t0 = Instant::now();
    if args.output.stats {
        timing::enable(true);
    }
    let cwd = std::env::current_dir().context("cannot determine the working directory")?;
    let explicit = !args.paths.is_empty();
    let overrides = args.config.into_overrides(args.paths);
    let mut loaded = timing::time("config", || super::config::load_overrides(&cwd, &overrides))?;
    if loaded.config.output_format == OutputFormat::Llm {
        args.output.explain_args = super::config::explain_args(&cwd, &overrides);
    }
    if args.show_settings {
        if let Some(path) = args.baseline {
            loaded.config.baseline = Some(cwd.join(path));
        }
        check_selectors(&loaded.config)?;
        return super::config::show_settings(&loaded);
    }
    if args.show_files {
        require_targets(&loaded, explicit)?;
        pipeline::configure_threads(loaded.config.threads)?;
        let root = &loaded.project.root;
        let roots = pipeline::discover(&loaded.config, root);
        let (files, _, _, _) = pipeline::collect_files(&roots, &loaded);
        write_output(args.output.output_file.as_deref(), |out| {
            let mut buf = io::BufWriter::new(out);
            for path in files.iter() {
                writeln!(buf, "{}", path.display())?;
            }
            buf.flush()?;
            Ok(Outcome::Written)
        })?;
        return Ok(ExitCode::SUCCESS);
    }
    let saving = args.update_baseline || args.save_baseline.is_some();
    let setup = Setup::new(loaded, &cwd, explicit, args.baseline.as_deref(), saving)?;
    pipeline::configure_threads(setup.config().threads)?;
    let dupes = DupesParams::from_engine(&setup.engine);
    let opts = pymapper_core::index::LoadOptions { dupes, imports_only: dupes.is_none() && !setup.needs_calls() };
    let mut project = pipeline::load(&setup.loaded, opts);
    // Matching consumes the fingerprints.
    let fps = project.fingerprints.take();
    let input = Input {
        ix: &project.index,
        imp: &project.imports,
        calls: None,
        units: &project.units,
        roots: Some(&project.roots),
        config_evidence: project.config_evidence.as_ref(),
        walk_errors: project.walk_errors,
    };
    let save = if args.update_baseline {
        Some(setup.config().baseline.clone().unwrap_or_else(|| setup.root().join(".pymapper-baseline.json")))
    } else {
        args.save_baseline.map(|p| cwd.join(p))
    };
    let done = setup.check(&input, fps, save.as_deref(), &args.output)?;
    if args.output.stats {
        let extra = Extra { cache: project.cache.as_ref(), walk_errors: project.walk_errors, config_evidence: project.config_evidence.as_ref() };
        print_stats(t0, &setup, &input, &done, &extra);
    }
    Ok(if args.output.exit_zero { ExitCode::SUCCESS } else { ExitCode::from(done.status.code()) })
}

fn require_targets(loaded: &Loaded, explicit: bool) -> anyhow::Result<()> {
    let root = &loaded.project.root;
    let config_file = loaded.project.config_file.as_ref().map(|(p, _)| p.as_path());
    pipeline::require_paths(&loaded.scope, true, None)?;
    pipeline::require_paths(&loaded.config.paths, explicit, config_file)?;
    if let Some(p) = loaded.scope.iter().find(|p| !p.starts_with(root)) {
        anyhow::bail!("{} is outside the project root {}. Check separate projects in separate commands", p.display(), root.display());
    }
    Ok(())
}

/// Everything `check` derives from the configuration before loading the project.
pub(crate) struct Setup {
    pub loaded: Loaded,
    /// Positional paths to report on (empty: everything).
    pub scope: Vec<PathBuf>,
    pub engine: RuleEngine,
    pub plan: RulePlan,
    per_file: Vec<Gitignore>,
    pub baseline: Option<Baseline>,
    /// Coverage report to read once the index is built (dead code runs and one is set).
    pub coverage_path: Option<PathBuf>,
    /// Working directory: the base of displayed paths in the text formats.
    pub cwd: PathBuf,
}

/// The loaded program `check` analyses.
pub(crate) struct Input<'a> {
    pub ix: &'a Index,
    pub walk_errors: usize,
    pub imp: &'a Imports,
    /// Call resolution done by the caller (`None`: resolved here when a rule needs it).
    pub calls: Option<&'a ResolvedCalls>,
    pub units: &'a ProjectUnits,
    /// Distribution metadata for dependency checks and PM6 explanations.
    pub roots: Option<&'a Roots>,
    pub config_evidence: Option<&'a ConfigEvidence>,
}

/// What one check produced, for the exit code and `--stats`.
pub(crate) struct Done {
    pub status: output::ExitStatus,
    pub files_checked: u32,
    pub files_total: u32,
    pub findings: usize,
    pub baselined: u32,
    pub filter: FilterStats,
    pub dead: Option<DeadCodeStats>,
    pub coverage: Option<CoverageStats>,
    pub deps: Option<(HygieneStats, u64)>,
    pub modes: Vec<String>,
    /// Output went to a closed pipe.
    pub closed: bool,
}

/// Extra data needed for stable ids or explanations.
#[derive(Clone, Copy, Default)]
pub(crate) struct Keep {
    /// Preserve occurrence numbers even when a path or confidence filter hides other findings.
    pub ids: bool,
    /// The dead-code result ([`Analysed::dead_code`]).
    pub dead_code: bool,
}

/// The filtered findings of one analysis and what `check` reports about them.
pub(crate) struct Analysed {
    pub findings: Findings,
    in_scope: Option<Vec<bool>>,
    pub filter: FilterStats,
    pub files_checked: u32,
    pub files_total: u32,
    pub dead: Option<DeadCodeStats>,
    /// The dead-code result, with [`Keep::dead_code`] (and when that pass ran).
    pub dead_code: Option<DeadCode>,
    pub coverage: Option<CoverageStats>,
    pub modes: Vec<String>,
    pub hygiene: Option<Hygiene>,
}

/// Load counters for `--stats` that the [`Input`] does not carry.
pub(crate) struct Extra<'a> {
    pub cache: Option<&'a CacheStats>,
    pub walk_errors: usize,
    pub config_evidence: Option<&'a ConfigEvidence>,
}

impl Setup {
    /// Validates paths, selectors, rule plan, per-file ignores and the baseline (fatal errors
    /// before the expensive work). `baseline`: the `--baseline` flag; `saving`: a new
    /// baseline is saved (the old one is ignored).
    pub fn new(mut loaded: Loaded, cwd: &Path, explicit: bool, baseline: Option<&Path>, saving: bool) -> anyhow::Result<Setup> {
        require_targets(&loaded, explicit)?;
        if let Some(b) = baseline {
            loaded.config.baseline = Some(cwd.join(b));
        }
        let config = &loaded.config;
        let root = &loaded.project.root;
        // A path covering the whole project (`check .` at the root) filters nothing.
        let scope = if loaded.scope.iter().any(|s| root.starts_with(s)) { Vec::new() } else { loaded.scope.clone() };
        check_selectors(config)?;
        let engine = RuleEngine::new(config);
        let plan = RulePlan::new(config, &engine);
        plan.check()?;
        plan.warn_skipped();
        let per_file = compile_per_file_ignores(config)?;
        // Read the baseline before the expensive work, so a bad file fails fast. Saving a new
        // baseline ignores the old one.
        let baseline = match (saving, &config.baseline) {
            (false, Some(path)) => Some(read_baseline(path)?),
            _ => None,
        };
        // Likewise a missing coverage report (read after the index is built).
        let coverage_path = config.analysis.coverage.clone().filter(|_| engine.should_run(Pass::DeadCode));
        if let Some(path) = &coverage_path {
            std::fs::File::open(path)
                .with_context(|| format!("cannot read coverage report {} (create it with `coverage json`)", path.display()))?;
        }
        // Skip collecting config evidence during the walk when the pass consuming it is off.
        if !engine.should_run(Pass::DeadCode) || !config.analysis.name_fallback {
            loaded.config.analysis.config_evidence = false;
        }
        Ok(Setup { loaded, scope, engine, plan, per_file, baseline, coverage_path, cwd: cwd.to_path_buf() })
    }

    #[inline]
    pub fn config(&self) -> &Config {
        &self.loaded.config
    }

    #[inline]
    pub fn root(&self) -> &Path {
        &self.loaded.project.root
    }

    /// Whether an enabled rule needs call resolution (dead code, god classes).
    pub fn needs_calls(&self) -> bool {
        (self.engine.should_run(Pass::Coupling) && self.engine.is_enabled(GOD_CLASS)) || self.engine.should_run(Pass::DeadCode)
    }

    /// Analyses `input` and filters the findings as `check` does (positional paths,
    /// suppressions, per-file ignores, deferring path and confidence cuts for ids), without
    /// reporting them. `describe_modes`: collect the dead-code mode lines (`--stats`,
    /// `explain`); `keep`: what to keep beyond `check`'s needs (`explain`).
    pub fn analyse(&self, input: &Input<'_>, fps: Option<Fingerprints>, describe_modes: bool, keep: Keep) -> anyhow::Result<Analysed> {
        let (config, engine, root) = (self.config(), &self.engine, self.root());
        let scope = &self.scope[..];
        let ix = input.ix;
        let coverage = match &self.coverage_path {
            Some(path) => Some(timing::time("coverage", || load_coverage(ix, path, root))?),
            None => None,
        };
        let show_modes = matches!(config.output_format, OutputFormat::Llm | OutputFormat::Human);
        let (mut findings, dead, modes) = analyse(config, engine, input, coverage.as_ref(), &self.loaded.scope, fps, describe_modes || show_modes)?;
        let hygiene = input.roots.filter(|_| engine.should_run(Pass::Deps))
            .map(|roots| Hygiene::analyse(self, input, roots, &mut findings));
        let decls = hygiene.as_ref().map(|h| &h.decls);
        // The whole project was analysed; report only what lies under the positional paths.
        let mut in_scope = file_scope(ix, scope);
        let (files_checked, files_total) = first_party_files(ix, in_scope.as_deref());
        let in_project = |path: &Path| scope.is_empty() || scope.iter().any(|s| path.starts_with(s));
        let manifest = |f| decls.and_then(|d| d.unit_of_file(f).map(|u| d.unit(u).path.as_path()));
        if let (Some(sc), Some(d)) = (&mut in_scope, decls) {
            for u in 0..d.len() {
                debug_assert_eq!(d.file_id(u).0 as usize, sc.len());
                sc.push(in_project(&d.unit(u).path));
            }
        }
        let suppressions = timing::time("suppressions", || {
            let mut b = rules::suppressions_for_paths(ix, &self.loaded.scope, |f, line, code, kind| {
                if ix.file_origin(f) == Origin::FirstParty && in_scope.as_ref().is_none_or(|sc| sc[f as usize]) {
                    warn_bad_suppression(ix, root, f, line, code, kind);
                }
            });
            if let Some(d) = decls {
                for u in 0..d.len() {
                    let unit = d.unit(u);
                    b.push_file(d.file_id(u), &unit.suppressions);
                    if in_project(&unit.path) {
                        for (line, code, kind) in &unit.bad_suppressions {
                            warn_bad_code(display_rel(&unit.path, root), *line, code, *kind);
                        }
                    }
                }
            }
            b.build()
        });
        let per_file = &self.per_file;
        let filter = timing::time("filter", || {
            engine.filter_scoped(&mut findings, &suppressions, keep.ids, in_scope.as_deref(), |f, i| match manifest(f) {
                Some(path) => per_file_path_matches(path, root, &per_file[i]),
                None => per_file_matches(ix, root, &per_file[i], f),
            })
        });
        let stats = dead.as_ref().map(|d| *d.stats());
        Ok(Analysed {
            findings,
            in_scope,
            filter,
            files_checked,
            files_total,
            dead: stats,
            dead_code: if keep.dead_code { dead } else { None },
            coverage: coverage.map(|c| *c.stats()),
            modes,
            hygiene,
        })
    }

    /// Use the same project and manifest names when rendering checks and explaining their IDs.
    pub fn context<'a>(&'a self, ix: &'a Index, hygiene: Option<&'a Hygiene>, text: bool) -> Box<dyn output::Context + 'a> {
        let base = IndexContext::new(ix, self.root(), &self.config().contracts);
        if let Some(h) = hygiene {
            let mixed = HygieneContext::new(base, &h.names, &h.decls, self.root());
            Box::new(if text { mixed.relative_to(&self.cwd) } else { mixed })
        } else {
            Box::new(if text { base.relative_to(&self.cwd) } else { base })
        }
    }

    fn incomplete(&self, input: &Input<'_>, files_checked: u32, hygiene: Option<&Hygiene>) -> output::Incomplete {
        let ix = input.ix;
        let mut status = output::Incomplete {
            walk_errors: input.walk_errors as u32,
            read_errors: ix.read_errors().len() as u32,
            ..output::Incomplete::default()
        };
        if !ix.facts().diags.is_empty() {
            for f in 0..ix.file_count() {
                let run = ix.file_facts(f).diags;
                if run.is_empty() || ix.file_origin(f) != Origin::FirstParty {
                    continue;
                }
                status.parse_files += 1;
                if status.parse_files <= 3 {
                    let d = &ix.facts().diags;
                    let i = run.start as usize;
                    warn(format_args!("{}:{}:{}: partial analysis after parser recovery ({:?})",
                        display_rel(ix.file_path(f), self.root()), d.line[i], d.col[i] + 1,
                        pymapper_core::extract::facts::diag_kind(d.kind[i])));
                }
            }
            if status.parse_files > 3 {
                warn(format_args!("{} more files required parser recovery", status.parse_files - 3));
            }
        }
        let requested = &self.loaded.scope;
        let mut manifest = false;
        if requested.len() > 1 || files_checked == 0 || status.read_errors > 0 {
            for path in requested {
                if path.file_name().is_some_and(|n| n == "pyproject.toml")
                    && self.engine.is_enabled(rules::codes::UNUSED_DEPENDENCY)
                    && hygiene.is_some_and(|h| h.checks_manifest(input, path))
                {
                    manifest = true;
                    continue;
                }
                if !(0..ix.file_count()).any(|f| ix.file_origin(f) == Origin::FirstParty
                    && ix.file_path(f).starts_with(path)
                    && !ix.read_errors().iter().any(|e| e.file == f))
                {
                    warn(format_args!("{} matched no readable Python files", path.display()));
                    status.skipped_targets += 1;
                }
            }
        }
        status.empty = !manifest && (files_checked == 0
            || (!requested.is_empty() && status.skipped_targets as usize == requested.len()));
        status
    }

    /// Analyses `input`, filters and reports the findings (or saves them to the baseline
    /// `save`), and returns the outcome.
    fn check(&self, input: &Input<'_>, fps: Option<Fingerprints>, save: Option<&Path>, args: &OutputArgs) -> anyhow::Result<Done> {
        let config = self.config();
        let scope = &self.scope[..];
        let ix = input.ix;
        if args.statistics && matches!(config.output_format, OutputFormat::Github | OutputFormat::Sarif) {
            anyhow::bail!("--statistics requires text or JSON output");
        }
        let ids = save.is_none() && !args.statistics && !matches!(config.output_format, OutputFormat::Concise | OutputFormat::Github);
        let Analysed { findings, filter, files_checked, files_total, dead, coverage, modes, hygiene, in_scope, .. } =
            self.analyse(input, fps, args.stats, Keep { ids, dead_code: false })?;

        // Text formats show paths relative to the working directory; json and sarif keep the
        // project root.
        let text = !matches!(config.output_format, OutputFormat::Json | OutputFormat::Sarif);
        let llm = config.output_format == OutputFormat::Llm;
        let ctx = self.context(ix, hygiene.as_ref(), text);
        let mut report = timing::time("report", || Report::new(&findings, &*ctx));
        if ids && (in_scope.is_some() || filter.below_confidence > 0) {
            report.retain(|f| f.confidence >= config.min_confidence
                && in_scope.as_ref().is_none_or(|sc| sc.get(f.loc.file.0 as usize).copied().unwrap_or(false)));
        }
        let incomplete = self.incomplete(input, files_checked, hygiene.as_ref());
        if incomplete.empty {
            let under = if scope.is_empty() { &config.paths } else { scope };
            if !args.watching && (!self.loaded.scope.is_empty() || save.is_some()) {
                anyhow::bail!("no first-party Python files found under {} (check paths and exclusions)", DisplayPaths(under));
            }
            warn(format_args!("no first-party Python files found under {}", DisplayPaths(under)));
        }
        if save.is_some() && incomplete.any() {
            anyhow::bail!("some requested inputs could not be analysed, leaving the baseline unchanged");
        }
        let mut closed = false;
        let status = if let Some(path) = save {
            save_baseline(&report, path)?;
            if !crate::quiet() {
                let _ = writeln!(io::stderr().lock(), "pymapper: saved {} finding(s) to baseline {}", report.len(), path.display());
            }
            output::ExitStatus::Clean
        } else {
            if let Some(b) = &self.baseline {
                report.apply_baseline(b);
            }
            let mut opts = Options::from_config(config, args.output_file.is_none() && io::stdout().is_terminal());
            opts.footer = !crate::quiet();
            let notes = ReportNotes::new(self, &modes, files_checked, files_total);
            let summary = Summary { files_checked, filter, notes: RunNotes {
                incomplete, ..notes.as_run_notes(self.plan.deps_only, args)
            } };
            // A closed pipe (`pymapper check | head`) is not an error (`Outcome::Closed`); the
            // exit status still reflects the findings.
            let outcome = timing::time("output", || write_output(args.output_file.as_deref(), |out| {
                if args.statistics {
                    write_statistics(&report, opts.format, out)?;
                    return Ok(Outcome::Written);
                }
                let result = report.write(&opts, &summary, out)?;
                if result == Outcome::Written && opts.footer && text && !llm {
                    let note = Footnote { scope, base: &self.cwd, files_checked, files_total, plan: &self.plan };
                    write!(out, "{note}")?;
                }
                Ok(result)
            }))?;
            closed = outcome == Outcome::Closed;
            report.exit_status(opts.min_confidence)
        };
        let deps = hygiene.as_ref().filter(|_| args.stats).map(|h| {
            let count = (0..h.decls.len()).map(|u| h.decls.deps(u).len() as u64).sum();
            (h.stats, count)
        });
        Ok(Done {
            status,
            files_checked,
            files_total,
            findings: report.len(),
            baselined: report.baselined(),
            filter,
            dead,
            coverage,
            deps,
            modes,
            closed,
        })
    }
}

/// Open only once configuration and analysis have succeeded. A closed pipe stops watch mode.
fn write_output(path: Option<&Path>, write: impl FnOnce(&mut dyn Write) -> io::Result<Outcome>) -> anyhow::Result<Outcome> {
    let (mut file, mut stdout);
    let out: &mut dyn Write = match path {
        Some(p) => {
            file = std::fs::File::create(p).with_context(|| format!("cannot create output file {}", p.display()))?;
            &mut file
        }
        None => {
            stdout = io::stdout().lock();
            &mut stdout
        }
    };
    match write(out).and_then(|s| out.flush().map(|()| s)) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(Outcome::Closed),
        result => result.with_context(|| match path {
            Some(p) => format!("cannot write to {}", p.display()),
            None => "cannot write to stdout".to_string(),
        }),
    }
}

fn write_statistics(report: &Report<'_>, format: OutputFormat, out: &mut dyn Write) -> io::Result<()> {
    let mut counts = [0usize; rules::CODE_SPACE];
    for f in report.iter() {
        counts[f.rule.code() as usize] += 1;
    }
    let mut rows: Vec<_> = rules::all().filter(|d| counts[d.code as usize] != 0).collect();
    rows.sort_unstable_by_key(|d| (std::cmp::Reverse(counts[d.code as usize]), d.code));
    let json = format == OutputFormat::Json;
    if json {
        write!(out, "[")?;
    }
    for (i, def) in rows.iter().enumerate() {
        let count = counts[def.code as usize];
        let (code, name) = (def.rule(), def.name);
        let pairs = (code == rules::codes::DUPLICATE_CODE).then(|| report.duplicate_counts().0);
        if json {
            let sep = if i == 0 { "" } else { "," };
            write!(out, r#"{sep}{{"code":"{code}","name":"{name}","count":{count}"#)?;
            if let Some(n) = pairs {
                write!(out, r#","pairs":{n}"#)?;
            }
            write!(out, "}}")?;
        } else {
            let tag = if def.preview() { " [preview]" } else { "" };
            write!(out, "{count:>6}  {code}  {name}{tag}")?;
            if let Some(n) = pairs {
                let unit = if n == 1 { "pair" } else { "pairs" };
                write!(out, " ({n} {unit})")?;
            }
            writeln!(out)?;
        }
    }
    if json {
        writeln!(out, "]")?;
    }
    Ok(())
}

/// Owned text behind the [`RunNotes`] of the llm header: the root as reached from the working
/// directory, the dead-code mode per unit, the skipped rules and the path filter.
#[derive(Default)]
struct ReportNotes {
    root: String,
    modes: Vec<String>,
    skipped: Vec<String>,
    filter: String,
}

impl ReportNotes {
    /// `modes`: the lines of `analyse` (`<unit dir>: <mode> (<why>)`, `.` for the root unit);
    /// a single unit's line loses its `.: ` prefix.
    fn new(setup: &Setup, modes: &[String], files_checked: u32, files_total: u32) -> ReportNotes {
        let format = setup.config().output_format;
        if !matches!(format, OutputFormat::Llm | OutputFormat::Human) {
            return ReportNotes::default();
        }
        let modes = match modes {
            [one] => vec![one.strip_prefix(".: ").unwrap_or(one).to_owned()],
            _ => modes.to_vec(),
        };
        if format == OutputFormat::Human {
            return ReportNotes { modes, ..ReportNotes::default() };
        }
        let root = RelPath(setup.root(), &setup.cwd).to_string();
        let skipped = setup.plan.groups().iter().map(|g| format!("{}: {}", CodeList(&g.codes), g.reason.short())).collect();
        let mut filter = String::new();
        if !setup.scope.is_empty() {
            for (i, p) in setup.scope.iter().enumerate() {
                if i > 0 {
                    filter.push_str(", ");
                }
                filter.push_str(&RelPath(p, &setup.cwd).to_string());
            }
            filter.push_str(&format!(" ({files_checked} of {files_total} first-party files)"));
        }
        ReportNotes { root, modes, skipped, filter }
    }

    fn as_run_notes<'a>(&'a self, deps_only: bool, args: &'a OutputArgs) -> RunNotes<'a> {
        let command = if deps_only { "check --select dependencies" } else { "check" };
        let verification = match args.explain_args.as_deref() {
            Some("") => output::Verification::Local,
            Some(s) => output::Verification::Args(s),
            None => output::Verification::Manual,
        };
        RunNotes {
            command, root: &self.root, modes: &self.modes, skipped: &self.skipped, filter: &self.filter,
            exit_zero: args.exit_zero, verification, ..RunNotes::default()
        }
    }
}

/// Prints the `--stats` report of one check.
pub(crate) fn print_stats(t0: Instant, setup: &Setup, input: &Input<'_>, done: &Done, extra: &Extra<'_>) {
    let ix = input.ix;
    let s = ix.stats();
    let mut counters = vec![
        ("files", s.files),
        ("first_party_files", u64::from(done.files_total)),
        ("files_checked", u64::from(done.files_checked)),
        ("loc", s.lines),
        ("bytes", s.bytes),
        ("facts_bytes", ix.facts().row_bytes() as u64),
        ("metrics_bytes", (ix.metrics().len() * pymapper_core::extract::MetricsTable::ROW_BYTES) as u64),
        ("nodes", u64::from(ix.node_count())),
        ("rules_run", u64::from(setup.plan.ran)),
        ("rules_skipped", setup.plan.skipped.len() as u64),
        ("findings", done.findings as u64),
        ("suppressed", u64::from(done.filter.suppressed)),
        ("below_confidence", u64::from(done.filter.below_confidence)),
        ("baselined", u64::from(done.baselined)),
        ("walk_errors", extra.walk_errors as u64),
        ("read_errors", ix.read_errors().len() as u64),
        ("threads", rayon::current_num_threads() as u64),
    ];
    if let Some(roots) = input.roots && !roots.dists.is_empty() {
        counters.push(("distribution_cache_hits", roots.dists.metadata_hits() as u64));
    }
    if let Some(d) = &done.dead {
        counters.extend([
            ("deadcode.units", u64::from(d.units)),
            ("deadcode.library", u64::from(d.library_units)),
            ("deadcode.application", u64::from(d.units - d.library_units)),
        ]);
    }
    if let Some(cs) = extra.cache {
        counters.extend([("cache_hits", cs.hits + cs.verified), ("cache_misses", cs.misses), ("cache_written_kb", cs.written_bytes / 1000)]);
    }
    if let Some((hs, count)) = done.deps {
        counters.extend([
            ("units", u64::from(input.units.len())),
            ("declared_dependencies", count),
            ("third_party_imports", u64::from(hs.third_party_rows)),
            ("undeclared_unit_files", u64::from(hs.undeclared_files)),
            ("metadata_reads", u64::from(hs.metadata_reads)),
            ("entry_point_reads", u64::from(hs.entry_point_reads)),
        ]);
    }
    if let Some(s) = &done.coverage {
        counters.extend([
            ("coverage_files", u64::from(s.report_files)),
            ("coverage_matched", u64::from(s.matched)),
            ("coverage_executed", u64::from(s.executed)),
            ("coverage_not_executed", u64::from(s.not_executed)),
        ]);
    }
    if let Some(d) = &done.dead
        && done.coverage.is_some()
    {
        counters.extend([("deadcode.executed", d.executed), ("deadcode.lowered", d.not_executed)]);
    }
    if let Some(ce) = extra.config_evidence {
        counters.extend([("config_files", u64::from(ce.stats.files)), ("config_files_cached", u64::from(ce.stats.cached))]);
    }
    crate::stats::report(t0.elapsed(), &counters);
    let mut err = io::stderr().lock();
    for group in setup.plan.groups() {
        let _ = writeln!(err, "  skipped {}: {}", CodeList(&group.codes), group.reason.why());
    }
    // One line per project unit: its dead-code mode and the deciding evidence.
    for line in &done.modes {
        let _ = writeln!(err, "  deadcode.mode {line}");
    }
}

/// Paths joined by `, ` for messages.
struct DisplayPaths<'a>(&'a [PathBuf]);

impl std::fmt::Display for DisplayPaths<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, p) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}", p.display())?;
        }
        Ok(())
    }
}

/// Per file: whether it lies under one of the positional paths (`None`: no paths, everything
/// is in scope). Component-wise prefix tests on first-party files only; O(files * paths).
pub(crate) fn file_scope(ix: &Index, scope: &[PathBuf]) -> Option<Vec<bool>> {
    if scope.is_empty() {
        return None;
    }
    let mut out = vec![false; ix.file_count() as usize];
    for (f, slot) in out.iter_mut().enumerate() {
        let f = f as u32;
        if ix.file_origin(f) == Origin::FirstParty {
            let path = ix.file_path(f);
            *slot = scope.iter().any(|s| path.starts_with(s));
        }
    }
    Some(out)
}

/// First-party files loaded: `(in scope, total)`.
pub(crate) fn first_party_files(ix: &Index, in_scope: Option<&[bool]>) -> (u32, u32) {
    let mut checked = 0;
    let mut total = 0;
    for f in 0..ix.file_count() {
        if ix.file_origin(f) == Origin::FirstParty {
            total += 1;
            if in_scope.is_none_or(|sc| sc[f as usize]) {
                checked += 1;
            }
        }
    }
    (checked, total)
}

/// `path` (absolute) relative to `base` (absolute), with `../` steps where needed; as the
/// paths of the text formats.
pub(crate) struct RelPath<'a>(pub &'a Path, pub &'a Path);

impl std::fmt::Display for RelPath<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let b = self.1.as_os_str().as_bytes();
        let b = if b == b"/" { b } else { b.strip_suffix(b"/").unwrap_or(b) };
        let mut out = Vec::new();
        output::push_relative(self.0.as_os_str().as_bytes(), b, &mut out);
        f.write_str(&String::from_utf8_lossy(&out))
    }
}

/// `path` relative to the project root when below it, else as is.
pub(crate) fn display_rel<'p>(path: &'p Path, root: &Path) -> std::path::Display<'p> {
    match path.strip_prefix(root) {
        Ok(rel) if !rel.as_os_str().is_empty() => rel.display(),
        _ => path.display(),
    }
}

/// Warns about one malformed or unknown code of an inline suppression (`code` empty: an empty
/// list). Never fatal: the directive just suppresses less than intended.
fn warn_bad_suppression(ix: &Index, root: &Path, f: u32, line: u32, code: &[u8], kind: BadCodeKind) {
    warn_bad_code(display_rel(ix.file_path(f), root), line, code, kind);
}

/// [`warn_bad_suppression`] for a display path.
pub(crate) fn warn_bad_code(path: impl std::fmt::Display, line: u32, code: &[u8], kind: BadCodeKind) {
    let code = String::from_utf8_lossy(code);
    match kind {
        BadCodeKind::Malformed if code.is_empty() => warn(format_args!(
            "{path}:{line}: empty `# pymapper: ignore[]` suppresses nothing (list codes, or use a bare `# pymapper: ignore`)"
        )),
        BadCodeKind::Malformed => match code.parse::<RuleSelector>() {
            Err(e) if e.suggestion.is_some() => warn(format_args!(
                "{path}:{line}: invalid suppression code `{code}` suppresses nothing; did you mean `{}`?",
                e.suggestion.unwrap_or_default()
            )),
            _ => warn(format_args!(
                "{path}:{line}: `{code}` is not a pymapper rule code (expected `ALL` or `PM` followed by up to 3 digits) and suppresses nothing"
            )),
        },
        BadCodeKind::Unknown => warn(format_args!("{path}:{line}: suppression code `{code}` matches no known rule")),
    }
}

/// Reads the coverage report at `path` and maps it to `ix`; warns when it matches no analysed
/// file or looks stale.
fn load_coverage(ix: &Index, path: &Path, root: &Path) -> anyhow::Result<Coverage> {
    let c = Coverage::load(ix, path, root).with_context(|| format!("invalid coverage report {}", path.display()))?;
    let s = c.stats();
    if s.matched == 0 && s.report_files > 0 {
        let first = String::from_utf8_lossy(c.first_unmatched().unwrap_or_default());
        warn(format_args!(
            "coverage report {} matches no analysed file (first path: {first}); it is ignored",
            path.display()
        ));
    }
    if s.stale_files > 0 {
        warn(format_args!(
            "coverage report {}: ignored {} stale file(s) with out-of-range lines (rerun the tests and `coverage json`)",
            path.display(),
            s.stale_files
        ));
    }
    Ok(c)
}

/// Runs every analysis with an enabled rule and returns their findings (unfiltered), the
/// dead-code result (when that pass ran) and, with `describe_modes`, one line per project
/// unit with files describing its dead-code mode and why. `coverage`: dead-code evidence from
/// a coverage report.
fn analyse(
    config: &Config,
    engine: &RuleEngine,
    p: &Input<'_>,
    coverage: Option<&Coverage>,
    scope: &[PathBuf],
    fps: Option<Fingerprints>,
    describe_modes: bool,
) -> anyhow::Result<(Findings, Option<DeadCode>, Vec<String>)> {
    let (ix, imp) = (p.ix, p.imp);
    let mut out = Findings::new();
    if engine.should_run(Pass::Hotspot) {
        timing::time("hotspot", || hotspot::analyse(ix, engine, &mut out));
    }
    if engine.should_run(Pass::Cycles) {
        let opts = cycles::CycleOptions::from_config(config);
        timing::time("cycles", || cycles::analyse(ix, imp, &opts, &mut out));
    }
    if engine.should_run(Pass::Layers) && !config.contracts.is_empty() {
        let r = timing::time("layers", || layers::analyse(ix, imp, &config.contracts, &mut out));
        for m in &r.missing {
            let contract = &config.contracts[m.contract as usize];
            let required = match &contract.kind {
                ContractKind::Forbidden { source, .. } => {
                    if !engine.is_enabled(FORBIDDEN_IMPORT) {
                        continue;
                    }
                    source.contains(&m.name)
                }
                ContractKind::Independence { .. } => engine.is_enabled(INDEPENDENCE_VIOLATION),
                ContractKind::Layers { containers, independent_siblings, .. } => {
                    containers.is_empty() && (engine.is_enabled(LAYER_VIOLATION)
                        || (*independent_siblings && engine.is_enabled(INDEPENDENCE_VIOLATION)))
                }
            };
            if required {
                anyhow::bail!("contract `{}`: source `{}` matches no analysed module", contract.name, m.name);
            }
            warn(format_args!("contract `{}`: module `{}` matches no analysed module", contract.name, m.name));
        }
    }
    let god_class = engine.should_run(Pass::Coupling) && engine.is_enabled(GOD_CLASS);
    let dead_code = engine.should_run(Pass::DeadCode);
    let mut dead = None;
    let mut modes = Vec::new();
    // Call resolution is the most expensive semantic pass: only when a rule needs it (and
    // the caller did not resolve already).
    let owned = (p.calls.is_none() && (god_class || dead_code)).then(|| resolve_calls(ix, imp));
    let calls = if god_class || dead_code { p.calls.or(owned.as_ref()) } else { None };
    if engine.should_run(Pass::Coupling) {
        let cg = match &calls {
            Some(c) if god_class => Some(timing::time("graph.build", || coupling::class_call_graph(ix, c))),
            _ => None,
        };
        timing::time("coupling", || coupling::analyse(ix, imp, cg.as_ref(), engine, &mut out));
    }
    if let (true, Some(calls)) = (dead_code, &calls) {
        if config.mode == pymapper_core::config::Mode::Auto {
            for (dir, _) in &config.unit_modes {
                if p.units.unit_at(dir).is_none() {
                    warn(format_args!("`unit-modes` directory `{}` matches no project unit", dir.display()));
                }
            }
        }
        let matcher = config.entrypoint_matcher();
        let scripts = DeadCodeOptions::project_scripts(config, p.units);
        let mut opts = DeadCodeOptions::from_config(config, &matcher, Some(p.units), &scripts)
            .with_config_evidence(p.config_evidence)
            .with_coverage(coverage);
        let native = if config.analysis.native_files.is_empty() {
            Vec::new()
        } else {
            timing::time("native", || deadcode::native::read(ix, imp, &config.analysis.native_files))
                .map_err(|error| anyhow::anyhow!("cannot read native evidence: {error}"))?
        };
        opts.native = &native;
        opts.explicit = scope;
        let dc = timing::time("deadcode", || deadcode::analyse(ix, imp, calls, &opts, engine, &mut out));
        if engine.enabled().iter().any(|r| matches!(r.code(), 401..=405)) {
            warn_no_entry_points(&dc, p.units, scope, config.analysis.production_only);
        }
        for (key, pattern) in matcher.unmatched() {
            warn(format_args!(
                "entrypoint pattern `{pattern}` (`entrypoints.{key}`) matches nothing in the project{}",
                if key == "names" { "; name patterns match a bare name (`main`), a qualified id (`pkg.mod:func`) or a module (`pkg.mod`)" } else { "" }
            ));
        }
        if describe_modes {
            let m = dc.modes();
            for u in (0..m.units()).filter(|&u| dc.unit_flags(u) & unit_flags::FILES != 0) {
                let dir = p.units.dir(u).strip_prefix(p.units.dir(0)).unwrap_or(p.units.dir(u));
                let mut line = if dir.as_os_str().is_empty() { String::from(".: ") } else { format!("{}: ", dir.display()) };
                m.describe(ix, p.units, p.units.dir(0), u, &mut line);
                if config.auto_presets {
                    let presets: Vec<_> = p.units.presets(u).iter()
                        .filter(|&&p| !config.analysis.production_only || p != pymapper_core::config::Preset::Pytest)
                        .map(|p| p.as_str()).collect();
                    if !presets.is_empty() {
                        line.push_str(" (auto presets ");
                        line.push_str(&presets.join(", "));
                        line.push(')');
                    }
                }
                if config.analysis.production_only {
                    line.push_str(" (production only)");
                }
                modes.push(line);
            }
        }
        dead = Some(dc);
    }
    drop(owned);
    if let (Some(params), Some(fps)) = (DupesParams::from_engine(engine), fps) {
        timing::time("dupes", || dupes::analyse_with_paths(ix, fps, &params, scope, &mut out));
    }
    Ok((out, dead, modes))
}

/// Warns once per application-mode unit without any entry point (every definition in it looks
/// unused), or once for the project when the mode is forced and no unit has one. With
/// positional paths, only units overlapping them are mentioned.
fn warn_no_entry_points(dc: &DeadCode, units: &ProjectUnits, scope: &[PathBuf], production_only: bool) {
    let modes = dc.modes();
    let affected = dc.units_without_entry_points().count();
    let with_files = (0..modes.units()).filter(|&u| dc.unit_flags(u) & unit_flags::FILES != 0).count();
    let warn_unit = |dir: &Path| {
        let entries = if production_only { "or entrypoint rules, tests excluded" } else { "entrypoint rules or tests" };
        warn(format_args!(
            "no entry points found in {} (no __main__ guard, [project.scripts], {entries}); \
             every definition will look unused. Consider --mode library or [entrypoints]",
            dir.display()
        ))
    };
    if modes.forced() && affected > 0 && affected == with_files {
        warn_unit(units.dir(0));
        return;
    }
    for u in dc.units_without_entry_points() {
        let dir = units.dir(u);
        if scope.is_empty() || scope.iter().any(|s| s.starts_with(dir) || dir.starts_with(s)) {
            warn_unit(dir);
        }
    }
}

/// `per-file-ignores` patterns compiled once each (gitignore syntax, relative to the project
/// root). An invalid pattern is a configuration error.
pub(crate) fn compile_per_file_ignores(config: &Config) -> anyhow::Result<Vec<Gitignore>> {
    let mut out = Vec::with_capacity(config.rules.per_file_ignores.len());
    for e in &config.rules.per_file_ignores {
        Gitignore::check_pattern(e.pattern.as_bytes())
            .map_err(|err| anyhow::anyhow!("invalid `rules.per-file-ignores` pattern `{}`: {err}", e.pattern))?;
        out.push(Gitignore::from_patterns(&[e.pattern.as_bytes()]));
    }
    Ok(out)
}

/// Whether a `per-file-ignores` pattern matches file `f`: its path relative to the project
/// root, or one of its parent directories (as an excluded directory excludes its contents).
/// Files outside the root are matched by their absolute path without the leading `/`.
pub(crate) fn per_file_matches(ix: &Index, root: &Path, gi: &Gitignore, f: FileId) -> bool {
    if f.0 >= ix.file_count() {
        return false;
    }
    per_file_path_matches(ix.file_path(f.0), root, gi)
}

/// [`per_file_matches`] for a path (absolute).
pub(crate) fn per_file_path_matches(path: &Path, root: &Path, gi: &Gitignore) -> bool {
    let p = path.as_os_str().as_bytes();
    let rel = match p.strip_prefix(root.as_os_str().as_bytes()) {
        Some([b'/', rest @ ..]) => rest,
        _ => p.strip_prefix(b"/").unwrap_or(p),
    };
    // Directories first, shallowest first: a match on a parent covers everything below.
    for (i, &c) in rel.iter().enumerate() {
        if c == b'/' && gi.matched(&rel[..i], true) == Match::Ignore {
            return true;
        }
    }
    gi.matched(rel, false) == Match::Ignore
}

pub(crate) fn read_baseline(path: &Path) -> anyhow::Result<Baseline> {
    let text = std::fs::read(path).with_context(|| {
        format!("cannot read baseline {} (create it with `pymapper check --baseline FILE --update-baseline`)", path.display())
    })?;
    Baseline::parse(&text).with_context(|| format!("invalid baseline {}", path.display()))
}

/// Writes the baseline of `report` to `path` atomically (temporary file + rename).
pub(crate) fn save_baseline(report: &Report<'_>, path: &Path) -> anyhow::Result<()> {
    // Per-process temp name: concurrent saves to the same baseline must not share it.
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let res = (|| -> anyhow::Result<()> {
        let mut file = io::BufWriter::new(std::fs::File::create(&tmp)?);
        report.write_baseline(&mut file)?;
        file.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.with_context(|| format!("cannot write baseline {}", path.display()))
}
