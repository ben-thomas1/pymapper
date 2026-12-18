//! Dependency presets require a matching import or constructed receiver.
//! Explicit presets and user globs retain their broader, as-written semantics.

use std::sync::LazyLock;

use crate::analysis::deadcode::{DeadCodeOptions, Why};
use crate::config::{GlobSet, Preset};
use crate::extract::facts::{ValueKind, binding_flags, def_flags, import_flags};
use crate::index::{FileId, Index, NodeKind};
use crate::intern::{FxHashMap, Sym};
use crate::reach::{FileModes, RootSet, root_kind};
use crate::resolve::{Global, Imports};

struct Rules {
    decorators: GlobSet,
    bases: GlobSet,
}

static RULES: LazyLock<Vec<Rules>> = LazyLock::new(|| Preset::ALL.iter().map(|p| {
    let rules = p.rules();
    let decorators = if *p == Preset::Pydantic { rules.members } else { rules.decorators };
    Rules {
        decorators: GlobSet::new(decorators).expect("tested preset patterns"),
        bases: GlobSet::new(rules.bases).expect("tested preset patterns"),
    }
}).collect());

#[derive(Clone, Copy)]
enum Binding {
    Import(usize),
    Instance(Preset),
    Other,
}

/// A first-party import hop must remain in this unit and in the selected
/// production/test files. External packages are checked by their import paths.
#[derive(Clone, Copy)]
struct Source<'a> {
    ix: &'a Index,
    imp: &'a Imports,
    modes: &'a FileModes,
    included: &'a [bool],
    f: FileId,
}

impl Source<'_> {
    fn includes(self, owner: FileId) -> bool {
        self.included[owner as usize] && self.modes.unit(owner) == self.modes.unit(self.f)
    }

    fn path(self, row: usize, tail: &[Sym], out: &mut Vec<u8>) -> bool {
        super::import_path(self.ix, self.imp, self.f, row, tail, out, |owner| self.includes(owner))
    }
}

type Rows = std::iter::Peekable<std::ops::Range<usize>>;

#[derive(Default)]
struct Scope {
    names: FxHashMap<(u32, Sym), Binding>,
    imported: FxHashMap<FileId, FxHashMap<Sym, Preset>>,
    buf: Vec<u8>,
}

impl Scope {
    fn lookup(&self, mut scope: u32, name: Sym, parent: &[u32]) -> Binding {
        loop {
            if let Some(&binding) = self.names.get(&(scope, name)) {
                return binding;
            }
            if scope == 0 {
                return Binding::Other;
            }
            scope = parent[scope as usize];
        }
    }

    /// Merge the two source-ordered streams only up to the next declaration.
    fn advance(&mut self, src: Source<'_>, imports: &mut Rows, bindings: &mut Rows, start: u32) {
        let st = src.ix.facts();
        let view = src.ix.file_view(src.f);
        let parent = &st.defs.parent[src.ix.file_facts(src.f).defs.range()];
        loop {
            let il = imports.peek().map_or(u32::MAX, |&i| st.imports.line[i]);
            let bl = bindings.peek().map_or(u32::MAX, |&i| st.bindings.line[i]);
            if il.min(bl) >= start {
                break;
            }
            if il <= bl {
                let i = imports.next().expect("preceding import");
                if st.imports.flags[i] & (import_flags::STAR | import_flags::TYPE_CHECKING) != 0 || st.imports.load(i).is_some() {
                    continue;
                }
                let name = st.imports.alias[i].or(st.imports.name[i]).or_else(|| view.import_module(i).first().copied());
                if let Some(name) = name {
                    self.names.insert((st.imports.scope[i], name), Binding::Import(i));
                }
            } else {
                let i = bindings.next().expect("preceding assignment");
                let b = &st.bindings;
                if b.target_len[i] != 1 || b.flags[i] & binding_flags::TYPE_CHECKING != 0 {
                    continue;
                }
                let mut value = Binding::Other;
                if !b.retains_prior(i) && let Some((&head, tail)) = view.binding_value(i).split_first() {
                    let source = self.lookup(b.scope[i], head, parent);
                    match (b.value_kind(i), source) {
                        (ValueKind::Call, Binding::Import(r)) if src.path(r, tail, &mut self.buf) => {
                            value = constructor(&self.buf);
                        }
                        (ValueKind::Name, _) if tail.is_empty() => value = source,
                        _ => {}
                    }
                }
                self.names.insert((b.scope[i], b.target[i]), value);
            }
        }
    }

    /// For `from app import router` and `import app; @app.router.get`, index
    /// only the imported modules that actually supply decorator receivers.
    fn imported_instance<'a>(&mut self, src: Source<'_>, row: usize, tail: &'a [Sym]) -> Option<(Preset, &'a [Sym])> {
        let ix = src.ix;
        let (module, name, rest) = match src.imp.bound_by(ix, row) {
            Global::Variable(m) => (m, ix.facts().imports.name[row]?, tail),
            Global::Module(m) => (m, *tail.first()?, &tail[1..]),
            _ => return None,
        };
        let owner = ix.file(module)?;
        if !src.includes(owner) {
            return None;
        }
        let objects = self.imported.entry(owner).or_insert_with(|| {
            let ff = ix.file_facts(owner);
            let mut other = Scope::default();
            other.advance(Source { f: owner, ..src }, &mut ff.imports.range().peekable(), &mut ff.bindings.range().peekable(), u32::MAX);
            other.names.into_iter().filter_map(|(key, value)| match (key, value) {
                ((0, name), Binding::Instance(p)) => Some((name, p)),
                _ => None,
            }).collect()
        });
        Some((*objects.get(&name)?, rest))
    }

    /// Resolve a direct decorator or one shallow method of a proven object.
    /// Return a canonical dotted path in `buf` for the existing preset globs.
    fn decorator(&mut self, src: Source<'_>, binding: Binding, tail: &[Sym]) -> Option<Preset> {
        let ix = src.ix;
        let (p, tail) = match binding {
            Binding::Import(r) if src.path(r, tail, &mut self.buf) => {
                return match self.buf.split(|&b| b == b'.').next()? {
                    b"click" => Some(Preset::Click),
                    b"pytest" | b"pytest_asyncio" => Some(Preset::Pytest),
                    b"django" if self.buf.starts_with(b"django.dispatch.") || self.buf.starts_with(b"django.contrib.admin.") => Some(Preset::Django),
                    b"pydantic" => Some(Preset::Pydantic),
                    _ => None,
                };
            }
            Binding::Import(r) => self.imported_instance(src, r, tail)?,
            Binding::Instance(p) => (p, tail),
            Binding::Other => return None,
        };
        self.buf.clear();
        self.buf.extend_from_slice(p.as_str().as_bytes());
        if p == Preset::Django {
            self.buf.extend_from_slice(b".register");
        }
        let method = match tail {
            [name] => name,
            [cli, name] if p == Preset::Flask && ix.str(*cli) == b"cli" && matches!(ix.str(*name), b"command" | b"group") => {
                self.buf.extend_from_slice(b".cli");
                name
            }
            _ => return None,
        };
        self.buf.push(b'.');
        self.buf.extend_from_slice(ix.str(*method));
        Some(p)
    }
}

fn constructor(path: &[u8]) -> Binding {
    match path {
        b"fastapi.FastAPI" | b"fastapi.applications.FastAPI" | b"fastapi.APIRouter" | b"fastapi.routing.APIRouter"
        | b"starlette.applications.Starlette" | b"starlette.routing.Router" => Binding::Instance(Preset::Fastapi),
        b"flask.Flask" | b"flask.app.Flask" | b"flask.Blueprint" | b"flask.blueprints.Blueprint" => Binding::Instance(Preset::Flask),
        b"django.template.Library" | b"django.template.library.Library" => Binding::Instance(Preset::Django),
        b"click.Group" | b"click.core.Group" => Binding::Instance(Preset::Click),
        _ => Binding::Other,
    }
}

/// Automatic base matches should not promote a class's application helpers.
fn base_hook(path: &[u8], name: &[u8]) -> bool {
    match path {
        b"django.apps.AppConfig" => name == b"ready",
        b"django.core.management.base.BaseCommand" => matches!(name, b"handle" | b"add_arguments"),
        b"django.forms.Form" | b"django.forms.ModelForm" => name == b"clean" || name.starts_with(b"clean_"),
        b"starlette.middleware.base.BaseHTTPMiddleware" => name == b"dispatch",
        b"starlette.endpoints.WebSocketEndpoint" => matches!(name, b"on_connect" | b"on_receive" | b"on_disconnect"),
        b"click.Command" | b"click.Group" | b"click.MultiCommand" => matches!(name, b"invoke" | b"get_command" | b"list_commands"),
        b"click.ParamType" => name == b"convert",
        b"unittest.TestCase" | b"unittest.IsolatedAsyncioTestCase" => name.starts_with(b"test")
            || matches!(name, b"setUp" | b"tearDown" | b"setUpClass" | b"tearDownClass" | b"asyncSetUp" | b"asyncTearDown"),
        _ if path.starts_with(b"django.views.") || path.starts_with(b"flask.views.") || path == b"starlette.endpoints.HTTPEndpoint" =>
            matches!(name, b"dispatch" | b"dispatch_request" | b"get" | b"post" | b"put" | b"patch" | b"delete" | b"head" | b"options" | b"trace"),
        _ => false,
    }
}

/// Walk decorators in source order. A local shadow, including a parameter,
/// blocks an outer receiver. Later assignments cannot change an earlier route.
pub(in crate::analysis::deadcode) fn infer(
    ix: &Index,
    imp: &Imports,
    opts: &DeadCodeOptions<'_>,
    modes: &FileModes,
    included: &[bool],
    roots: &mut RootSet,
    seeds: &mut [u8],
) {
    let Some(units) = opts.units else { return };
    if !(0..units.len()).any(|u| !units.presets(u).is_empty()) {
        return;
    }
    let st = ix.facts();
    let mut sc = Scope::default();
    for f in 0..ix.file_count() {
        if !included[f as usize] {
            continue;
        }
        let src = Source { ix, imp, modes, included, f };
        let enabled = units.presets(modes.unit(f));
        let ff = ix.file_facts(f);
        let flask = enabled.contains(&Preset::Flask);
        if enabled.is_empty() || ff.imports.len == 0 || (!flask && ff.decorators.len == 0 && ff.bases.len == 0) {
            continue;
        }
        sc.names.clear();
        let view = ix.file_view(f);
        let parent = &st.defs.parent[ff.defs.range()];
        let mut imports = ff.imports.range().peekable();
        let mut bindings = ff.bindings.range().peekable();
        for d in 1..ff.defs.len {
            let v = ix.def_node(f, d);
            let row = ff.defs.start as usize + d as usize;
            let scope = parent[d as usize];
            let start = st.defs.start_line[row];
            sc.advance(src, &mut imports, &mut bindings, start);
            let mut binding = Binding::Other;
            for i in view.decorators(d) {
                let Some((&head, tail)) = view.decorator_chain(i).split_first() else { continue };
                let source = sc.lookup(scope, head, parent);
                let Some(preset) = sc.decorator(src, source, tail) else { continue };
                if !enabled.contains(&preset) || (opts.production_only && preset == Preset::Pytest)
                    || !RULES[preset as usize].decorators.is_match(&sc.buf)
                {
                    continue;
                }
                if preset == Preset::Pydantic {
                    if st.defs.flags[row] & def_flags::METHOD != 0 {
                        seeds[v as usize] = Why::Member as u8;
                    }
                } else {
                    roots.add(v, root_kind::DECORATOR);
                    if preset == Preset::Flask && scope != 0 && parent[scope as usize] == 0
                        && matches!(ix.name(ix.def_node(f, scope)), b"create_app" | b"make_app")
                    {
                        roots.add(ix.def_node(f, scope), root_kind::NAME);
                    }
                    if preset == Preset::Click && sc.buf.ends_with(b".group") {
                        binding = Binding::Instance(Preset::Click);
                    }
                }
            }
            for i in view.bases(d) {
                if st.bases.keyword[i].is_none()
                    && let Some((&head, tail)) = view.base_chain(i).split_first()
                    && let Binding::Import(r) = sc.lookup(scope, head, parent)
                    && src.path(r, tail, &mut sc.buf)
                    && enabled.iter().any(|&p| (!opts.production_only || p != Preset::Pytest) && RULES[p as usize].bases.is_match(&sc.buf))
                {
                    roots.add(v, root_kind::BASE);
                    for method in ix.children(v).filter(|&m| ix.kind(m) == NodeKind::Function) {
                        if base_hook(&sc.buf, ix.name(method)) {
                            roots.add(method, root_kind::BASE);
                        }
                    }
                    break;
                }
            }
            sc.names.insert((scope, ix.name_sym(v)), binding);
            for p in view.params(d) {
                sc.names.insert((d, st.params.name[p]), Binding::Other);
            }
            if flask && scope == 0 && matches!(ix.name(v), b"create_app" | b"make_app") {
                for i in ff.calls.range().filter(|&i| st.calls.scope[i] == d) {
                    if let Some((&head, tail)) = view.call_chain(i).split_first()
                        && let Binding::Import(r) = sc.lookup(d, head, parent)
                        && src.path(r, tail, &mut sc.buf)
                        && matches!(&sc.buf[..], b"flask.Flask" | b"flask.app.Flask")
                    {
                        roots.add(v, root_kind::NAME);
                        break;
                    }
                }
            }
        }
    }
}
