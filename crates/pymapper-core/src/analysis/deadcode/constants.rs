//! PM406 is opt-in. A constant is a module binding, not a callable node.
//! Keep the small review table only for this rule, so explain can also
//! answer queries about a name that is live, exported or out of scope.

use super::{DeadCode, DeadCodeOptions, analysed_file, module_confidence, seeds::FileInfo};
use crate::analysis::testfiles::is_test_file;
use crate::extract::facts::{
    DECL_CONSTANT_ATTRIBUTE, DECL_CONSTANT_RECEIVER, DECL_DICTIONARY, DECL_DICT_KEY, DECL_GLOBAL_READ,
    DECL_LOOKUP, DECL_LOOKUP_CALL, ValueKind, constant_name, evidence_hash, file_flags, import_flags,
};
use crate::index::{FileId, Index, NONE};
use crate::intern::{FxHashMap, FxHashSet, Sym};
use crate::resolve::{Global, Imports};
use crate::rules::codes::UNUSED_CONSTANT;
use crate::rules::dead_code::reason;
use crate::rules::{self, Arg, Findings, Location, SymbolId};

pub(super) type Table = FxHashMap<(FileId, Sym), Constant>;

#[derive(Clone, Copy, Debug)]
pub struct Constant {
    pub loc: Location,
    pub status: Status,
    pub consumer: Option<FileId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Unread,
    Unsupported,
    Rebound,
    Excluded,
    Read,
    Imported,
    Exported,
    Library,
    Omitted,
    Dynamic,
    Wildcard,
    ConfigPath,
    ConfigName,
    Tests,
    TestsExcluded,
}

impl Status {
    pub fn description(self) -> &'static str {
        match self {
            Self::Unread => "No read of this scalar literal was detected.",
            Self::Unsupported => "PM406 checks only direct, unconditional assignments of a single scalar literal.",
            Self::Rebound => "This name has more than one binding or a global declaration. PM406 skips it.",
            Self::Excluded => "This declaration is outside the selected production files.",
            Self::Read => "The module reads this binding.",
            Self::Imported => "Another module imports this name or reads it as an attribute.",
            Self::Exported => "This name is exported by __all__.",
            Self::Library => "External callers may import this public library name.",
            Self::Omitted => "The library omits this public name from __all__, but callers can import it directly.",
            Self::Dynamic => "The module namespace or its exports are dynamic.",
            Self::Wildcard => "A wildcard import may expose this name.",
            Self::ConfigPath => "Configuration references its qualified path.",
            Self::ConfigName => "Configuration mentions the name.",
            Self::Tests => "The only detected external reference comes from test code.",
            Self::TestsExcluded => "Production-only analysis set aside a reference from test code.",
        }
    }

    /// Confidence, reason and index into the rule's phrase table.
    fn review(self) -> Option<(u8, u32, u32)> {
        Some(match self {
            Self::Unread => (100, reason::NO_REFERENCES, 0),
            Self::Library => (30, reason::LIBRARY_PUBLIC_NOT_IN_ALL, 1),
            Self::Omitted => (70, reason::LIBRARY_PUBLIC_NOT_IN_ALL, 2),
            Self::Dynamic => (50, reason::MODULE_DYNAMIC_ACCESS, 3),
            Self::Wildcard => (50, reason::STAR_IMPORTED, 4),
            Self::ConfigName => (50, reason::CONFIG_REFERENCE, 5),
            Self::Tests => (50, reason::USED_ONLY_IN_TESTS, 6),
            Self::TestsExcluded => (100, reason::TEST_IMPORTER, 7),
            _ => return None,
        })
    }
}

fn reference(table: &mut Table, owner: FileId, name: Sym, file: FileId, status: Status) {
    if let Some(c) = table.get_mut(&(owner, name)) && c.status.review().is_some() {
        c.status = status;
        c.consumer = Some(file);
    }
}

pub(super) fn analyse(
    ix: &Index,
    imp: &Imports,
    info: &FileInfo,
    opts: &DeadCodeOptions<'_>,
    dc: &mut DeadCode,
    module_on: bool,
    out: &mut Findings,
) {
    let st = ix.facts();
    let b = &st.bindings;
    let mut table = Table::default();
    for f in 0..ix.file_count() {
        if !analysed_file(ix, f) {
            continue;
        }
        let ff = ix.file_facts(f);
        for row in ff.bindings.range() {
            if b.scope[row] != 0 || b.target_len[row] != 1 {
                continue;
            }
            let name = b.target[row];
            if !constant_name(ix.str(name)) {
                continue;
            }
            let (status, col) = match b.value_kind(row) {
                ValueKind::Constant => (Status::Unread, b.constant_col(row) + 1),
                ValueKind::ReadConstant => (Status::Read, b.constant_col(row) + 1),
                _ => (Status::Unsupported, 0),
            };
            let loc = Location::new(rules::FileId(f), b.line[row], col);
            table.entry((f, name)).and_modify(|c| c.status = Status::Rebound)
                .or_insert(Constant { loc, status, consumer: None });
        }
    }
    if table.is_empty() {
        return;
    }

    let im = &st.imports;
    let decl = &st.decls;
    let mut starred = FxHashMap::default();
    let mut dynamic = FxHashSet::default();
    let mut local = FxHashMap::default();
    let mut path = Vec::new();
    for f in 0..ix.file_count() {
        if !analysed_file(ix, f) {
            continue;
        }
        let ff = ix.file_facts(f);
        let view = ix.file_view(f);
        let test = is_test_file(ix, f);
        let use_kind = if !test { Status::Imported } else if opts.production_only { Status::TestsExcluded } else { Status::Tests };
        for d in ff.defs.range().skip(1) {
            if st.defs.parent[d] == 0 && let Some(n) = st.defs.name[d] && let Some(c) = table.get_mut(&(f, n)) {
                c.status = Status::Rebound;
            }
        }
        local.clear();
        for row in ff.imports.range() {
            let scope = im.scope[row];
            let bound = im.alias[row].or(im.name[row]).or_else(|| view.import_module(row).first().copied());
            if scope == 0 && im.load(row).is_none() && let Some(n) = bound && let Some(c) = table.get_mut(&(f, n)) {
                c.status = Status::Rebound;
            }
            if scope != 0 && let Some(n) = bound && let Global::Module(m) = imp.bound_by(ix, row) {
                local.insert((scope, n), m);
            }
            let m = imp.module_node(row);
            if m == NONE {
                continue;
            }
            let Some(owner) = ix.file(m) else { continue };
            if im.flags[row] & import_flags::STAR != 0 {
                if !test || !opts.production_only {
                    starred.insert(owner, f);
                }
            } else if let Some(n) = im.name[row] {
                reference(&mut table, owner, n, f, use_kind);
            }
        }
        let range = ff.decls.range();
        let module = |scope, base| local.get(&(scope, base)).copied().or_else(|| match imp.global(ix, f, base) {
            Some(Global::Module(m)) => Some(m),
            _ => None,
        });
        for d in range.clone() {
            let name = decl.name[d];
            let scope = decl.scope[d];
            if decl.kind[d] == 0 && let Some(c) = table.get_mut(&(f, name)) {
                c.status = Status::Rebound;
            } else if decl.kind[d] == DECL_GLOBAL_READ {
                reference(&mut table, f, name, f, Status::Read);
            } else if !test && matches!(decl.kind[d], DECL_LOOKUP | DECL_LOOKUP_CALL | DECL_DICTIONARY)
                && (d + 1 == range.end || decl.kind[d + 1] != DECL_DICT_KEY)
                && let Some(owner) = module(scope, name).and_then(|v| ix.file(v))
            {
                dynamic.insert(owner);
            } else if decl.kind[d] == DECL_CONSTANT_ATTRIBUTE {
                let mut start = d;
                while start > range.start && decl.kind[start - 1] == DECL_CONSTANT_RECEIVER {
                    start -= 1;
                }
                if start == d {
                    continue;
                }
                let mut owner = module(scope, decl.name[start]);
                for &part in &decl.name[start + 1..d] {
                    owner = owner.and_then(|v| {
                        let m = if let Some(file) = ix.file(v) {
                            imp.modules().file_mod(file)?
                        } else {
                            // A namespace package has no __init__.py row.
                            path.clear();
                            ix.qid(v, &mut path);
                            imp.modules().lookup(ix, &path)?
                        };
                        if let Global::Module(child) = imp.attribute(ix, m, part)? { Some(child) } else { None }
                    });
                }
                if let Some(owner) = owner.and_then(|v| ix.file(v)) {
                    reference(&mut table, owner, name, f, use_kind);
                }
            }
        }
    }

    let mut config = FxHashSet::default();
    if let Some(cfg) = opts.config.filter(|_| opts.name_fallback) {
        for i in 0..cfg.files() {
            config.extend(cfg.file(i).iter().copied());
        }
    }
    for (&(f, name), c) in &mut table {
        if !info.included[f as usize] {
            c.status = Status::Excluded;
            continue;
        }
        let ff = ix.file_facts(f);
        let public = !ix.str(name).starts_with(b"_");
        if imp.in_all(f, name) || public && ff.has(file_flags::ALL_PUBLIC) {
            c.status = Status::Exported;
            continue;
        }
        if c.status.review().is_none() {
            continue;
        }
        let library = public && dc.modes.library(f);
        let listed = ff.has(file_flags::ALL_DEFINED) && !ff.has(file_flags::ALL_DYNAMIC);
        if config.contains(&evidence_hash(ix.str(name))) {
            path.clear();
            path.extend_from_slice(ix.str(ix.file_module(f)));
            path.push(b'.');
            path.extend_from_slice(ix.str(name));
            if config.contains(&evidence_hash(&path)) {
                c.status = Status::ConfigPath;
                continue;
            }
            c.status = Status::ConfigName;
        } else if info.dynamic[f as usize] || dynamic.contains(&f) || public && ff.has(file_flags::ALL_DYNAMIC) {
            c.status = Status::Dynamic;
        } else if public && !listed && let Some(&consumer) = starred.get(&f) {
            c.status = Status::Wildcard;
            c.consumer = Some(consumer);
        } else if library && c.status == Status::Unread {
            c.status = if listed { Status::Omitted } else { Status::Library };
        }
        let Some((mut confidence, reasons, phrase)) = c.status.review() else { continue };
        if library {
            confidence = confidence.min(if listed { 70 } else { 30 });
        }
        if module_on && module_confidence(ix, dc, f) >= confidence {
            continue;
        }
        let args = [Arg::Name(name.to_raw()), Arg::Phrase(phrase)];
        out.push_with_reasons(UNUSED_CONSTANT, c.loc, SymbolId(ix.file_node(f)), confidence, &args, reasons);
        dc.stats.findings[5] += 1;
    }
    dc.constants = table;
}
