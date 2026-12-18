//! Loading for the query subcommands: flags, the whole-program load and symbol resolution.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Context;

use pymapper_core::config::{Config, OutputFormat};
use pymapper_core::analysis::cycles::CycleOptions;
use pymapper_core::index::{FileId, Index, NodeId};
use pymapper_core::query::{LookupOptions, Match, Query, QueryOptions, Resolved, Scope, WalkOptions};
use pymapper_core::resolve::Confidence;
use pymapper_core::timing;

use super::render::{Writer, finish};
use crate::cmd::config::LoadArgs;
use crate::pipeline::{self, Project, warn};

/// Flags shared by every query subcommand.
#[derive(clap::Args)]
pub struct QueryFlags {
    #[command(flatten)]
    pub config: LoadArgs,
    /// Print phase timings, counters and peak RSS to stderr.
    #[arg(long)]
    pub stats: bool,
}

#[derive(clap::Args)]
pub struct RowFlags {
    #[command(flatten)]
    pub query: QueryFlags,
    /// Maximum rows to display (0 = all).
    #[arg(long, value_name = "N")]
    pub limit: Option<u32>,
}

/// Flags of the call graph walks (`callers`, `callees`, `impact`).
#[derive(clap::Args, Clone, Copy)]
pub struct WalkFlags {
    /// Least sure call edges followed: certain, likely or possible (every resolved edge).
    #[arg(long, value_name = "LEVEL", default_value = "possible", value_parser = parse_conf)]
    pub edges: Confidence,
    /// Do not follow override edges (a base method to its overrides: dynamic dispatch).
    #[arg(long)]
    pub no_overrides: bool,
    /// What the symbol covers: auto (a function itself, anything else its whole subtree),
    /// node (the node only) or subtree.
    #[arg(long, value_name = "SCOPE", default_value = "auto", value_parser = parse_scope)]
    pub scope: Scope,
}

/// Rows a query prints without `--limit` (text formats; llm output uses the `limit` option).
pub const DEFAULT_ROWS: usize = 200;

impl WalkFlags {
    /// Walk options for `depth` hops (no node limit: `--limit` bounds the rows printed).
    pub fn walk(&self, depth: u32) -> WalkOptions {
        WalkOptions { depth, min_conf: self.edges, overrides: !self.no_overrides, scope: self.scope, limit: usize::MAX }
    }

}

/// Parses a call edge confidence (`certain`, `likely`, `possible`).
pub fn parse_conf(s: &str) -> Result<Confidence, String> {
    match s {
        "certain" => Ok(Confidence::Certain),
        "likely" => Ok(Confidence::Likely),
        "possible" => Ok(Confidence::Possible),
        _ => Err(format!("`{s}` is not a confidence level (expected certain, likely or possible)")),
    }
}

fn parse_scope(s: &str) -> Result<Scope, String> {
    match s {
        "auto" => Ok(Scope::Auto),
        "node" => Ok(Scope::Node),
        "subtree" => Ok(Scope::Subtree),
        _ => Err(format!("`{s}` is not a scope (expected auto, node or subtree)")),
    }
}

/// How a query renders its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// One fact per line (the human and concise formats).
    Text,
    /// The agent layout (`--llm`): header, blind spots, grouped rows, trailer, next step.
    Llm,
    /// One JSON document.
    Json,
}

/// A loaded program, ready for queries.
pub struct Session {
    t0: Instant,
    stats: bool,
    pub config: Config,
    pub root: PathBuf,
    pub project: Project,
    /// Safe, shell-quoted project options and paths to append to suggested commands.
    pub hints: Option<String>,
    pub mode: Mode,
    /// Shorthand for `mode == Mode::Json`.
    pub json: bool,
    /// Working directory: the base of displayed paths in the text and llm modes (JSON keeps
    /// the project root).
    pub cwd: PathBuf,
    /// Rows printed (closest / heaviest first; `impact`: call rows and importers together):
    /// `--limit` (0 = every row), else the `limit` option in llm output, else
    /// [`DEFAULT_ROWS`].
    pub row_limit: usize,
    /// Per file: under the positional paths (`None`: no filter).
    in_scope: Option<Vec<bool>>,
    /// Bit set over nodes (with a filter): the package/module nodes with a file in scope at
    /// or below them, so file-less nodes are answered in O(1).
    nodes_in_scope: Vec<u64>,
}

/// The bit set of [`Session::nodes_in_scope`]: one bottom-up pass over the nodes (reverse
/// pre-order: children before their parent), O(V) time and V / 8 bytes.
fn scope_bits(ix: &Index, files: &[bool]) -> Vec<u64> {
    let mut bits = vec![0u64; (ix.node_count() as usize).div_ceil(64)];
    let has = |bits: &[u64], v: NodeId| bits[(v / 64) as usize] & (1 << (v % 64)) != 0;
    for v in (0..ix.node_count()).rev() {
        // Packages and modules only: no package or module lies below a class or function.
        if ix.kind(v).is_def() {
            continue;
        }
        if ix.file(v).is_some_and(|f| files[f as usize]) {
            bits[(v / 64) as usize] |= 1 << (v % 64);
        }
        if has(&bits, v)
            && let Some(p) = ix.parent(v)
        {
            bits[(p / 64) as usize] |= 1 << (p % 64);
        }
    }
    bits
}

impl Session {
    /// Loads the same project and explicit targets as `check`.
    /// Positional paths also filter the query results. Configuration errors, paths that do not exist
    /// and the `sarif` / `github` formats are usage errors.
    pub fn open(name: &str, flags: QueryFlags, paths: Vec<PathBuf>, explicit_limit: Option<u32>) -> anyhow::Result<Session> {
        let t0 = Instant::now();
        let stats = flags.stats || crate::verbose();
        if stats {
            timing::enable(true);
        }
        let explicit = !paths.is_empty();
        let (mut loaded, hints) = timing::time("config", || flags.config.load(paths))?;
        let config_file = loaded.project.config_file.as_ref().map(|(p, _)| p.as_path());
        pipeline::require_paths(&loaded.scope, true, None)?;
        pipeline::require_paths(&loaded.config.paths, explicit, config_file)?;
        let cwd = std::env::current_dir().context("cannot determine the working directory")?;
        let mode = match loaded.config.output_format {
            OutputFormat::Human | OutputFormat::Concise => Mode::Text,
            OutputFormat::Llm => Mode::Llm,
            OutputFormat::Json => Mode::Json,
            other => anyhow::bail!("`pymapper analyze {name}` writes the human, llm, concise and json formats, not `{}`", other.as_str()),
        };
        let rows = match explicit_limit {
            Some(n) => n as usize,
            None if loaded.config.output_format == OutputFormat::Llm => loaded.config.limit as usize,
            None => DEFAULT_ROWS,
        };
        let row_limit = if rows == 0 { usize::MAX } else { rows };
        loaded.config.analysis.config_evidence = false;
        pipeline::configure_threads(loaded.config.threads)?;
        let project = pipeline::load(&loaded, Default::default());
        let config = loaded.config;
        let root = loaded.project.root;
        let mut scope = loaded.scope;
        for p in scope.iter().filter(|p| !p.starts_with(&root)) {
            warn(format_args!(
                "{} is outside the project root {} and is not loaded (run pymapper on it separately)",
                p.display(),
                root.display()
            ));
        }
        // A path covering the whole project (`.` at the root) filters nothing.
        if scope.iter().any(|s| root.starts_with(s)) {
            scope.clear();
        }
        let in_scope: Option<Vec<bool>> = (!scope.is_empty()).then(|| {
            let ix = &project.index;
            (0..ix.file_count()).map(|f| scope.iter().any(|s| ix.file_path(f).starts_with(s))).collect()
        });
        if in_scope.as_ref().is_some_and(|s| !s.contains(&true)) {
            let mut list = String::new();
            for (i, p) in scope.iter().enumerate() {
                if i > 0 {
                    list.push_str(", ");
                }
                list.push_str(&p.to_string_lossy());
            }
            warn(format_args!("no loaded Python files under {list}: every row is filtered out"));
        }
        let ix = &project.index;
        if !ix.facts().diags.is_empty() {
            let mut partial = 0;
            for f in 0..ix.file_count() {
                let diags = ix.file_facts(f).diags;
                if diags.is_empty() || !pymapper_core::extract::notebook::is_notebook(ix.file_path(f)) {
                    continue;
                }
                partial += 1;
                if partial <= 3 {
                    let problem = pymapper_core::extract::facts::diag_kind(ix.facts().diags.kind[diags.start as usize]);
                    warn(format_args!("{}: partial notebook analysis ({problem:?})", ix.file_path(f).display()));
                }
            }
            if partial > 3 {
                warn(format_args!("{} other notebooks have incomplete analysis", partial - 3));
            }
        }
        let nodes_in_scope = in_scope.as_deref().map_or_else(Vec::new, |s| scope_bits(&project.index, s));
        let json = mode == Mode::Json;
        Ok(Session { t0, stats, config, root, project, hints, mode, json, cwd, row_limit, in_scope, nodes_in_scope })
    }

    /// Resolve calls only for commands that inspect them.
    pub fn query(&self) -> Query<'_> {
        let opts = QueryOptions { cycles: CycleOptions::from_config(&self.config) };
        Query::from_imports(&self.project.index, &self.project.imports, opts)
    }

    /// Whether positional paths filter the output.
    #[inline]
    pub fn filtered(&self) -> bool {
        self.in_scope.is_some()
    }

    /// Whether file `f` lies under the positional paths (always without paths).
    #[inline]
    pub fn file_in_scope(&self, f: FileId) -> bool {
        self.in_scope.as_ref().is_none_or(|s| s[f as usize])
    }

    /// Whether node `v` is shown under the positional paths: its file is in scope, or for a
    /// node without a file (namespace package, distribution), some file below it is.
    pub fn node_in_scope(&self, v: NodeId) -> bool {
        let Some(s) = &self.in_scope else { return true };
        let ix = &self.project.index;
        match ix.file(v) {
            Some(f) => s[f as usize],
            None => self.nodes_in_scope[(v / 64) as usize] & (1 << (v % 64)) != 0,
        }
    }

    /// A writer over stdout for this session's format.
    pub fn writer<'w>(&'w self, sink: &'w mut dyn Write) -> Writer<'w> {
        // Text and llm paths are relative to the working directory, JSON paths to the root.
        let base = if self.json { &self.root } else { &self.cwd };
        Writer::new(&self.project.index, base, &self.project.roots, self.mode, sink)
    }

    /// Resolves the symbol argument `text`. On an ambiguous or unknown symbol, writes the
    /// candidates (stdout) and the error (stderr) and returns the exit code to end with.
    pub fn resolve(&self, q: &Query<'_>, name: &str, text: &str) -> anyhow::Result<Result<NodeId, ExitCode>> {
        let res = timing::time("lookup", || q.resolve(text.as_bytes(), &LookupOptions::default()));
        let (error, matches) = match res {
            Resolved::Unique(v) => return Ok(Ok(v)),
            Resolved::Ambiguous(m) => ("ambiguous", m),
            Resolved::NotFound(m) => ("not-found", m),
        };
        let mut stdout = io::stdout().lock();
        let mut w = self.writer(&mut stdout);
        w.candidates(name, text, error, &matches);
        finish(w)?;
        let mut err = io::stderr().lock();
        // Ignore write failures: stderr may be closed and there is nowhere else to report.
        let _ = if error == "ambiguous" {
            writeln!(
                err,
                "pymapper: error: `{text}` is ambiguous: {} matches{} (listed on stdout); pass a qualified id such as `{}`",
                matches.len(),
                if matches.len() >= LookupOptions::default().limit { " or more" } else { "" },
                Self::example(q, &matches)
            )
        } else if matches.is_empty() {
            writeln!(err, "pymapper: error: no symbol matches `{text}`")
        } else {
            writeln!(
                err,
                "pymapper: error: no symbol matches `{text}`; {} similar {} listed on stdout",
                matches.len(),
                if matches.len() == 1 { "name" } else { "names" }
            )
        };
        self.report_stats(q, &[("candidates", matches.len() as u64)]);
        Ok(Err(ExitCode::from(crate::EXIT_ERROR)))
    }

    fn example(q: &Query<'_>, m: &[Match]) -> String {
        m.first().map_or_else(String::new, |m| q.index().qid_string(m.node))
    }

    /// Prints `--stats` (phases, `counters`, standard counters, peak RSS) when requested.
    pub fn report_stats(&self, q: &Query<'_>, counters: &[(&str, u64)]) {
        if !self.stats {
            return;
        }
        let ix = &self.project.index;
        let s = ix.stats();
        let mut all = vec![
            ("files", s.files),
            ("loc", s.lines),
            ("nodes", u64::from(ix.node_count())),
            ("query_kb", (q.heap_bytes() / 1000) as u64),
            ("threads", rayon::current_num_threads() as u64),
        ];
        if let Some(calls) = q.resolved_calls() {
            all.push(("call_edges", calls.edges().len() as u64));
        }
        all.extend_from_slice(counters);
        if let Some(cs) = &self.project.cache {
            all.extend([("cache_hits", cs.hits + cs.verified), ("cache_misses", cs.misses)]);
        }
        crate::stats::report(self.t0.elapsed(), &all);
    }
}
