//! Dependency checks reuse the project's import graph. Keep declaration paths and names
//! alive through filtering, baseline comparison and rendering of the combined report.

use std::path::Path;

use pymapper_core::deps::{self, DeclStatus, Declarations, HygieneCtx, HygieneRules, HygieneStats};
use pymapper_core::index::NONE;
use pymapper_core::intern::Interner;
use pymapper_core::roots::Roots;
use pymapper_core::rules::Findings;
use pymapper_core::timing;

use super::{Input, Setup, display_rel, warn};

pub(crate) struct Hygiene {
    pub decls: Declarations,
    pub names: Interner,
    pub stats: HygieneStats,
}

impl Hygiene {
    /// PM602 needs both a declaration and Python code belonging to this project unit.
    pub fn checks_manifest(&self, input: &Input<'_>, path: &Path) -> bool {
        let Some(u) = (0..self.decls.len()).find(|&u| self.decls.unit(u).path == path) else { return false };
        if self.decls.unit(u).status != DeclStatus::Declared {
            return false;
        }
        let ix = input.ix;
        (0..ix.file_count()).any(|f| {
            if ix.file_origin(f) != pymapper_core::roots::Origin::FirstParty {
                return false;
            }
            let Some(dir) = ix.file_path(f).parent() else { return false };
            let unit = input.units.unit_of_dir(dir.as_os_str().as_encoded_bytes());
            self.decls.effective(unit) == u
        })
    }

    pub fn analyse(setup: &Setup, input: &Input<'_>, roots: &Roots, findings: &mut Findings) -> Hygiene {
        let ix = input.ix;
        let mut names = Interner::new();
        let decls = timing::time("deps.declarations", || Declarations::load(input.units, ix.file_count(), &mut names));
        let rules = HygieneRules::from_engine(&setup.engine);
        let explicit = setup.plan.deps_requested || crate::verbose();
        warn_declarations(&decls, setup.root(), rules, explicit && ix.file_count() > 0);
        if explicit && roots.venv.is_none() {
            warn(format_args!(
                "no virtualenv found: imports are mapped to distributions by name only (confidence 60-90); \
                 create one or pass --venv for metadata-exact mapping"
            ));
        }
        let cx = HygieneCtx {
            ix, imp: input.imp, dists: &roots.dists, units: input.units, decls: &decls, venv: roots.venv.as_ref(),
            runtime_dependencies: &setup.config().analysis.runtime_dependencies,
        };
        let stats = timing::time("deps.hygiene", || deps::hygiene(&cx, rules, &mut names, findings));
        Hygiene { decls, names, stats }
    }
}

fn warn_declarations(decls: &Declarations, root: &Path, rules: HygieneRules, explicit: bool) {
    let needs_decls = rules.undeclared || rules.unused || rules.transitive;
    for u in 0..decls.len() {
        let d = decls.unit(u);
        if let Some(e) = &d.error {
            warn(format_args!("cannot read {}: {e}; its dependency declarations are ignored", display_rel(&d.path, root)));
        } else if explicit && needs_decls && d.status == DeclStatus::Dynamic {
            warn(format_args!(
                "{}: `dependencies` is dynamic; PM601, PM602 and PM604 are not reported for its files",
                display_rel(&d.path, root)
            ));
        }
    }
    if explicit && needs_decls && (0..decls.len()).all(|u| decls.effective(u) == NONE) {
        warn(format_args!(
            "no dependency declarations found (`[project] dependencies` or `[tool.poetry.dependencies]` in \
             pyproject.toml); PM601, PM602 and PM604 need them"
        ));
    }
}
