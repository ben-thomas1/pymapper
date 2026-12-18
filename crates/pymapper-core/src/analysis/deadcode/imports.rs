//! Unused imports across modules (PM405; see the module docs of `deadcode`).

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::evidence::import_hit;
use super::seeds::FileInfo;
use crate::extract::facts::{DECL_ATTRIBUTE, DECL_FRAME_NAME, DECL_GLOBAL_READ, DECL_RECEIVER, file_flags, import_flags};
use crate::index::{FileId, Index, NONE, NodeId, NodeKind};
use crate::intern::{FxHashMap, FxHashSet, Sym};
use crate::reach::{BitSet, FileModes};
use crate::resolve::{Global, ImportStatus, Imports, res_flags};
use crate::rules::dead_code::reason;

/// An import that its own file does not use (yet to be checked against other files).
#[derive(Clone, Copy, Debug)]
pub(super) struct ImportCand {
    /// Store-absolute import row.
    pub row: u32,
    pub file: FileId,
    /// The bound name.
    pub name: Sym,
    /// Confidence lost so far.
    pub penalty: u8,
    /// Reasons for the penalties ([`crate::rules::dead_code::reason`] bits).
    pub reasons: u32,
}

/// Confidence lost for each circumstance (see the module docs of `deadcode`).
pub(super) mod penalty {
    pub const DYNAMIC: u8 = 30;
    pub const DYNAMIC_EXPORTS: u8 = 30;
    pub const STAR_IMPORTED: u8 = 40;
    pub const ELSEWHERE: u8 = 40;
    pub const REEXPORT: u8 = 30;
    pub const INIT: u8 = 20;
    pub const INIT_SUBMODULE: u8 = 20;
    pub const CONDITIONAL: u8 = 10;
    /// Type-only imports can have uses in annotations beyond the supported shapes.
    pub const TYPE_ONLY: u8 = 50;
}

/// Snippets stored as text fixtures often contain intentionally unused imports.
/// Inspect only this exact directory, and leave runners and explicit requests alone.
fn text_fixture(ix: &Index, f: FileId, explicit: &[PathBuf]) -> bool {
    let ff = ix.file_facts(f);
    if ff.imports.len == 0 || ff.has(file_flags::MAIN_GUARD)
        || !ix.project_path(f).is_some_and(|rel| rel.split(|&b| b == b'/').any(|part| part == b"test-examples"))
        || ff.calls.range().any(|r| ix.facts().calls.scope[r] == 0)
    {
        return false;
    }
    let path = ix.file_path(f);
    if explicit.iter().any(|p| path.starts_with(p) && p.iter().any(|part| part == "test-examples")) {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut head = [0; 2];
    file.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 == 0)
        && file.read_exact(&mut head).is_ok() && head != *b"#!"
}

/// The import rows of included files that their file does not use and no other import
/// resolves through. O(import rows + evidence lookups).
pub(super) fn candidates(
    ix: &Index,
    imp: &Imports,
    info: &FileInfo,
    modes: &FileModes,
    excluded: &[bool],
    explicit: &[PathBuf],
) -> Vec<ImportCand> {
    let st = &ix.facts().imports;
    let rows = st.len();
    let files = ix.file_count();
    // Rows another import resolves through (re-exports), and files someone star-imports.
    let mut reexported = BitSet::new(rows);
    for &row in &info.referenced_imports {
        reexported.insert(row);
    }
    let mut starred = BitSet::new(files);
    let decls = &ix.facts().decls;
    let mut frame_readers = FxHashSet::default();
    for f in 0..files {
        if crate::analysis::testfiles::is_excluded(excluded, f) {
            continue;
        }
        let range = ix.file_facts(f).decls.range();
        for r in range.clone() {
            if decls.kind[r] == DECL_FRAME_NAME {
                let function = ix.def_node(f, decls.scope[r]);
                frame_readers.insert(function);
                // A decorator factory can return an inner decorator.
                if let Some(parent) = ix.parent(function) && ix.kind(parent) == NodeKind::Function {
                    frame_readers.insert(parent);
                }
            }
            let row = if decls.kind[r] == DECL_GLOBAL_READ {
                imp.global_import(f, decls.name[r])
            } else if r > range.start && decls.kind[r] == DECL_ATTRIBUTE && decls.kind[r - 1] == DECL_RECEIVER {
                imp.member_import(ix, f, decls.name[r - 1], decls.name[r])
            } else {
                None
            };
            if let Some(row) = row {
                reexported.insert(row);
            }
        }
        for r in ix.file_facts(f).imports.range() {
            if let Some(v) = imp.via(r) {
                reexported.insert(v);
            }
            if st.flags[r] & import_flags::STAR != 0 {
                let m = imp.module_node(r);
                if m != NONE
                    && let Some(f) = ix.file(m)
                {
                    starred.insert(f);
                }
            }
        }
    }
    let future = ix.strings().get(b"__future__");
    let mut out = Vec::new();
    let mut registered = FxHashMap::default();
    for f in 0..files {
        if !info.included[f as usize] || text_fixture(ix, f, explicit) {
            continue;
        }
        let view = ix.file_view(f);
        let ff = ix.file_facts(f);
        if !frame_readers.is_empty() {
            registered.clear();
            if !ff.imports.is_empty() {
                registrations(ix, imp, f, &frame_readers, &mut registered);
            }
        }
        let unknown_exports = ff.has(file_flags::ALL_DYNAMIC) && !ff.has(file_flags::ALL_PUBLIC);
        let init = ix.kind(ix.file_node(f)) == NodeKind::Package;
        let library = modes.library(f);
        // A public wrapper may expose names from its private stdlib extension
        // by the implicit wildcard API, e.g. ssl.HAS_ALPN from _ssl.
        let wrapper = library && !ff.has(file_flags::ALL_DEFINED) && !init;
        let mut rebound = None;
        for row in ff.imports.range() {
            let flags = st.flags[row];
            let rflags = imp.flags(row);
            if flags & (import_flags::STAR | import_flags::TRY_IMPORT_ERROR) != 0 || rflags & res_flags::TRY != 0 {
                continue;
            }
            let module = view.import_module(row);
            if future.is_some() && module.first().copied() == future {
                continue;
            }
            let from = flags & import_flags::FROM != 0;
            let alias = st.alias[row];
            let Some(name) = alias.or(if from { st.name[row] } else { module.first().copied() }) else { continue };
            if registered.get(&(st.scope[row], name)).is_some_and(|&line| st.line[row] < line) {
                continue;
            }
            let mut pen = 0u8;
            let mut why = 0u32;
            if rflags & res_flags::EXPORTED != 0 {
                let idiom = alias.is_some() && alias == if from { st.name[row] } else { module.last().copied() };
                if library || idiom || imp.in_all(f, name) {
                    continue;
                }
                pen += penalty::REEXPORT;
                why |= reason::INIT_REEXPORT;
            }
            if reexported.contains(row as u32) || flags & import_flags::NAME_USE != 0 {
                continue;
            }
            // A class-body import is also available as self.name or Class.name.
            if st.scope[row] != 0 && ix.kind(ix.def_node(f, st.scope[row])) == NodeKind::Class
                && view.has_evidence(ix.str(name))
            {
                continue;
            }
            if wrapper && from && st.scope[row] == 0 && st.level[row] == 0 && alias.is_none()
                && !ix.str(name).starts_with(b"_") && imp.status(row) == ImportStatus::Stdlib
                && matches!(module, [ext] if ix.str(*ext).strip_prefix(b"_") == Some(ix.str(ix.file_module(f))))
                && imp.global_import(f, name) == Some(row as u32)
            {
                let replaced = rebound.get_or_insert_with(|| {
                    let b = &ix.facts().bindings;
                    ff.bindings.range().filter(|&r| b.scope[r] == 0 && b.target_len[r] == 1)
                        .map(|r| b.target[r]).collect::<FxHashSet<_>>()
                });
                if !replaced.contains(&name) {
                    pen += penalty::REEXPORT;
                    why |= reason::EXPORTED;
                }
            }
            if info.dynamic[f as usize] {
                pen += penalty::DYNAMIC;
                why |= reason::MODULE_DYNAMIC_ACCESS;
            }
            if unknown_exports && st.scope[row] == 0 && !ix.str(name).starts_with(b"_") {
                pen += penalty::DYNAMIC_EXPORTS;
                why |= reason::DYNAMIC_EXPORTS;
            }
            if starred.contains(f) && !ix.str(name).starts_with(b"_") {
                pen += penalty::STAR_IMPORTED;
                why |= reason::STAR_IMPORTED;
            }
            if init {
                pen += penalty::INIT;
                why |= reason::PACKAGE_INIT;
                if from && imp.target(row).is_some_and(|t| matches!(ix.kind(t), NodeKind::Package | NodeKind::Module)) {
                    pen += penalty::INIT_SUBMODULE;
                    why |= reason::INIT_SUBMODULE;
                }
            }
            if flags & import_flags::TYPE_CHECKING != 0 {
                pen += penalty::TYPE_ONLY;
                why |= reason::TYPE_CHECKING_IMPORT;
            } else if flags & import_flags::CONDITIONAL != 0 {
                pen += penalty::CONDITIONAL;
                why |= reason::CONDITIONAL_IMPORT;
            }
            out.push(ImportCand { row: row as u32, file: f, name, penalty: pen, reasons: why });
        }
    }
    out
}

/// Only a matching earlier import in the decorated definition's own scope
/// can be consumed by a decorator looking up its previous binding by name.
fn registrations(ix: &Index, imp: &Imports, f: FileId, readers: &FxHashSet<NodeId>, out: &mut FxHashMap<(u32, Sym), u32>) {
    let ff = ix.file_facts(f);
    let view = ix.file_view(f);
    let st = ix.facts();
    for row in ff.decorators.range() {
        let target = match view.decorator_chain(row) {
            [name] => imp.global(ix, f, *name),
            [module, name] => match imp.global(ix, f, *module) {
                Some(Global::Module(m)) => ix.file(m).and_then(|file| imp.global(ix, file, *name)),
                _ => None,
            },
            _ => None,
        };
        if let Some(Global::Def(v)) = target && readers.contains(&v) {
            let def = view.def_row(st.decorators.owner[row]);
            if let Some(name) = st.defs.name[def] {
                out.insert((st.defs.parent[def], name), st.defs.name_line[def]);
            }
        }
    }
}

/// Confidence and reasons of a candidate after the evidence scan; `None` when the scan found a
/// use.
#[inline]
pub(super) fn confidence(c: &ImportCand, hit: u8) -> Option<(u8, u32)> {
    let mut pen = u32::from(c.penalty);
    let mut why = c.reasons;
    match hit {
        import_hit::USED => return None,
        import_hit::ELSEWHERE => {
            pen += u32::from(penalty::ELSEWHERE);
            why |= reason::NAME_ELSEWHERE;
        }
        _ => why |= reason::NO_REFERENCES,
    }
    Some((100u32.saturating_sub(pen) as u8, why))
}
