//! `pymapper analyze callers` subcommand: who calls a symbol (and, with `--depth`, their callers).
//! Shares its implementation with `callees` ([`run_walk`]).
//!
//! ```text
//!   load (as check) ──> calls ──> Query ──> resolve SYMBOL ──> BFS over reverse (forward)
//!   call edges up to --depth ──> PATHS filter ──> sites of the shown rows ──> text | llm | json
//! ```

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use pymapper_core::index::NodeId;
use pymapper_core::query::{CallCounts, Query, Scratch, Walk, WalkOptions};
use pymapper_core::timing;

use super::query::hops::{self, Side, WalkCounts};
use super::query::{RowFlags, Session, WalkFlags, Writer, finish, llm};

#[derive(clap::Args)]
pub struct Args {
    /// The symbol: a qualified id (pkg.mod:Class.method), a dotted name (pkg.mod.Class.method)
    /// or its last segments (Class.method, method). A class, module or package stands for
    /// everything in it (see --scope).
    symbol: String,
    /// Show only rows in these files and directories (default: everything). The whole project
    /// is loaded either way; config and project-root discovery start at the first.
    paths: Vec<PathBuf>,
    /// Hops from the symbol (1: direct only).
    #[arg(long, value_name = "N", default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    depth: u32,
    /// Follow every hop (overrides --depth).
    #[arg(long)]
    transitive: bool,
    #[command(flatten)]
    walk: WalkFlags,
    #[command(flatten)]
    flags: RowFlags,
}

pub fn run(args: Args) -> anyhow::Result<ExitCode> {
    run_walk(args, Side::Callers)
}

/// `callers` / `callees`: one walk, rows, a summary line.
pub fn run_walk(args: Args, side: Side) -> anyhow::Result<ExitCode> {
    let name = if side == Side::Callers { "callers" } else { "callees" };
    let s = Session::open(name, args.flags.query, args.paths, args.flags.limit)?;
    let q = s.query();
    let target = match s.resolve(&q, name, &args.symbol)? {
        Ok(v) => v,
        Err(code) => return Ok(code),
    };
    let depth = if args.transitive { u32::MAX } else { args.depth };
    let opts = args.walk.walk(depth);
    let mut scratch = Scratch::default();
    let walk = timing::time("query", || match side {
        Side::Callers => q.callers(target, &opts, &mut scratch),
        Side::Callees => q.callees(target, &opts, &mut scratch),
    });
    let mut stdout = io::stdout().lock();
    let mut w = s.writer(&mut stdout);
    if w.llm {
        let c = timing::time("output", || write_llm(&s, &q, &mut w, &walk, side, target, &opts, &args.symbol));
        finish(w)?;
        s.report_stats(&q, &[("reached", walk.hops.len() as u64), ("shown", c.rows.shown as u64)]);
        return Ok(ExitCode::SUCCESS);
    }
    let counts = timing::time("output", || {
        if w.json {
            w.json_header(name);
            w.key("target", false);
            w.symbol_object(target);
            w.key("depth", false);
            if depth == u32::MAX { w.str("null") } else { w.num(u64::from(depth)) }
            w.open_array("results");
        }
        let (counts, calls) = hops::write_rows(&s, &q, &mut w, &walk, side, s.row_limit, false);
        if w.json {
            w.close_array(counts.shown);
            w.key("summary", false);
            w.str("{");
            w.key("results", true);
            w.num(counts.matched as u64);
            hops::json_counts(&mut w, &counts);
            hops::json_calls(&mut w, calls);
            w.str("}");
            w.json_end();
        } else {
            describe_calls(&mut w, side, calls);
            w.str(" of ");
            hops::describe_target(&mut w, target);
            if depth == u32::MAX {
                w.str(", transitive");
            } else if depth > 1 {
                w.str(", up to depth ");
                w.num(u64::from(depth));
            }
            hops::filter_note(&mut w, &counts);
            w.end_line();
        }
        counts
    });
    finish(w)?;
    s.report_stats(&q, &[("reached", walk.hops.len() as u64), ("shown", counts.shown as u64)]);
    Ok(ExitCode::SUCCESS)
}

fn describe_calls(w: &mut Writer<'_>, side: Side, c: CallCounts) {
    let resolved = c.resolved();
    w.num(u64::from(resolved));
    if resolved == 0 || c.possible > 0 || c.dispatch_only > 0 {
        w.str(" resolved");
    }
    w.str(match (side, resolved == 1) {
        (Side::Callers, true) => " caller",
        (Side::Callers, false) => " callers",
        (Side::Callees, true) => " callee",
        (Side::Callees, false) => " callees",
    });
    if c.possible > 0 {
        w.str(", ");
        w.num(u64::from(c.possible));
        w.str(" possible");
    }
    if c.dispatch_only > 0 {
        w.str(", ");
        llm::count(w, u64::from(c.dispatch_only), "dispatch link", "dispatch links");
    }
}

/// The llm rendering of `callers` / `callees` (see `query::llm`).
#[allow(clippy::too_many_arguments)]
fn write_llm(s: &Session, q: &Query<'_>, w: &mut Writer<'_>, walk: &Walk, side: Side, target: NodeId, opts: &WalkOptions, arg: &str) -> WalkCounts {
    let depth = opts.depth;
    let c = hops::walk_counts(s, walk, s.row_limit);
    llm::header(w, if side == Side::Callers { "callers" } else { "callees" }, arg);
    llm::target(w, target);
    llm::sep(w);
    llm::root(w, s);
    llm::sep(w);
    describe_calls(w, side, c.calls);
    w.str(" in ");
    llm::count(w, c.files as u64, "file", "files");
    if depth == u32::MAX {
        w.str(" · transitive");
    } else if depth > 1 {
        w.str(" · up to depth ");
        w.num(u64::from(depth));
    }
    w.end_line();
    w.str("Certain and likely edges count as resolved. Possible edges are guesses. Dispatch links connect base methods to overrides.");
    w.end_line();
    llm::call_blind_spots(w, q);
    hops::write_llm_rows(s, q, w, walk, side, s.row_limit, false);
    llm::trailer(w, c.rows.matched, c.rows.shown, c.rows.outside, "results");
    let id = llm::qid_arg(w, target);
    let filters = llm::walk_args(opts.min_conf, opts.overrides, opts.scope);
    llm::next(w, s, |args| match side {
        Side::Callers if c.calls.resolved() == 0 => format!(
            "Check dynamic references and unresolved uses before deletion. See `pymapper explain {id}{args}` for evidence."
        ),
        Side::Callers => format!("`pymapper analyze impact {id}{filters}{args}` for transitive dependencies"),
        Side::Callees => format!("`pymapper analyze callees {id} --depth 2{filters}{args}` for two hops"),
    });
    c
}
