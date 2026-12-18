//! `pymapper analyze impact` subcommand: everything that transitively calls a symbol (what a change
//! to it can break), with the modules importing it.
//!
//! ```text
//!   load (as check) ──> calls ──> Query ──> resolve SYMBOL ──> Query::impact (reverse BFS,
//!   per-module counts, tests, files, transitive importers) ──> PATHS filter ──> text | llm | json
//! ```
//!
//! Rows carry the least sure edge on the path back to the symbol: `[possible]` means at least
//! one hop of the chain is a guess. Counts in the summary cover the whole program.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use pymapper_core::analysis::testfiles;
use pymapper_core::index::NodeId;
use pymapper_core::query::{CallCounts, Impact, Query, Scratch};
use pymapper_core::resolve::ValueReference;
use pymapper_core::timing;

use super::query::hops::{self, RowCounts, Side};
use super::query::{RowFlags, Session, WalkFlags, Writer, finish, import_site, llm};

#[derive(clap::Args)]
pub struct Args {
    /// The symbol: a qualified id (pkg.mod:Class.method), a dotted name (pkg.mod.Class.method)
    /// or its last segments (Class.method, method). A class, module or package stands for
    /// everything in it (see --scope).
    symbol: String,
    /// Show only rows in these files and directories (default: everything). The whole project
    /// is loaded either way; config and project-root discovery start at the first.
    paths: Vec<PathBuf>,
    /// Hops from the symbol (default: every hop).
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
    depth: Option<u32>,
    #[command(flatten)]
    walk: WalkFlags,
    #[command(flatten)]
    flags: RowFlags,
}

/// Most affected modules named in the concise summary line.
const TOP_MODULES: usize = 3;

/// Default number of importer examples in text and agent output.
const TOP_IMPORTERS: usize = 10;

pub fn run(args: Args) -> anyhow::Result<ExitCode> {
    let s = Session::open("impact", args.flags.query, args.paths, args.flags.limit)?;
    let q = s.query();
    let target = match s.resolve(&q, "impact", &args.symbol)? {
        Ok(v) => v,
        Err(code) => return Ok(code),
    };
    let depth = args.depth.unwrap_or(u32::MAX);
    let opts = args.walk.walk(depth);
    let mut scratch = Scratch::default();
    let imp = timing::time("query", || q.impact(target, &opts, &mut scratch));
    let references = timing::time("query.references", || q.calls().references(q.index(), q.imports(), target, opts.min_conf))?;
    let limit = s.row_limit;
    let importer_limit = if !s.json && args.flags.limit.is_none() { limit.min(TOP_IMPORTERS) } else { limit };
    let mut stdout = io::stdout().lock();
    let mut w = s.writer(&mut stdout);
    if w.llm {
        let filters = llm::walk_args(opts.min_conf, opts.overrides, opts.scope);
        llm::header(&mut w, "impact", &args.symbol);
        let c = timing::time("output", || write_llm(&s, &q, &mut w, target, &imp, &references, importer_limit));
        let id = llm::qid_arg(&w, target);
        llm::next(&mut w, &s, |args| format!("`pymapper analyze callers {id}{filters}{args}` for direct call sites · `pymapper explain {id}{args}` for findings"));
        finish(w)?;
        s.report_stats(&q, &[("reached", imp.walk.hops.len() as u64), ("importers", imp.importers.len() as u64), ("shown", c.rows.shown as u64)]);
        return Ok(ExitCode::SUCCESS);
    }
    let counts = timing::time("output", || {
        if w.json {
            w.json_header("impact");
            w.key("target", false);
            w.symbol_object(target);
            w.key("depth", false);
            if depth == u32::MAX { w.str("null") } else { w.num(u64::from(depth)) }
            w.open_array("results");
        }
        let (rows, calls) = hops::write_rows(&s, &q, &mut w, &imp.walk, Side::Callers, limit, true);
        if w.json {
            w.close_array(rows.shown);
        }
        // Put references to the specific symbol ahead of module importers.
        let refs = write_references(&s, &mut w, target, &references, limit - rows.shown);
        let importers = write_importers(&s, &q, &mut w, target, &imp, importer_limit.min(limit - rows.shown - refs.shown));
        if w.json {
            w.open_array("modules");
            for (i, &(m, n)) in imp.modules.iter().enumerate() {
                w.item(i);
                w.str("{");
                w.symbol_fields(m, true);
                w.key_num("affected", u64::from(n));
                w.str("}");
            }
            w.close_array(imp.modules.len());
            w.key("summary", false);
            w.str("{");
            w.key("results", true);
            w.num(rows.matched as u64);
            w.key_num("symbols", u64::from(imp.symbols));
            w.key_num("module_scopes", u64::from(imp.module_scopes));
            w.key_num("tests", u64::from(imp.tests));
            w.key_num("files", u64::from(imp.files));
            w.key_num("importers", imp.importers.len() as u64);
            w.key_num("test_callers", u64::from(imp.test_callers));
            w.key_num("test_importers", u64::from(imp.test_importers));
            hops::json_calls(&mut w, calls);
            hops::json_counts(&mut w, &rows);
            w.key_num("references", references.len() as u64);
            w.key_num("references_shown", refs.shown as u64);
            w.key_num("references_outside_paths", refs.outside as u64);
            w.key_bool("references_truncated", refs.shown < refs.matched);
            w.key_num("importers_shown", importers.shown as u64);
            w.key_num("importers_outside_paths", importers.outside as u64);
            w.key_bool("importers_truncated", importers.shown < importers.matched);
            w.str("}");
            w.json_end();
        } else {
            summary_line(&mut w, target, &imp, &rows, &refs, &importers, calls);
        }
        rows
    });
    finish(w)?;
    s.report_stats(&q, &[("reached", imp.walk.hops.len() as u64), ("importers", imp.importers.len() as u64), ("shown", counts.shown as u64)]);
    Ok(ExitCode::SUCCESS)
}

/// Value reads and calls have different semantics. Both can occur in one scope.
fn write_references(s: &Session, w: &mut Writer<'_>, target: NodeId, sites: &[ValueReference], limit: usize) -> RowCounts {
    let mut counts = RowCounts::default();
    if w.json {
        w.open_array("references");
    }
    for r in sites {
        if !s.file_in_scope(r.file) {
            counts.outside += 1;
            continue;
        }
        counts.matched += 1;
        if counts.shown >= limit {
            continue;
        }
        if w.json {
            w.item(counts.shown);
            w.str("{");
            w.symbol_fields(r.owner, true);
            w.key_str("edge", "value");
            w.key("via", false);
            w.qid(target);
            w.key_str("confidence", r.confidence.as_str());
            w.key_site("site", r.file, r.line, r.col);
            w.str("}");
        } else {
            w.loc(r.file, r.line, r.col);
            w.qid(r.owner);
            w.str(" [value, ");
            w.str(r.confidence.as_str());
            w.str("] reads ");
            w.qid(target);
            w.end_line();
        }
        counts.shown += 1;
    }
    if w.json {
        w.close_array(counts.shown);
    } else if w.llm && counts.matched > 0 {
        llm::count(w, counts.matched as u64, "value reference", "value references");
        w.str(" in scope. A read can pass or store the value without invoking it.");
        hops::filter_note(w, &counts);
        w.end_line();
    }
    counts
}

/// Writes the transitive importers under the positional paths, each at its first import
/// statement of the module that brought it in (concise
/// `path:line:col: qid [importer] imports qid +N rows`; JSON an `importers` array). Every
/// importer is a distinct file, so locating them scans each file's import rows once.
fn write_importers(s: &Session, q: &Query<'_>, w: &mut Writer<'_>, target: NodeId, imp: &Impact, limit: usize) -> RowCounts {
    let ix = q.index();
    let mut c = RowCounts::default();
    if w.json {
        w.open_array("importers");
    }
    // The target's modules (a def: its own module): their importers are direct.
    let modules = match (ix.kind(target).is_def(), ix.file(target)) {
        (true, Some(f)) => ix.file_node(f)..ix.file_node(f) + 1,
        (true, None) => target..target,
        (false, _) => ix.subtree(target),
    };
    for (&m, &via) in imp.importers.iter().zip(&imp.importer_via) {
        if !s.node_in_scope(m) {
            c.outside += 1;
            continue;
        }
        c.matched += 1;
        if c.shown >= limit {
            continue;
        }
        let site = timing::time("output.sites", || import_site(q, m, via));
        let rows = ix.file(m).map_or(0, |f| {
            let edges = q.imports().module_edges(f);
            edges.binary_search_by_key(&via, |e| e.dst).map_or(0, |i| edges[i].rows)
        });
        if w.json {
            w.item(c.shown);
            w.str("{");
            w.symbol_fields(m, true);
            w.key("imports", false);
            w.qid(via);
            w.key_bool("direct", modules.contains(&via));
            match site {
                Some((f, line, col)) => w.key_site("site", f, line, col),
                None => {
                    w.key("site", false);
                    w.str("null");
                }
            }
            w.key_num("rows", u64::from(rows));
            w.str("}");
        } else {
            match site {
                Some((f, line, col)) => w.loc(f, line, col),
                None => w.node_loc(m),
            }
            w.qid(m);
            w.str(" [importer] imports ");
            w.qid(via);
            if rows > 1 {
                w.str(" +");
                w.num(u64::from(rows - 1));
                w.str(if rows == 2 { " row" } else { " rows" });
            }
            w.end_line();
        }
        c.shown += 1;
    }
    if w.json {
        w.close_array(c.shown);
    }
    c
}

/// Reachability in the call graph and exposure through imports are independent.
fn summary_line(w: &mut Writer<'_>, target: u32, imp: &Impact, rows: &RowCounts, refs: &RowCounts, importers: &RowCounts, calls: CallCounts) {
    w.str("impact of ");
    hops::describe_target(w, target);
    w.str(": ");
    w.num(imp.walk.hops.len() as u64);
    w.str(if imp.walk.hops.len() == 1 { " graph node (" } else { " graph nodes (" });
    w.num(u64::from(imp.symbols));
    w.str(if imp.symbols == 1 { " symbol, " } else { " symbols, " });
    w.num(u64::from(imp.module_scopes));
    w.str(" module level), ");
    llm::count(w, u64::from(imp.test_callers), "resolved test caller", "resolved test callers");
    w.str(", ");
    w.num(u64::from(imp.files));
    w.str(if imp.files == 1 { " file" } else { " files" });
    if calls.possible > 0 || calls.dispatch_only > 0 {
        w.str(" (");
        w.num(u64::from(calls.possible));
        w.str(" possible, ");
        w.num(u64::from(calls.dispatch_only));
        w.str(" via dispatch in scope)");
    }
    if refs.matched + refs.outside > 0 {
        w.str(" · ");
        llm::count(w, (refs.matched + refs.outside) as u64, "value reference", "value references");
    }
    w.str(" · ");
    w.num(imp.importers.len() as u64);
    w.str(if imp.importers.len() == 1 { " importing module" } else { " importing modules" });
    w.str(" (");
    llm::count(w, u64::from(imp.test_importers), "test importer", "test importers");
    w.str(")");
    if !imp.importers.is_empty() {
        w.str(". An import alone does not establish a call");
    }
    if !imp.modules.is_empty() {
        w.str(" · modules on graph paths: ");
        for (i, &(m, n)) in imp.modules.iter().take(TOP_MODULES).enumerate() {
            if i > 0 {
                w.str(", ");
            }
            w.qid(m);
            w.str(" ");
            w.num(u64::from(n));
        }
    }
    let all = RowCounts {
        matched: rows.matched + refs.matched + importers.matched,
        shown: rows.shown + refs.shown + importers.shown,
        outside: rows.outside + refs.outside + importers.outside,
    };
    hops::filter_note(w, &all);
    w.end_line();
}

/// The llm rendering (ISSUES O4): affected symbols first, grouped by file; the importing
/// modules collapsed to a count and the first [`TOP_IMPORTERS`] (direct importers first).
fn write_llm(s: &Session, q: &Query<'_>, w: &mut Writer<'_>, target: NodeId, imp: &Impact, references: &[ValueReference], importer_limit: usize) -> hops::WalkCounts {
    let ix = q.index();
    let c = hops::walk_counts(s, &imp.walk, s.row_limit);
    // The target's modules (a def: its own module): their importers are direct.
    let modules = match (ix.kind(target).is_def(), ix.file(target)) {
        (true, Some(f)) => ix.file_node(f)..ix.file_node(f) + 1,
        (true, None) => target..target,
        (false, _) => ix.subtree(target),
    };
    let mut importers: Vec<(bool, usize)> = Vec::new();
    let mut outside = 0;
    let mut in_tests = 0;
    for (i, (&m, via)) in imp.importers.iter().zip(&imp.importer_via).enumerate() {
        if !s.node_in_scope(m) {
            outside += 1;
            continue;
        }
        in_tests += usize::from(ix.file(m).is_some_and(|f| testfiles::is_test_file(ix, f)));
        importers.push((!modules.contains(via), i));
    }
    let direct = importers.iter().filter(|x| !x.0).count();
    llm::target(w, target);
    llm::sep(w);
    llm::root(w, s);
    w.end_line();
    w.str("Graph nodes across the project: ");
    w.num(imp.walk.hops.len() as u64);
    w.str(" (");
    llm::count(w, u64::from(imp.symbols), "symbol", "symbols");
    w.str(", ");
    w.num(u64::from(imp.module_scopes));
    w.str(" module level) in ");
    llm::count(w, u64::from(imp.files), "file", "files");
    w.str(", ");
    llm::count(w, u64::from(imp.test_callers), "resolved test caller", "resolved test callers");
    w.str(". In scope: ");
    w.num(u64::from(c.calls.resolved()));
    w.str(" resolved, ");
    w.num(u64::from(c.calls.possible));
    w.str(" possible, ");
    w.num(u64::from(c.calls.dispatch_only));
    w.str(" via dispatch · importing modules: ");
    w.num(importers.len() as u64);
    w.str(" (");
    w.num(direct as u64);
    w.str(" direct, ");
    llm::count(w, in_tests as u64, "test importer", "test importers");
    w.str(")");
    w.end_line();
    w.str("Tags are the least sure edge on the path back to the target.");
    w.end_line();
    llm::call_blind_spots(w, q);
    if c.rows.matched > 0 {
        w.end_line();
        w.str("Graph nodes grouped by file (closest first):");
        w.end_line();
        hops::write_llm_rows(s, q, w, &imp.walk, Side::Callers, s.row_limit, true);
    }
    write_references(s, w, target, references, s.row_limit.saturating_sub(c.rows.shown));
    if !importers.is_empty() {
        // Direct importers first, then in breadth-first order.
        importers.sort_by_key(|&(indirect, i)| (indirect, i));
        let top = importers.len().min(importer_limit);
        w.end_line();
        w.str("## Importing modules (");
        w.num(importers.len() as u64);
        if top < importers.len() {
            w.str("; first ");
            w.num(top as u64);
            w.str(" shown, direct first");
        }
        w.str(") · an import alone does not establish use of the symbol");
        w.end_line();
        for &(indirect, i) in &importers[..top] {
            let m = imp.importers[i];
            w.qid(m);
            w.str(" (");
            let site = import_site(q, m, imp.importer_via[i]);
            match site {
                Some((f, line, _)) => {
                    w.file(f);
                    w.str(":");
                    w.num(u64::from(line));
                }
                None => w.def_at(m),
            }
            if indirect {
                w.str(", via ");
                w.qid(imp.importer_via[i]);
            }
            w.str(")");
            w.end_line();
        }
        if top < importers.len() {
            w.num((importers.len() - top) as u64);
            w.str(" more importing modules not displayed (use --limit 0 for all).");
            w.end_line();
        }
    }
    if !imp.modules.is_empty() {
        w.end_line();
        w.str("Modules on graph paths: ");
        for (i, &(m, n)) in imp.modules.iter().take(TOP_MODULES).enumerate() {
            if i > 0 {
                w.str(", ");
            }
            w.qid(m);
            w.str(" ");
            w.num(u64::from(n));
        }
        w.end_line();
    }
    llm::trailer(w, c.rows.matched, c.rows.shown, c.rows.outside + outside, "graph nodes");
    c
}
