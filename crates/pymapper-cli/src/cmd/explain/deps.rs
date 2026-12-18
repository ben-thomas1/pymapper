//! Evidence for dependency findings, including the effective manifest and related sites.

use pymapper_core::deps::DepKind;
use pymapper_core::rules::{Arg, Finding};
use pymapper_core::rules::codes::{TRANSITIVE_DEPENDENCY, UNUSED_DEPENDENCY};

use super::doc::{Doc, Sources};
use super::{Cx, generic};

pub(super) fn explain(cx: &Cx<'_>, doc: &mut Doc, sources: &mut Sources, f: &Finding) {
    let Some(h) = cx.hygiene else { return };
    let args = cx.findings.args(f);
    let extra = cx.findings.extra(f);
    let name = |arg: &Arg| {
        let mut text = String::new();
        if let Arg::Name(id) = *arg {
            let _ = cx.ctx.write_name(id, &mut text);
        }
        text
    };
    let unused = f.rule == UNUSED_DEPENDENCY;
    let provider = &args[usize::from(!unused)];
    let dist = name(provider);
    doc.section("Dependency evidence");
    let [Arg::File(file), Arg::U32(score), path @ ..] = extra else {
        doc.line("No declaration metadata available");
        return;
    };
    let mapping = match score {
        100 => "installed metadata",
        90 => "built-in name table",
        60 => "guess from the import name",
        _ => "no known import name",
    };
    doc.line(&format!("distribution: {dist} ({mapping})"));
    if !unused && *score > u32::from(f.confidence) {
        doc.line("an import guard lowers confidence");
    }
    if let Some(unit) = h.decls.unit_of_file(*file) {
        let manifest = doc.rel(&h.decls.unit(unit).path);
        doc.line(&format!("project: {manifest}"));
        let declared = if f.rule == TRANSITIVE_DEPENDENCY { name(&args[2]) } else { dist.clone() };
        let mut norm = Vec::new();
        pymapper_core::roots::normalize_name(declared.as_bytes(), &mut norm);
        let mut found = false;
        for dep in h.decls.deps(unit) {
            if h.names.resolve(dep.norm) == norm {
                let group = match dep.kind {
                    DepKind::Main => "main",
                    DepKind::Optional => "optional",
                    DepKind::Group => "development group",
                };
                doc.line(&format!("{declared} declared in {group} at {manifest}:{}", dep.line));
                found = true;
            }
        }
        if !found {
            doc.line(&format!("{declared} has no direct declaration in the main, optional or development groups"));
        }
    }
    if f.rule == TRANSITIVE_DEPENDENCY {
        let mut chain = name(&args[2]);
        for item in path.iter().chain([provider]) {
            chain.push_str(" -> ");
            chain.push_str(&name(item));
        }
        doc.line(&format!("Requires-Dist chain: {chain}"));
    }
    if unused {
        doc.line("No matching static imports. Check command-line tools, plugins and runtime loading before removal.");
    } else {
        doc.section("Reported import sites in this project");
        for site in &cx.items {
            if site.rule == f.rule && cx.findings.extra(site).first() == extra.first()
                && cx.findings.args(site).get(1) == Some(provider)
            {
                doc.line(&cx.at(doc, site));
            }
        }
    }
    generic(cx, doc, sources, f);
}
