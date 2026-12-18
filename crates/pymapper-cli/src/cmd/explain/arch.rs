//! `explain` for architecture findings (import cycles PM301, contracts PM302-304) and
//! duplication (PM501), plus the import helpers the other families share.

use pymapper_core::analysis::cycles::{Details, ImportKind};
use pymapper_core::config::ContractKind;
use pymapper_core::index::{FileId, NodeId};
use pymapper_core::intern::Sym;
use pymapper_core::resolve::res_flags;
use pymapper_core::roots::Origin;
use pymapper_core::rules::{Arg, Finding};

use super::Cx;
use super::dead::{blind_spots, clip};
use super::doc::{Doc, Sources};
use crate::cmd::cycles::cycle_rows;

/// Words for the deferring import flags, in display order.
pub const FLAG_WORDS: [(u8, &str); 5] = [
    (res_flags::LAZY, "lazy or local"),
    (res_flags::TYPE_ONLY, "TYPE_CHECKING"),
    (res_flags::TRY, "try"),
    (res_flags::CONDITIONAL, "conditional"),
    (res_flags::STAR, "star"),
];

/// Whether import flags defer or guard an import (it does not run on import).
pub fn deferred_flags(flags: u8) -> bool {
    flags & (res_flags::TYPE_ONLY | res_flags::CONDITIONAL | res_flags::TRY | res_flags::LAZY) != 0
}

/// `top-level` or the deferring flags of an import (`lazy or local, try`).
pub fn kind_words(flags: u8) -> String {
    let mut out = String::new();
    if !deferred_flags(flags) {
        out.push_str("top-level");
    }
    for (bit, word) in FLAG_WORDS {
        if flags & bit != 0 {
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(word);
        }
    }
    out
}

/// One first-party module importing another: its first import statement of it.
pub struct ImportRow {
    pub module: NodeId,
    pub file: FileId,
    pub line: u32,
}

/// First-party modules importing `module` (any import kind), each at its first statement.
/// O(first-party import rows).
pub fn importers_of(cx: &Cx<'_>, module: NodeId) -> Vec<ImportRow> {
    let ix = cx.ix;
    let st = &ix.facts().imports;
    let mut out = Vec::new();
    for f in 0..ix.file_count() {
        if ix.file_origin(f) != Origin::FirstParty || ix.file_node(f) == module {
            continue;
        }
        if let Some(row) = ix.file_facts(f).imports.range().find(|&r| cx.imp.module_node(r) == module) {
            out.push(ImportRow { module: ix.file_node(f), file: f, line: st.line[row] });
        }
    }
    out
}

/// Report timing using the same component and witness as the finding.
pub fn cycle(cx: &Cx<'_>, doc: &mut Doc, sources: &mut Sources, f: &Finding) {
    let ix = cx.ix;
    let members: Vec<NodeId> = cx.findings.extra(f).iter().filter_map(|a| if let Arg::Symbol(s) = a { Some(s.0) } else { None }).collect();
    doc.section("Members");
    let names: Vec<String> = members.iter().map(|&m| ix.qid_string(m)).collect();
    doc.line(&format!("{} modules: {}", members.len(), names.join(", ")));
    let rows = cycle_rows(cx.q, &members);
    doc.section(&format!("Import statements between members ({})", rows.len()));
    for r in &rows {
        let path = ix.file_path(r.file).to_path_buf();
        let text = sources.get(&path).map_or(String::new(), |s| s.line(r.line).trim().to_owned());
        doc.line(&format!(
            "{}:{} {} -> {} ({}): {}",
            doc.rel(&path),
            r.line,
            ix.qid_string(r.src),
            ix.qid_string(r.dst),
            ImportKind::of(ix, cx.imp, r.row).as_str(),
            clip(&text)
        ));
    }
    if let Some(details) = Details::from_extra(cx.findings.extra(f), members.len() as u32) {
        doc.section("Import timing");
        doc.line(&format!("{} witness, {}/{} members in eager cycles", details.timing(), details.eager_modules, members.len()));
        if details.eager_modules > 0 {
            doc.line("Eager imports can expose partially initialised modules. A cycle alone cannot prove a runtime error.");
        } else {
            doc.line("Every cycle here includes a guarded, deferred or type-only edge. A guard can still execute at import time.");
        }
        doc.line("Moving an import into a function can defer it while leaving this dependency cycle intact.");
    }
    blind_spots(cx, doc);
}

/// Module lists joined for display.
fn list(v: &[String]) -> String {
    v.join(", ")
}

/// The contract explanation: the contract as configured, the offending import and the other
/// modules that import the same target.
pub fn contract(cx: &Cx<'_>, doc: &mut Doc, sources: &mut Sources, f: &Finding) {
    let ix = cx.ix;
    let args = cx.findings.args(f);
    doc.section("Contract");
    if let Some(c) = args.iter().find_map(|a| if let Arg::Contract(i) = a { cx.config.contracts.get(*i as usize) } else { None }) {
        let what = match &c.kind {
            ContractKind::Layers { layers, containers, independent_siblings } => {
                let ls: Vec<String> = layers.iter().map(|l| l.join(" | ")).collect();
                format!(
                    "layers (highest first): {}{}{}",
                    ls.join(" > "),
                    if containers.is_empty() { String::new() } else { format!(" in {}", list(containers)) },
                    if *independent_siblings { "; siblings independent" } else { "" }
                )
            }
            ContractKind::Forbidden { source, forbidden } => format!("forbidden: {} may not import {}", list(source), list(forbidden)),
            ContractKind::Independence { modules } => format!("independence: none of {} may import another", list(modules)),
        };
        doc.line(&format!("\"{}\": {what}", c.name));
        doc.line(&format!(
            "TYPE_CHECKING imports {}; {}; {} ignored import pattern{}",
            if c.allow_type_checking { "exempt" } else { "checked" },
            if c.transitive { "indirect imports checked" } else { "direct imports only" },
            c.ignore_imports.len(),
            if c.ignore_imports.len() == 1 { "" } else { "s" }
        ));
    }
    if f.loc.file.0 < ix.file_count() && f.loc.line > 0 {
        let path = ix.file_path(f.loc.file.0).to_path_buf();
        doc.section(&format!("Offending import {}:{}", doc.rel(&path), f.loc.line));
        if let Some(src) = sources.get(&path) {
            doc.quote(src, f.loc.line, f.loc.line, &[f.loc.line]);
        }
        let file = f.loc.file.0;
        let view = ix.file_view(file);
        if let Some(row) = ix.file_facts(file).imports.range().find(|&r| {
            let (line, col) = view.import_module_pos(r);
            let st = &ix.facts().imports;
            line == f.loc.line && f.loc.col == 1 + if line == st.line[r] { st.col[r] } else { col }
        }) {
            doc.line(&format!("kind: {}", kind_words(cx.imp.flags(row))));
        }
    }
    // Transitive findings store the actual imported module as their first hop.
    let target = match cx.findings.extra(f).first().or_else(|| args.get(1)) {
        Some(Arg::Symbol(s)) => Some(s.0),
        Some(&Arg::Name(raw)) => Sym::from_raw(raw).and_then(|name| ix.module_node(ix.str(name), 0)),
        _ => None,
    };
    if let Some(t) = target.filter(|&t| t < ix.node_count()) {
        let importer = Cx::node(f);
        let others: Vec<ImportRow> = importers_of(cx, t).into_iter().filter(|r| Some(r.module) != importer).collect();
        doc.section(&format!("Other modules importing {} ({})", ix.qid_string(t), others.len()));
        for r in others.iter().take(10) {
            doc.line(&format!("{} at {}:{}", ix.qid_string(r.module), doc.rel(ix.file_path(r.file)), r.line));
        }
        if others.len() > 10 {
            doc.line(&format!("... {} more", others.len() - 10));
        }
    }
}

/// The duplication explanation: both spans with their source and how they differ.
pub fn duplication(cx: &Cx<'_>, doc: &mut Doc, sources: &mut Sources, f: &Finding) {
    let ix = cx.ix;
    let Some(d) = pymapper_core::analysis::dupes::Details::from_finding(cx.findings, f) else { return };
    let (of, oline, oend, osym) = (d.other.file, d.other.line, d.other_end, d.other_symbol);
    if f.loc.file.0 >= ix.file_count() || of.0 >= ix.file_count() {
        return;
    }
    let end = if f.end_line >= f.loc.line { f.end_line } else { f.loc.line };
    let a_path = ix.file_path(f.loc.file.0).to_path_buf();
    let b_path = ix.file_path(of.0).to_path_buf();
    let mut spans: Vec<(String, Vec<String>)> = Vec::new();
    for (path, first, last, sym, lines) in [(&a_path, f.loc.line, end, f.symbol, d.code_lines), (&b_path, oline, oend, osym, d.other_lines)] {
        let title = format!(
            "{}:{first}-{last}{}",
            doc.rel(path),
            if sym.0 < ix.node_count() { format!(" ({})", ix.qid_string(sym.0)) } else { String::new() }
        );
        doc.section(&format!("Copy {title} · {lines} code lines"));
        let Some(src) = sources.get(path) else {
            doc.line("(cannot read the file)");
            continue;
        };
        doc.quote(src, first, last, &[]);
        spans.push((title, (first..=last.min(src.len())).map(|n| src.line(n).to_owned()).collect()));
    }
    if spans.len() != 2 {
        return;
    }
    doc.section("Comparison");
    doc.line("The token comparison normalises names and literals and ignores indentation. Source ranges include docstrings and blank lines.");
    let (a, b) = (&spans[0].1, &spans[1].1);
    let diffs: Vec<usize> = (0..a.len().max(b.len())).filter(|&i| a.get(i) != b.get(i)).collect();
    if diffs.is_empty() {
        doc.line(&format!("All {} source lines match, including indentation.", a.len()));
    } else {
        doc.line(&format!("{} of {} source lines differ by position.", diffs.len(), a.len().max(b.len())));
        for &i in diffs.iter().take(8) {
            let x = a.get(i).map_or("", String::as_str);
            let y = b.get(i).map_or("", String::as_str);
            doc.line(&format!("  {}: {}  |  {}", i + 1, clip(x), clip(y)));
        }
        if diffs.len() > 8 {
            doc.line(&format!("  ... {} more", diffs.len() - 8));
        }
    }
}
