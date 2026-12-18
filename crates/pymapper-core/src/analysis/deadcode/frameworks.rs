//! Framework contracts used by dead-code analysis. Recognition requires an
//! external import or an actual external base, never just a class name.

use crate::extract::facts::import_flags;
use crate::index::{FileId, Index, NONE, NodeKind};
use crate::intern::{FxHashMap, Sym};
use crate::reach::{RootSet, root_kind};
use crate::resolve::{Classes, Global, Imports, class_flags};
use crate::roots::Origin;

mod automatic;
pub(super) use automatic::infer;

/// Alembic imports its environment and runs top-level revision hooks in
/// `versions/`. A matching hook name outside such a layout is insufficient.
pub(super) fn migrations(ix: &Index, opts: &super::DeadCodeOptions<'_>, included: &[bool], roots: &mut RootSet) {
    let upgrade = ix.strings().get(b"upgrade");
    let downgrade = ix.strings().get(b"downgrade");
    if upgrade.is_none() && downgrade.is_none() {
        return;
    }
    let mut locations = FxHashMap::default();
    if let Some(units) = opts.units {
        for (dir, test) in &units.alembic {
            if !opts.production_only || !test {
                locations.insert(dir.as_path(), NONE);
            }
        }
    }
    for f in 0..ix.file_count() {
        let path = ix.file_path(f);
        if included[f as usize] && path.ends_with("env.py") && let Some(dir) = path.parent() {
            locations.insert(dir, ix.file_node(f));
        }
    }
    if locations.is_empty() {
        return;
    }
    for f in 0..ix.file_count() {
        if !included[f as usize] {
            continue;
        }
        let path = ix.file_path(f);
        let Some(dir) = path.parent().filter(|p| p.ends_with("versions")).and_then(|p| p.parent()) else { continue };
        let Some(&env) = locations.get(dir) else { continue };
        // Alembic skips package initialisers and editor lock files.
        let Some(name) = path.file_name().map(|s| s.as_encoded_bytes()) else { continue };
        if !name.ends_with(b".py") || name.starts_with(b"__init__") || name.starts_with(b".#") {
            continue;
        }
        let module = ix.file_node(f);
        for v in ix.children(module) {
            if ix.kind(v) == NodeKind::Function && [upgrade, downgrade].contains(&Some(ix.name_sym(v))) {
                roots.add(v, root_kind::SCRIPT);
                roots.add(module, root_kind::SCRIPT);
                if env != NONE {
                    roots.add(env, root_kind::SCRIPT);
                }
            }
        }
    }
}

/// Expand the head through the written import. This works even for unloaded
/// modules and for lazy package exports such as pydantic.BaseModel.
fn imported(ix: &Index, imp: &Imports, f: FileId, chain: &[Sym], buf: &mut Vec<u8>) -> bool {
    let Some((&head, tail)) = chain.split_first() else { return false };
    let Some(row) = imp.global_import(f, head) else { return false };
    import_path(ix, imp, f, row as usize, tail, buf, |_| true)
}

fn import_path(
    ix: &Index,
    imp: &Imports,
    mut f: FileId,
    mut row: usize,
    mut tail: &[Sym],
    buf: &mut Vec<u8>,
    include: impl Fn(FileId) -> bool,
) -> bool {
    buf.clear();
    let st = &ix.facts().imports;
    // Local re-exports are common. Stop at an actual local definition and
    // bound the walk even when the import graph contains a cycle.
    for _ in 0..8 {
        let m = imp.module_node(row);
        if m != NONE && let Some(owner) = ix.file(m) && ix.file_origin(owner) == Origin::FirstParty {
            if !include(owner) {
                return false;
            }
            if let Some(via) = imp.via(row) && ix.file_facts(owner).imports.range().contains(&(via as usize)) {
                row = via as usize;
            } else if let Some((&member, rest)) = tail.split_first()
                && matches!(imp.bound_by(ix, row), Global::Module(_))
                && let Some(next) = imp.global_import(owner, member)
            {
                row = next as usize;
                tail = rest;
            } else {
                return false;
            }
            f = owner;
            continue;
        }
        if st.level[row] != 0 {
            return false;
        }
        let mut module = ix.file_view(f).import_module(row);
        if st.flags[row] & import_flags::FROM == 0 && st.alias[row].is_none() {
            // `import a.b` binds just `a`.
            module = &module[..module.len().min(1)];
        }
        for &part in module.iter().chain(st.name[row].iter()).chain(tail) {
            if !buf.is_empty() {
                buf.push(b'.');
            }
            buf.extend_from_slice(ix.str(part));
        }
        return true;
    }
    false
}

const HTTP: u8 = 1;
const MODEL: u8 = 2;
const UNKNOWN: u8 = 4;
const SIMPLE: u8 = 8;
const SETTINGS: u8 = 16;

fn family(module: &[u8], name: &[u8]) -> u8 {
    match (module, name) {
        (b"http.server", b"BaseHTTPRequestHandler") => HTTP,
        (b"http.server", b"SimpleHTTPRequestHandler" | b"CGIHTTPRequestHandler") => HTTP | SIMPLE,
        (b"pydantic" | b"pydantic.main" | b"pydantic.v1" | b"pydantic.v1.main", b"BaseModel")
        | (b"pydantic" | b"pydantic.root_model", b"RootModel") => MODEL,
        (b"pydantic" | b"pydantic.v1" | b"pydantic_settings" | b"pydantic_settings.main", b"BaseSettings") => MODEL | SETTINGS,
        _ => 0,
    }
}

/// One byte per class, local to the PM4 pass.
#[derive(Default, Clone, Copy)]
pub(super) struct Contract(u8);

impl Contract {
    pub(super) fn known(self) -> bool {
        self.0 & (HTTP | MODEL) != 0
    }

    pub(super) fn unknown(self) -> bool {
        !self.known() || self.0 & UNKNOWN != 0
    }

    pub(super) fn hook(self, name: &[u8]) -> bool {
        if self.0 & HTTP != 0 {
            // BaseHTTPRequestHandler builds "do_" + the HTTP verb at runtime.
            if let Some(verb) = name.strip_prefix(b"do_") {
                return verb.first().is_some_and(u8::is_ascii_uppercase)
                    && verb.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_');
            }
            if matches!(name, b"handle" | b"setup" | b"finish" | b"parse_request" | b"handle_one_request"
                | b"handle_expect_100" | b"send_error" | b"send_response" | b"send_response_only" | b"send_header"
                | b"end_headers" | b"flush_headers" | b"log_request" | b"log_error" | b"log_message"
                | b"version_string" | b"date_time_string" | b"log_date_time_string" | b"address_string") {
                return true;
            }
            if self.0 & SIMPLE != 0 && matches!(name, b"send_head" | b"list_directory" | b"translate_path" | b"copyfile" | b"guess_type") {
                return true;
            }
        }
        if self.0 & SETTINGS != 0 && name == b"settings_customise_sources" {
            return true;
        }
        self.0 & MODEL != 0 && matches!(name,
            b"model_post_init" | b"model_parametrized_name" | b"model_validate" | b"model_validate_json"
            | b"model_validate_strings" | b"model_dump" | b"model_dump_json" | b"model_json_schema"
            | b"model_rebuild" | b"model_construct" | b"model_copy" | b"validate" | b"construct" | b"copy"
            | b"dict" | b"json" | b"schema" | b"schema_json" | b"parse_obj" | b"parse_raw" | b"parse_file"
            | b"from_orm" | b"update_forward_refs")
    }
}

pub(super) fn contracts(ix: &Index, imp: &Imports, cl: &Classes) -> Vec<Contract> {
    let mut out = vec![Contract::default(); cl.len() as usize];
    let bases: &[&[u8]] = &[b"BaseHTTPRequestHandler", b"SimpleHTTPRequestHandler", b"CGIHTTPRequestHandler",
        b"BaseModel", b"RootModel", b"BaseSettings"];
    if !bases.iter().any(|s| ix.strings().get(s).is_some()) {
        return out;
    }
    let external = |c| {
        let v = cl.node(c);
        let Some(f) = ix.file(v) else { return 0 };
        if ix.file_origin(f) == Origin::FirstParty { 0 } else { family(ix.str(ix.file_module(f)), ix.name(v)) }
    };
    let mut buf = Vec::new();
    for c in 0..cl.len() {
        let v = cl.node(c);
        let Some(f) = ix.file(v) else { continue };
        if ix.file_origin(f) != Origin::FirstParty {
            out[c as usize].0 = external(c);
            continue;
        }
        let view = ix.file_view(f);
        let mut flags = 0;
        let mut other = 0;
        for r in view.bases(v - ix.file_node(f)) {
            if ix.facts().bases.keyword[r].is_some() {
                continue;
            }
            let chain = view.base_chain(r);
            if imported(ix, imp, f, chain, &mut buf) && let Some(dot) = buf.iter().rposition(|&c| c == b'.') {
                let kind = family(&buf[..dot], &buf[dot + 1..]);
                if kind != 0 {
                    flags |= kind;
                    continue;
                }
            }
            if !chain.last().is_some_and(|&s| matches!(ix.str(s), b"object" | b"Generic" | b"Protocol" | b"ABC")) {
                other += 1;
            }
        }
        // A second unknown base can still supply arbitrary overrides. Loaded
        // local mixins contribute their own flags through the MRO below.
        if other > 0 && cl.flags(c) & class_flags::INCOMPLETE != 0
            && other > cl.bases(c).iter().filter(|&&b| external(b) & flags == 0).count()
        {
            flags |= UNKNOWN;
        }
        out[c as usize].0 = flags;
    }
    for c in 0..cl.len() {
        for &k in cl.mro(c).iter().skip(1) {
            out[c as usize].0 |= out[k as usize].0;
        }
    }
    out
}
