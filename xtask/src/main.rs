//! Dev tooling for pymapper. Run with `cargo xtask <command>`. Never shipped.
//!
//! Exit codes: 0 ok, 1 findings (e.g. benchmark regressions), 2 usage or fatal error.

mod bench;
mod build;
mod diff_ruff;
mod digest;
mod evaluate;
mod fuzz;
mod lexdump;

use std::io::Write;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Exit code for a usage or fatal error (clap also uses 2 for usage errors).
const EXIT_ERROR: u8 = 2;

#[derive(Parser)]
#[command(name = "xtask", about = "pymapper dev tooling")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Measure time and peak RSS on the benchmark corpora (docs/benchmarks.md).
    Bench(bench::Args),
    /// Compare the CLI output against manually labelled Python projects.
    Evaluate(evaluate::Args),
    /// Internal: one measured run in a fresh process; prints a JSON record on stdout.
    #[command(hide = true)]
    BenchRun(bench::RunArgs),
    /// Compare extracted facts/metrics against ruff's parser.
    DiffRuff(diff_ruff::Args),
    /// Hash everything the front end extracts from a corpus (equivalence check for optimisations).
    FactsDigest(digest::Args),
    /// Dump lexer tokens in CPython tokenize categories (for xtask/scripts/lexdiff.py).
    #[command(hide = true)]
    LexDump(lexdump::Args),
    /// Mutation-fuzz the lexer/parser (docs/fuzz.md).
    Fuzz(fuzz::Args),
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match &cli.command {
        Command::Bench(args) => bench::run(args),
        Command::Evaluate(args) => evaluate::run(args),
        Command::BenchRun(args) => bench::run_child(args),
        Command::DiffRuff(args) => diff_ruff::run(args),
        Command::LexDump(args) => lexdump::run(args),
        Command::FactsDigest(args) => digest::run(args),
        Command::Fuzz(args) => fuzz::run(args),
    };
    match result {
        Ok(code) => code,
        Err(err) => {
            // Ignore write failures: stderr may be closed and there is nowhere else to report.
            let _ = writeln!(std::io::stderr().lock(), "xtask: error: {err:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}
