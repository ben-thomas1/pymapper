//! CLI entry point. Exit codes: 0 clean, 1 findings or no path, 2 usage or fatal error.

mod cmd;
mod pipeline;
mod stats;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;

use anyhow::{Context, ensure};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use pymapper_core::config::{ColorChoice, Overrides};

pub(crate) const EXIT_ERROR: u8 = 2;

#[derive(Parser)]
#[command(name = "pymapper", version, about = "A fast whole-program analyser for Python.",
    after_help = "For help with a specific command, see: pymapper help <command>.")]
struct Cli {
    #[command(subcommand)]
    command: Command,
    #[command(flatten)]
    globals: Globals,
}

#[derive(clap::Args)]
#[group(multiple = true)]
struct Globals {
    /// Show progress and phase timings.
    #[arg(short, long, global = true, help_heading = "Log levels", conflicts_with_all = ["quiet", "silent"])]
    verbose: bool,
    /// Print diagnostics without the check summary or warnings.
    #[arg(short, long, global = true, help_heading = "Log levels", conflicts_with = "silent")]
    quiet: bool,
    /// Silence console output, preserving the exit status.
    #[arg(short, long, global = true, help_heading = "Log levels")]
    silent: bool,
    #[command(flatten)]
    paths: Paths,
    /// Ignore configuration files.
    #[arg(long, global = true, help_heading = "Global options")]
    isolated: bool,
    /// Control coloured output (auto, always, never).
    #[arg(long, global = true, value_name = "WHEN", help_heading = "Global options")]
    color: Option<ColorChoice>,
}

#[derive(Args)]
struct Paths {
    /// Change directory before resolving paths. Repeat to descend further.
    #[arg(short = 'C', long, value_name = "DIR", help_heading = "Global options")]
    directory: Vec<PathBuf>,
    /// TOML configuration file or KEY=VALUE override. Repeat for multiple overrides.
    #[arg(long, alias = "set", value_name = "CONFIG", help_heading = "Global options")]
    config: Vec<String>,
}

// Clap propagates only the last subcommand's values for repeatable global options.
// Collect these two at each level so e.g. -C repo check -C src descends twice.
fn parse() -> Cli {
    let mut command = Cli::command().mut_subcommands(|cmd| {
        Paths::augment_args(cmd.mut_subcommands(Paths::augment_args))
    });
    let mut matches = command.get_matches_mut();
    // Summary is the implicit query. Never silently drop its arguments before another query.
    if let Some(analyze) = matches.subcommand_matches("analyze")
        && let Some(sub) = analyze.subcommand_name()
    {
        let misplaced = command.find_subcommand("analyze").expect("registered query").get_arguments().any(|arg| {
            let id = arg.get_id().as_str();
            !arg.is_global_set() && !matches!(id, "directory" | "config")
                && analyze.value_source(id) == Some(clap::parser::ValueSource::CommandLine)
        });
        if misplaced {
            command.error(clap::error::ErrorKind::ArgumentConflict, format!("place query options after `analyze {sub}`")).exit();
        }
    }
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    while let Some((_, sub)) = matches.remove_subcommand() {
        let paths = Paths::from_arg_matches(&sub).unwrap_or_else(|e| e.exit());
        cli.globals.paths.directory.extend(paths.directory);
        cli.globals.paths.config.extend(paths.config);
        matches = sub;
    }
    cli
}

#[derive(Subcommand)]
enum Command {
    /// Check a Python project for problems.
    #[command(after_help = "Examples:\n  pymapper check --all --preview\n  pymapper check --select cycles --select deadcode\n  pymapper check src --output-format json")]
    Check(Box<cmd::check::Args>),
    /// Publish saved-project diagnostics to an editor over LSP on stdin/stdout.
    Server(Box<cmd::config::AnalysisArgs>),
    /// Explain a rule or list all available rules.
    Rule(cmd::rule::Args),
    /// Explain a finding or symbol in the current project.
    Explain(Box<cmd::explain::Args>),
    /// Explore the structure and dependencies of a Python project.
    #[command(subcommand_precedence_over_arg = true)]
    Analyze(Box<Analyze>),
    /// List or describe configuration options.
    Config(cmd::config::Args),
    /// Display pymapper's version.
    Version,
}

#[derive(clap::Args)]
struct Analyze {
    #[command(subcommand)]
    command: Option<Query>,
    #[command(flatten)]
    summary: cmd::summary::Args,
}

#[derive(Subcommand)]
enum Query {
    /// Summarise project size, resolution and hotspots (default).
    Summary(cmd::summary::Args),
    /// Find callers of a symbol.
    Callers(cmd::callers::Args),
    /// Find symbols called by a symbol.
    Callees(cmd::callees::Args),
    /// Find code affected by changing a symbol.
    Impact(cmd::impact::Args),
    /// Explore imports and dependents.
    Imports(cmd::imports::Args),
    /// Find a shortest call or import path.
    Path(cmd::path::Args),
    /// Inspect import cycles and recursion.
    Cycles(cmd::cycles::Args),
    /// Inspect installed dependencies, usage and scorecards.
    Deps(cmd::deps::Args),
}

// One command per process. Resolve global CLI options before starting workers or watch mode.
struct Settings {
    overrides: Overrides,
    changed_dir: bool,
    quiet: bool,
    verbose: bool,
}
static SETTINGS: OnceLock<Settings> = OnceLock::new();

fn settings() -> &'static Settings {
    SETTINGS.get().expect("global options set before dispatch")
}

fn quiet() -> bool {
    settings().quiet
}

fn verbose() -> bool {
    settings().verbose
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let g = cli.globals;
    if g.silent {
        ensure!(!matches!(cli.command, Command::Server(_)), "server requires stdout for editor messages");
        use std::os::fd::AsRawFd;
        let sink = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
        for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            // SAFETY: sink is open, and no workers or output streams have started yet.
            if unsafe { libc::dup2(sink.as_raw_fd(), fd) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
        }
    }
    let changed_dir = !g.paths.directory.is_empty();
    for dir in g.paths.directory {
        std::env::set_current_dir(&dir).with_context(|| format!("cannot change directory to {}", dir.display()))?;
    }
    let mut overrides = Overrides { color: g.color, isolated: g.isolated, ..Overrides::default() };
    for arg in g.paths.config {
        if arg.contains('=') {
            overrides.set.push(arg);
        } else {
            ensure!(!g.isolated, "--isolated cannot be used with a configuration file");
            ensure!(overrides.config_file.is_none(), "only one --config file may be supplied");
            overrides.config_file = Some(arg.into());
        }
    }
    SETTINGS.set(Settings { overrides, changed_dir, quiet: g.quiet || g.silent, verbose: g.verbose }).ok().expect("one invocation");
    match cli.command {
        Command::Check(args) => cmd::check::run(*args),
        Command::Server(args) => cmd::check::server::run(*args),
        Command::Explain(args) => cmd::explain::run(*args),
        Command::Rule(args) => cmd::rule::run(args),
        Command::Config(args) => cmd::config::run(args),
        Command::Version => cmd::config::print_text(concat!("pymapper ", env!("CARGO_PKG_VERSION"), "\n")),
        Command::Analyze(args) => match args.command.unwrap_or(Query::Summary(args.summary)) {
            Query::Summary(a) => cmd::summary::run(a),
            Query::Callers(a) => cmd::callers::run(a),
            Query::Callees(a) => cmd::callees::run(a),
            Query::Impact(a) => cmd::impact::run(a),
            Query::Path(a) => cmd::path::run(a),
            Query::Imports(a) => cmd::imports::run(a),
            Query::Cycles(a) => cmd::cycles::run(a),
            Query::Deps(a) => cmd::deps::run(a),
        },
    }
}

fn main() -> ExitCode {
    match run(parse()) {
        Ok(code) => code,
        Err(err) => {
            let _ = writeln!(std::io::stderr().lock(), "pymapper: error: {err:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}
