//! Tests of the evidence and confidence additions: string and config references, quoted
//! types, external overrides, member presets, auto-mode decisions, reasons and wording.

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use super::tests::{Fx, fx, load_dir};
use super::*;
use crate::config::{Config, Preset};
use crate::extract::config::{ConfigEvidence, config_tokens};
use crate::index::{Inputs, load};
use crate::reach::ModeReason;
use crate::resolve::{Attribution, resolve_calls, resolve_imports};
use crate::roots::{FileStatus, Origin};
use crate::rules::dead_code::{self as dc_rules, reason};

/// One finding: rule, qid (or `qid:name` for PM405), confidence, phrase index, reasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) rule: String,
    pub(super) qid: String,
    pub(super) conf: u8,
    pub(super) phrase: Option<u32>,
    pub(super) reasons: u32,
}

pub(super) fn collect(f: &Fx, opts: &DeadCodeOptions<'_>) -> (DeadCode, Vec<Row>) {
    let mut out = Findings::new();
    let dc = run(&f.ix, &f.imp, &f.calls, opts, Emit::ALL, &mut out);
    let rows = out
        .iter()
        .map(|(x, args)| {
            let mut qid = f.ix.qid_string(x.symbol.0);
            let mut phrase = None;
            for a in args {
                match *a {
                    Arg::Phrase(p) => phrase = Some(p),
                    Arg::Name(raw) => {
                        let s = crate::intern::Sym::from_raw(raw).expect("sym");
                        qid = format!("{qid}:{}", String::from_utf8_lossy(f.ix.str(s)));
                    }
                    _ => {}
                }
            }
            Row { rule: x.rule.to_string(), qid, conf: x.confidence, phrase, reasons: x.reasons }
        })
        .collect();
    (dc, rows)
}

pub(super) fn app_opts<'a>() -> DeadCodeOptions<'a> {
    DeadCodeOptions { mode: Mode::Application, ..DeadCodeOptions::default() }
}

pub(super) fn find<'r>(rows: &'r [Row], qid: &str) -> Option<&'r Row> {
    rows.iter().find(|r| r.qid == qid)
}

/// A fresh temporary directory.
fn temp_dir(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pymapper-dc-ev-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (rel, src) in files {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(&p, src).expect("write");
    }
}

/// Dotted module name of a path relative to an import root.
fn module_name(rel: &str) -> String {
    let rel = rel.strip_suffix(".py").unwrap_or(rel);
    let rel = rel.strip_suffix("/__init__").unwrap_or(rel);
    rel.replace('/', ".")
}

/// First-party files plus third-party files (another import root, its own group).
fn fx_mixed(first: &[(&str, &str)], third: &[(&str, &str)]) -> Fx {
    let dir = temp_dir("mixed");
    let (fp, tp) = (dir.join("fp"), dir.join("tp"));
    write_files(&fp, first);
    write_files(&tp, third);
    let mut inp = Inputs::new();
    let g1 = inp.add_group(b"proj", Origin::FirstParty, None);
    let g2 = inp.add_group(b"ext", Origin::ThirdParty, None);
    for (root, files, g) in [(&fp, first, g1), (&tp, third, g2)] {
        for (rel, _) in files {
            let p = root.join(rel);
            inp.push(p.as_os_str().as_bytes(), g, module_name(rel).as_bytes(), FileStatus::Active).expect("push");
        }
    }
    let ix = load(inp);
    let imp = resolve_imports(&ix, &Attribution::new());
    let calls = resolve_calls(&ix, &imp);
    let _ = fs::remove_dir_all(&dir);
    Fx { ix, imp, calls }
}

#[test]
fn string_references_by_dotted_path() {
    let f = fx(&[
        (
            "main.py",
            "X = ['pkg.mod:factory', 'pkg.mod.Klass', 'pkg.plug', 'pkg.mod.not_here', 'pkg.mod:a:b', 'other words']\n\n\
             if __name__ == '__main__':\n    pass\n",
        ),
        ("pkg/__init__.py", ""),
        ("pkg/mod.py", "def factory():\n    helper()\n\ndef helper():\n    pass\n\nclass Klass:\n    pass\n\ndef unrelated():\n    pass\n"),
        ("pkg/plug.py", "def p():\n    pass\n"),
        ("pkg/other.py", "def lonely():\n    pass\n"),
    ]);
    let (dc, rows) = collect(&f, &app_opts());
    let lv = |q: &str| (dc.level(f.node(q)), dc.why(f.node(q)));
    assert_eq!(lv("pkg.mod:factory"), (level::REFERENCED, Why::StringRef));
    assert_eq!(lv("pkg.mod:Klass"), (level::REFERENCED, Why::StringRef));
    // Callees of a referenced def inherit its level.
    assert_eq!(dc.level(f.node("pkg.mod:helper")), level::REFERENCED);
    // `pkg.mod:factory` names the module too; `pkg.plug` is a module path.
    assert_eq!(dc.module_why(f.node("pkg.mod")), Some(Why::StringRef));
    assert_eq!(dc.module_level(f.node("pkg.plug")), Some(level::REFERENCED));
    // Strings that name nothing (or are not paths) keep the rest unused.
    let r = find(&rows, "pkg.mod:unrelated").expect("unrelated reported");
    assert_eq!((r.conf, r.reasons), (100, reason::NO_REFERENCES));
    let m = find(&rows, "pkg.other").expect("module reported");
    assert_eq!((m.rule.as_str(), m.conf, m.phrase), ("PM404", 100, Some(dc_rules::IMP_NEVER)));

    // A file outside any package (not importable) references by path too.
    let f = fx(&[
        ("pkg/__init__.py", ""),
        ("pkg/other.py", "def lonely():\n    pass\n\ndef left():\n    pass\n"),
        ("my-scripts/run.py", "import subprocess\nsubprocess.run(['uvicorn', 'pkg.other:lonely', '--factory'])\n"),
    ]);
    let (dc, rows) = collect(&f, &app_opts());
    assert_eq!(dc.why(f.node("pkg.other:lonely")), Why::StringRef);
    assert_eq!(find(&rows, "pkg.other:left").map(|r| r.conf), Some(100));
}

#[test]
fn computed_attributes_apply_only_to_the_receiver() {
    let handlers = "def add_signature(): pass\ndef from_item(): pass\ndef _hidden(): pass\ndef escape(): pass\n";
    for (key, expected) in [
        ("op + '_signature'", "add_signature"),
        ("((op + '_signature'))", "add_signature"),
        ("f'{op}_signature'", "add_signature"),
        ("'%s_signature' % op", "add_signature"),
        ("'from_%s' % (op,)", "from_item"),
        ("'from_%s' % op.strip().lower()", "from_item"),
        ("'from_' + op", "from_item"),
        ("prefix + op", "from_item"),
        ("saved", "from_item"),
        ("f'_{op}'", "_hidden"),
    ] {
        let app = format!("import handlers as h, unrelated\n\
            def dispatch(op):\n    prefix = 'from_'\n    saved = 'from_' + op\n    return getattr(h, {key})()\n\
            if __name__ == '__main__': dispatch('add')\n");
        let f = fx(&[("app.py", &app), ("handlers.py", handlers), ("unrelated.py", handlers)]);
        let (dc, _) = f.app();
        for module in ["handlers", "unrelated"] {
            for name in ["add_signature", "from_item", "_hidden", "escape"] {
                let id = format!("{module}:{name}");
                let want = if module == "handlers" && name == expected { level::DYNAMIC } else { 0 };
                assert_eq!(dc.level(f.node(&id)), want, "{key} {id}");
            }
        }
    }
}

#[test]
fn dynamic_registration_follows_only_the_forwarded_receiver() {
    let f = fx(&[
        ("hooks.py", "def prepare(cls, key): return getattr(cls, '_eval_%s' % key, None)\n"),
        ("app.py", r#"
from hooks import prepare as install

class Base:
    def __init_subclass__(cls):
        install(cls, 'size')

class Child(Base):
    def _eval_size(self): pass
    def _other(self): pass

class Unrelated:
    def route(self, x): install(x, 'size')
    def _eval_size(self): pass

Child()
Unrelated().route(None)
"#),
    ]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("app:Child._eval_size")), level::DYNAMIC);
    assert_eq!(dc.level(f.node("app:Child._other")), level::DEAD);
    assert_eq!(dc.level(f.node("app:Unrelated._eval_size")), level::DEAD);
}

#[test]
fn delegated_lookups_match_the_key_position_and_receiver() {
    let f = fx(&[("app.py", r#"
def via_prefix(obj, prefix, name):
    key = '%s_%s' % (prefix, name)
    return getattr(obj, key, None)

class Base:
    @staticmethod
    def lookup(obj, key):
        return getattr(obj, key, None)
    def fetch(self, unused, key):
        return getattr(self, key, None)
    def run(self, name):
        via_prefix(self, 'open', name)
        if name:
            key = 'read_%s' % name
        else:
            key = 'read_%s' % name.lower()
        other = 'skip_' + name
        self.fetch(other, key)
        target = self
        field = f'write_{name}'
        Base.lookup(target, field)
        target = object()
        via_prefix(target, 'skip', name)

class Child(Base):
    def open_file(self): pass
    def opener(self): pass
    def read_file(self): pass
    def write_file(self): pass
    def skip_file(self): pass

Child().run(input())
"#)]);
    let (dc, _) = f.app();
    for name in ["open_file", "read_file", "write_file"] {
        assert_eq!(dc.level(f.node(&format!("app:Child.{name}"))), level::DYNAMIC, "{name}");
    }
    for name in ["opener", "skip_file"] {
        assert_eq!(dc.level(f.node(&format!("app:Child.{name}"))), level::DEAD, "{name}");
    }
}

#[test]
fn percent_dispatch_keeps_both_affixes_through_a_saved_lookup() {
    let f = fx(&[("app.py", r#"
class Handler:
    def choose(self, args):
        owner = self
        key = 'unused_%s' % args[0]
        fmt = '_auth_%s_impl'
        key = fmt % args[0].lower().replace('-', '_')
        fmt = 'unused_%s'
        return getattr(owner, key)
    def _auth_login_impl(self): self.complete()
    def complete(self): pass
    def _auth_other(self): pass
    def other_impl(self): pass
    def unused_method(self): pass
class Other:
    def _auth_login_impl(self): pass
Handler().choose(['LOGIN'])
Other()
"#)]);
    let (dc, _) = f.app();
    for name in ["Handler._auth_login_impl", "Handler.complete"] {
        assert_eq!(dc.level(f.node(&format!("app:{name}"))), level::DYNAMIC, "{name}");
    }
    for name in ["Handler._auth_other", "Handler.other_impl", "Handler.unused_method", "Other._auth_login_impl"] {
        assert_eq!(dc.level(f.node(&format!("app:{name}"))), 0, "{name}");
    }
    let f = fx(&[
        ("app.py", "import api as h\ngetattr(h, 'load_%%s' % (), None)\nprint('load_%s' % kind)\n"),
        ("api.py", "def load_one(): pass\ndef stale(): pass\n"),
    ]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("api:load_one")), 0);
    assert_eq!(dc.level(f.node("api:stale")), 0);
}

#[test]
fn dynamic_method_patterns_follow_inheritance_without_spreading_by_name() {
    let f = fx(&[
        ("base.py", "class Printer:\n    def show(self, key): return getattr(self, f'get_{key}_ids')()\n"),
        ("app.py", "from base import Printer\nclass User(Printer):\n    def get_user_ids(self): pass\n    def get_user(self): pass\n\
            class Other:\n    def get_user_ids(self): pass\n\
            def get_unused(): pass\nif __name__ == '__main__': User().show('user'); Other()\n"),
        ("test_other.py", "def test_lookup(obj): getattr(obj, f'get_{key}_ids')()\n"),
    ]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("app:User.get_user_ids")), level::DYNAMIC);
    for name in ["app:User.get_user", "app:Other.get_user_ids", "app:get_unused"] {
        assert_eq!(dc.level(f.node(name)), level::DEAD, "{name}");
    }
}

#[test]
fn computed_method_reads_follow_simple_constructors_and_self_aliases() {
    for receiver in ["C()", "(C(1))", "owner", "(self)"] {
        let app = format!("class C:\n    def __init__(self, flag=False): pass\n    def route(self, key):\n        owner = self\n        return getattr({receiver}, ('load_' + key))()\n\
            \x20   def load_png(self): pass\n    def unused(self): pass\n\
            class Other:\n    def load_png(self): pass\n\
            if __name__ == '__main__': C().route('png'); Other()\n");
        let f = fx(&[("app.py", &app)]);
        let (dc, _) = f.app();
        assert_eq!(dc.level(f.node("app:C.load_png")), level::DYNAMIC, "{receiver}");
        assert_eq!(dc.level(f.node("app:C.unused")), 0, "{receiver}");
        assert_eq!(dc.level(f.node("app:Other.load_png")), 0, "{receiver}");
    }
}

#[test]
fn dictionary_keys_protect_only_the_selected_namespace_and_name() {
    let callbacks = "def callback(): pass\ndef unused(): pass\n";
    for expr in ["m.__dict__['callback']()", "vars(m)['callback']()", "vars(m).get('callback')()"] {
        let app = format!("import handlers as m, other\nif __name__ == '__main__': {expr}\n");
        let f = fx(&[("app.py", &app), ("handlers.py", callbacks), ("other.py", callbacks)]);
        let (dc, _) = f.app();
        assert_eq!(dc.level(f.node("handlers:callback")), level::LINKED, "{expr}");
        for name in ["handlers:unused", "other:callback", "other:unused"] {
            assert_eq!(dc.level(f.node(name)), level::DEAD, "{expr} {name}");
        }
        let app = format!("import api as m\ndef old(): m.callback()\nif __name__ == '__main__': {expr}\n");
        let f = fx(&[("app.py", &app), ("api.py", "from handlers import callback\n"), ("handlers.py", callbacks)]);
        let (dc, rows) = collect(&f, &app_opts());
        assert_eq!(dc.level(f.node("handlers:callback")), level::LINKED, "{expr}");
        assert_eq!(dc.level(f.node("app:old")), level::DEAD, "{expr}");
        assert!(find(&rows, "api:callback").is_none(), "{rows:?}");
    }
    let f = fx(&[("app.py", "def callback(): pass\ndef old(): callback()\ndef stale(): pass\n\
        def invoke(callback): return globals()['callback']()\nif __name__ == '__main__': invoke(None)\n")]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("app:callback")), level::LINKED);
    assert_eq!(dc.level(f.node("app:old")), level::DEAD);
    assert_eq!(dc.level(f.node("app:stale")), level::DEAD);
    let f = fx(&[
        ("pkg/__init__.py", ""), ("pkg/names.py", "from .data import Ack, Spare\n"),
        ("pkg/data.py", "Ack = 1\nSpare = 2\n"),
        ("app.py", "def use():\n    from pkg import names\n    return names.__dict__['Ack']\nuse()\n"),
    ]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["pkg.names:Spare"]);
}

#[test]
fn computed_dictionary_keys_do_not_exempt_the_caller_or_other_modules() {
    let callbacks = "def load_png(): pass\ndef plain(): pass\n";
    for (expr, plain) in [
        ("m.__dict__[name]()", level::DYNAMIC),
        ("vars(m)[name]()", level::DYNAMIC),
        ("m.__dict__['load_' + name]()", level::DEAD),
    ] {
        let app = format!("import handlers as m, other\ndef invoke(name): return {expr}\ndef stale(): pass\ninvoke(input())\n");
        let f = fx(&[("app.py", &app), ("handlers.py", callbacks), ("other.py", callbacks)]);
        let (dc, _) = f.app();
        assert_eq!(dc.level(f.node("handlers:load_png")), level::DYNAMIC, "{expr}");
        assert_eq!(dc.level(f.node("handlers:plain")), plain, "{expr}");
        assert_eq!(dc.level(f.node("app:stale")), level::DEAD, "{expr}");
        assert_eq!(dc.level(f.node("other:load_png")), level::DEAD, "{expr}");
    }
}

#[test]
fn logging_a_namespace_does_not_register_its_siblings() {
    let f = fx(&[
        ("app.py", "import target, other\nprint(vars(other).values(), other.__dict__)\nvars(target)['run']()\n"),
        ("target.py", "def run(): pass\n"),
        ("other.py", "def run(): pass\ndef spare(): pass\n"),
    ]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("target:run")), level::LINKED);
    assert_eq!(dc.level(f.node("other:run")), level::DEAD);
    assert_eq!(dc.level(f.node("other:spare")), level::DEAD);
}

#[test]
fn scanning_a_module_for_subclasses_protects_only_its_matching_classes() {
    let f = fx(&[
        ("commands.py", "class Command: pass\nclass edit(Command): pass\nclass rename(edit): pass\nclass Spare: pass\ndef old(): pass\n"),
        ("other.py", "from commands import Command\nclass erase(Command): pass\n"),
        ("app.py", "import commands as cmd, other\nBase = cmd.Command\n\
            def build():\n    out = {}\n    for v in vars(cmd).values():\n        if isinstance(v, type) and issubclass(v, Base):\n            out[v.__name__] = v\n    return out\n\
            if __name__ == '__main__': print(build(), vars(other).values())\n"),
    ]);
    let (dc, _) = f.app();
    for name in ["commands:edit", "commands:rename"] {
        assert!(dc.level(f.node(name)) >= level::DYNAMIC, "{name}");
    }
    for name in ["commands:Spare", "commands:old", "other:erase"] {
        assert_eq!(dc.level(f.node(name)), level::DEAD, "{name}");
    }
}

#[test]
fn a_decorator_can_read_the_previous_binding_by_name_from_the_callers_frame() {
    let f = fx(&[
        ("tools.py", "import inspect\ndef dispatch(*types):\n    def install(func):\n        key = func.__name__\n        return inspect.currentframe().f_back.f_locals.get(key)\n    return install\n\
            def ordinary(func): return func\n"),
        ("impl.py", "def callback(): pass\ndef stale(): pass\ndef replaced(): pass\n"),
        ("app.py", "from tools import dispatch as install, ordinary\nfrom impl import callback, stale, replaced\n\
            @install(int)\ndef callback(self): pass\n@ordinary\ndef replaced(): pass\n"),
    ]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:stale", "app:replaced"]);
    // Reading the decorator's own locals or a fixed key does not consume
    // the import that its caller rebinds.
    for access in ["inspect.currentframe().f_locals.get(func.__name__)", "inspect.currentframe().f_back.f_locals.get('other')"] {
        let tools = format!("import inspect\ndef install(func): return {access}\n");
        let f = fx(&[
            ("tools.py", &tools), ("impl.py", "def callback(): pass\n"),
            ("app.py", "from tools import install\nfrom impl import callback\n@install\ndef callback(): pass\n"),
        ]);
        let (_, rows) = collect(&f, &app_opts());
        assert!(rows.iter().any(|r| r.rule == "PM405" && r.qid == "app:callback"), "{access} {rows:?}");
    }
}

#[test]
fn unrelated_reflection_does_not_protect_unreachable_functions() {
    for expr in ["obj.__dict__", "getattr(obj, key)", "obj.__getattr__(key)", "vars(obj)", "locals()", "vars()"] {
        let f = fx(&[("app.py", &format!("def unused(): pass\ndef show(obj, key): print({expr})\nshow(None, '')\n"))]);
        assert_eq!(f.app().0.level(f.node("app:unused")), level::DEAD, "{expr}");
    }
}

#[test]
fn saved_attribute_keys_inside_a_guard_keep_their_receiver() {
    for expr in [
        "suffix = '_signature'; getattr(h, op + suffix)()",
        "name = op + '_signature'; getattr(h, name)()",
        "name = f'{op}_signature'; getattr(h, name)()",
        "name = '%s_signature' % op; getattr(h, name)()",
        "name = 'add_%s' % op; getattr(h, name)()",
        "fmt = 'add_%s'; key = fmt % op; fmt = 'unused_%s'; getattr(h, key)()",
        "fmt = ('add_%s'); key = ((fmt) % (x % 2)); fmt = 'unused_%s'; getattr(h, key)()",
        "owner = other; owner = h; key = 'add_%s' % op; getattr(owner, key)()",
        "name = 'add_' + op; getattr(h, name)()",
        "getattr(h, 'add_signature')()",
    ] {
        let src = format!("import handlers as h, other\nif __name__ == '__main__':\n    op = 'add'\n    {expr}\n");
        let body = "def add_signature(): pass\ndef unused(): pass\n";
        let f = fx(&[("app.py", &src), ("handlers.py", body), ("other.py", body)]);
        let (dc, _) = f.app();
        assert!(dc.level(f.node("handlers:add_signature")) >= level::DYNAMIC, "{expr}");
        assert_eq!(dc.level(f.node("handlers:unused")), 0, "{expr}");
        assert_eq!(dc.level(f.node("other:add_signature")), 0, "{expr}");
    }
    let f = fx(&[
        ("app.py", "import api as h\nif __name__ == '__main__': getattr(h, 'callback')()\n"),
        ("api.py", "from impl import callback\n"),
        ("impl.py", "def callback(): pass\n"),
    ]);
    let (dc, rows) = collect(&f, &app_opts());
    assert!(find(&rows, "api:callback").is_none());
    assert_eq!(dc.level(f.node("impl:callback")), level::LINKED);
}

#[test]
fn class_creation_can_be_the_subject_of_an_exception_test() {
    let f = fx(&[("test_model.py", "import pytest\nclass TestModel:\n    def test_schema(self):\n        with self.assertRaisesRegex(ValueError, 'bad'):\n            class Broken: pass\n        with pytest.raises(TypeError):\n            class Invalid: pass\n        class Leftover: pass\n")]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("test_model:TestModel.test_schema.Broken")), level::LIVE);
    assert_eq!(dc.level(f.node("test_model:TestModel.test_schema.Invalid")), level::LIVE);
    assert_eq!(dc.level(f.node("test_model:TestModel.test_schema.Leftover")), level::DEAD);
}

#[test]
fn dynamic_dispatch_sees_sibling_mixins_but_not_unrelated_classes() {
    let f = fx(&[
        ("app.py", "class Dispatcher:\n    def call(self, name): return getattr(self, 'op_' + name)()\n\
            class Mixin:\n    def op_run(self): pass\n\
            class Worker(Dispatcher, Mixin): pass\n\
            class Other:\n    def op_run(self): pass\n    def _retired(self): pass\n\
            if __name__ == '__main__': Worker().call('run'); Other()\n"),
        ("test_app.py", "from app import Other\ndef test_other(key):\n    obj = Other()\n    getattr(obj, key)()\n"),
    ]);
    let (dc, _) = f.app();
    assert_eq!(dc.level(f.node("app:Mixin.op_run")), level::DYNAMIC);
    assert_eq!(dc.level(f.node("app:Other.op_run")), level::DEAD);
    assert_eq!(dc.level(f.node("app:Other._retired")), level::DEAD);
}

#[test]
fn quoted_types_use_imports() {
    let f = fx(&[
        ("a.py", "class CursorResult:\n    pass\n\nclass Opt:\n    pass\n\nclass Unused:\n    pass\n"),
        (
            "main.py",
            "from typing import TYPE_CHECKING, cast\n\
             if TYPE_CHECKING:\n    from a import CursorResult, Opt\n    from a import Unused\n\n\
             def f(x) -> 'Opt | None':\n    return cast('CursorResult[int]', x)\n\n\
             if __name__ == '__main__':\n    f(1)\n",
        ),
    ]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<&Row> = rows.iter().filter(|r| r.rule == "PM405").collect();
    assert_eq!(imports.len(), 1, "{rows:?}");
    assert_eq!(imports[0].qid, "main:Unused");
    assert_eq!(imports[0].conf, 50);
    assert_eq!(imports[0].reasons, reason::TYPE_CHECKING_IMPORT | reason::NO_REFERENCES);
}

#[test]
fn annotations_survive_a_dead_constructor_call() {
    let f = fx(&[("app.py", "from typing import TypedDict, Unpack, cast\n\
        class Record: pass\nclass Options(TypedDict): pass\nclass Result: pass\n\
        def obsolete(): Record(); Options(); Result()\n\
        def process(rows: 'list[Record]', **kw: 'Unpack[Options]'):\n    return cast('Result', rows[0])\n\
        if __name__ == '__main__': process([None])\n")]);
    let (dc, _) = f.app();
    for name in ["app:Record", "app:Options", "app:Result"] {
        assert_eq!(dc.level(f.node(name)), level::LINKED, "{name}");
    }
    assert_eq!(dc.level(f.node("app:obsolete")), 0);
    let f = fx(&[
        ("types.py", "class Record: pass\n"),
        ("app.py", "import types as t\ndef old(): return t.Record()\nitems: 'list[t.Record]' = []\n"),
    ]);
    assert_eq!(f.app().0.level(f.node("types:Record")), level::LINKED);
}

#[test]
fn computed_exports_distinguish_public_names_from_unexported_imports() {
    for value in ["[s for s in dir() if not s.startswith('_')]", "[name for name in globals() if not name.startswith(\"_\")]"] {
        let src = format!("from math import sqrt, pi as _tau\n__all__ = {value}\nfrom math import sin\n");
        let f = fx(&[("app.py", &src)]);
        let (_, rows) = collect(&f, &app_opts());
        assert!(find(&rows, "app:sqrt").is_none(), "{rows:?}");
        assert!(find(&rows, "app:_tau").is_some());
        assert!(find(&rows, "app:sin").is_some());
    }
    for (value, expected) in [("[]", 100), ("make_exports()", 70)] {
        let f = fx(&[("app.py", &format!("from math import sqrt\n__all__ = {value}\n"))]);
        let (_, rows) = collect(&f, &app_opts());
        assert_eq!(find(&rows, "app:sqrt").map(|r| r.conf), Some(expected));
    }
}

#[test]
fn inert_literals_do_not_count_as_reads() {
    let f = fx(&[("app.py", "import math, os, sys\ndef old(): pass\n\
        def run():\n    ('old')\n    print('math', 'old')\n    print(getattr(obj, 'os'))\n    register('sys')\n\
        if __name__ == '__main__': run()\n")]);
    let (dc, rows) = collect(&f, &app_opts());
    assert_eq!(dc.level(f.node("app:old")), level::DEAD);
    assert!(find(&rows, "app:math").is_some());
    assert!(find(&rows, "app:os").is_none());
    assert!(find(&rows, "app:sys").is_none());
}

#[test]
fn shadowed_bindings_do_not_count_as_reads() {
    let f = fx(&[
        ("app.py", "import math as m, os, sys\nfrom typing import Any\n\
            def external(): pass\ndef callback(): pass\n\
            def f(m, callback): return (m, callback(1))\n\
            def g(sys=sys): return sys\n\
            def h(arg: 'list[Any]'): return arg\n\
            os = 1\nif __name__ == '__main__': print(os, f(1, abs), g(), h([]))\n"),
        ("other.py", "external = 1\nprint(external)\n"),
    ]);
    let (dc, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:m", "app:os"]);
    assert_eq!(dc.level(f.node("app:callback")), level::DEAD);
    assert_eq!(dc.level(f.node("app:external")), level::DEAD);
}

#[test]
fn public_native_wrapper_imports_can_be_part_of_the_library_api() {
    let f = fx(&[
        ("ssl.py", "from _ssl import HAS_ALPN, _hidden, replaced\nfrom math import sqrt\nreplaced = None\n"),
        ("uuid.py", "__all__ = []\nfrom _uuid import generate_time_safe\n"),
        ("consumer.py", "from _ssl import HAS_SSLv3\n"),
    ]);
    let (_, library) = collect(&f, &DeadCodeOptions { mode: Mode::Library, ..DeadCodeOptions::default() });
    let (_, app) = collect(&f, &app_opts());
    assert_eq!(find(&library, "ssl:HAS_ALPN").unwrap().conf, 70);
    assert_eq!(find(&app, "ssl:HAS_ALPN").unwrap().conf, 100);
    for name in ["ssl:_hidden", "ssl:replaced", "ssl:sqrt", "uuid:generate_time_safe", "consumer:HAS_SSLv3"] {
        assert_eq!(find(&library, name).unwrap().conf, 100, "{name}");
    }
}

#[test]
fn imports_used_as_attributes_or_reexported_stay_live() {
    let f = fx(&[
        ("_internal.py", "__all__ = ['public']\ndef public(): pass\ndef leftover(): pass\n"),
        ("pkg/__init__.py", "from .api import feature\n__all__ = ['feature']\n"),
        ("pkg/api.py", "from .impl import run as feature\nfrom .impl import _callback\n"),
        ("pkg/impl.py", "def run(): pass\ndef _callback(): pass\n"),
        ("app.py", "import pkg.api\nfrom math import sin\n\
            class Sample:\n    from math import sqrt as root, cos\n    def check(self): return self.root(4)\n\
            def use(x): return x.sin(1) + pkg.api._callback()\n"),
    ]);
    let (dc, rows) = collect(&f, &DeadCodeOptions { mode: Mode::Library, ..DeadCodeOptions::default() });
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:sin", "app:cos"]);
    assert_eq!(dc.level(f.node("_internal:public")), level::EXPORTED);
    assert_eq!(dc.level(f.node("_internal:leftover")), level::LIBRARY_PUBLIC);
    assert_eq!(dc.level(f.node("pkg.impl:run")), level::LIVE);
}

#[test]
fn lambda_parameters_shadow_only_inside_the_body() {
    let f = fx(&[("app.py", "from math import sqrt, sin, cos\ndef callback(): pass\n\
        first = lambda sqrt: sqrt(1)\nsecond = lambda sin=sin: sin(1)\nthird = lambda callback: callback()\n\
        nested = lambda cos=lambda x: x: cos(1)\n")]);
    let (dc, rows) = collect(&f, &app_opts());
    assert!(find(&rows, "app:sqrt").is_some());
    assert!(find(&rows, "app:sin").is_none());
    assert!(find(&rows, "app:cos").is_some());
    assert_eq!(dc.level(f.node("app:callback")), level::DEAD);
}

#[test]
fn loop_bindings_do_not_hide_reads_of_the_iterable_or_after_the_loop() {
    let f = fx(&[("app.py", "import a, b, c, d, e, f, g\n\
        for a in range(5): print(a)\n\
        items = [b for b in range(5)]\n\
        keys = {c.name for c in objects if c.visible}\n\
        for d in d.values(): print(d)\n\
        values = [e for e in e.values()]\n\
        for f in items: print(f)\nprint(f)\n\
        nested = [x for x in g.values() for g in items]\n\
        for h in items:\n    import helper as h\n    h.run()\n")]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:a", "app:b", "app:c"]);
}

#[test]
fn returning_a_label_does_not_use_an_import_with_the_same_spelling() {
    let f = fx(&[("app.py", "import math, os, sys, json, time, pathlib\n\
        def label(): return 'math'\ndef label2(): return ('os')\n\
        def get(): return globals()['sys']\n\
        def run(value: 'json.JSONDecoder'): pass\n__all__ = ['time']\n\
        def real(): return pathlib.Path('pathlib')\n")]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:math", "app:os"]);
}

#[test]
fn literal_python_keeps_real_names_without_treating_prose_as_code() {
    let f = fx(&[("app.py", "import math, json, os\nprint(eval('math.sqrt(9)'))\nexec('json.dumps(1)')\nprint('os.getcwd()')\n")]);
    let (_, rows) = collect(&f, &app_opts());
    let imports: Vec<_> = rows.iter().filter(|r| r.rule == "PM405").map(|r| r.qid.as_str()).collect();
    assert_eq!(imports, ["app:os"]);
}

const EXT: &[(&str, &str)] = &[(
    "ext/__init__.py",
    "class TypeDecorator:\n    def process_bind_param(self, v, d):\n        return v\n    def other(self):\n        pass\n\n\
     class Printer:\n    def _paper_size(self):\n        return 0\n    def run(self):\n        return self._paper_size()\n",
)];

const APP_EXT: &[(&str, &str)] = &[(
    "app.py",
    "from ext import TypeDecorator, Printer\n\n\
     class JSONType(TypeDecorator):\n    def process_bind_param(self, v, d):\n        return v\n    def helper(self):\n        pass\n\n\
     class _CanvasTheme:\n    def _paper_size(self):\n        return 1\n    def unused_mixin(self):\n        pass\n\n\
     class PosterPrinter(_CanvasTheme, Printer):\n    pass\n\n\
     def main():\n    JSONType()\n    PosterPrinter()\n\n\
     if __name__ == '__main__':\n    main()\n",
)];

#[test]
fn overrides_of_external_methods_are_framework_hooks() {
    // Base loaded (`--deps`): overrides of its methods are live with their class.
    let f = fx_mixed(APP_EXT, EXT);
    let (dc, rows) = collect(&f, &app_opts());
    let v = f.node("app:JSONType.process_bind_param");
    assert_eq!((dc.level(v), dc.why(v)), (level::LIVE, Why::ExternalOverride));
    // A mixin before the external base in a subclass's MRO overrides it too.
    let v = f.node("app:_CanvasTheme._paper_size");
    assert_eq!((dc.level(v), dc.why(v)), (level::LIVE, Why::ExternalOverride));
    assert_eq!(find(&rows, "app:JSONType.helper").map(|r| r.conf), Some(100));
    assert_eq!(find(&rows, "app:_CanvasTheme.unused_mixin").map(|r| r.conf), Some(100));

    // Base not loaded: methods of the incomplete class may override something (50).
    let f = fx(APP_EXT);
    let (dc, rows) = collect(&f, &app_opts());
    let v = f.node("app:JSONType.process_bind_param");
    assert_eq!((dc.level(v), dc.why(v)), (level::EXTERNAL_BASE, Why::ExternalBase));
    let r = find(&rows, "app:JSONType.process_bind_param").expect("reported at 50");
    assert_eq!((r.conf, r.reasons, r.phrase), (50, reason::EXTERNAL_BASE, Some(dc_rules::USE_EXTERNAL_BASE)));
    // A base-less mixin of a class with an unloaded base may override it too.
    let v = f.node("app:_CanvasTheme._paper_size");
    assert_eq!((dc.level(v), dc.why(v)), (level::EXTERNAL_BASE, Why::ExternalBase));
}

#[test]
fn migration_layouts_only_register_revision_hooks() {
    let dir = temp_dir("alembic");
    write_files(&dir, &[
        ("db/env.py", ""),
        ("db/versions/__init__.py", "def upgrade(): pass\n"),
        ("db/versions/add.py", "def upgrade(): apply_change()\ndef downgrade(): pass\ndef apply_change(): pass\ndef stale(): pass\n"),
        ("db/other.py", "def upgrade(): pass\n"),
        ("archive/versions/old.py", "def downgrade(): pass\n"),
        ("alembic.ini", "[alembic]\nscript_location = %(here)s/custom\n"),
        ("custom/versions/initial.py", "def upgrade(): pass\n"),
    ]);
    let mut projects = crate::walk::PathList::default();
    projects.push(dir.join("alembic.ini").as_os_str().as_bytes()).unwrap();
    let (units, diagnostics) = ProjectUnits::discover(&dir, None, &projects);
    assert!(diagnostics.is_empty());
    let f = load_dir(&dir);
    fs::remove_dir_all(&dir).unwrap();
    let (dc, rows) = collect(&f, &DeadCodeOptions { units: Some(&units), ..app_opts() });
    for q in ["db.versions.add:upgrade", "db.versions.add:downgrade", "db.versions.add:apply_change", "custom.versions.initial:upgrade"] {
        assert_eq!(dc.level(f.node(q)), level::LIVE, "{q}");
    }
    for q in ["db.versions.add:stale", "db.versions:upgrade", "db.other:upgrade", "archive.versions.old:downgrade"] {
        assert_eq!(find(&rows, q).map(|r| r.conf), Some(100), "{q}: {rows:?}");
    }
}

#[test]
fn notebook_roots_require_registered_cells_or_executed_cell_scripts() {
    let f = fx(&[
        ("pkg/__init__.py", ""),
        ("pkg/work.py", "# %%\ndef run(): pass\n# %%\nrun()\ndef stale(): pass\n"),
        ("pkg/text.py", "s = '''\n# %%\n# %%\n'''\nprint(s)\n"),
        ("pkg/notes.py", "# %%\n# %%\ndef helper(): print('later')\n"),
        ("notebook.py", "import marimo as mo\nNotebook = mo.App\napp = Notebook()\n@app.cell\ndef _(): draw()\n@app.cell()\ndef _(): pass\ndef draw(): pass\napp = Other()\n@app.cell\ndef _(): pass\n"),
    ]);
    let (dc, rows) = collect(&f, &app_opts());
    assert_ne!(dc.roots().kind(f.node("pkg.work")) & root_kind::MAIN, 0);
    assert_eq!(find(&rows, "pkg.work:stale").map(|r| r.conf), Some(100));
    for q in ["pkg.text", "pkg.notes"] {
        assert_eq!(dc.roots().kind(f.node(q)) & root_kind::MAIN, 0, "{q}");
    }
    for q in ["notebook:_", "notebook:_#2", "notebook:draw"] {
        assert_eq!(dc.level(f.node(q)), level::LIVE, "{q}");
    }
    assert_eq!(dc.why(f.node("notebook:_#3")), Why::Decorated);
}

#[test]
fn framework_members_follow_their_class_with_or_without_loaded_bases() {
    let first = &[("adapter.py", "from http.server import BaseHTTPRequestHandler as HTTP\n"), ("app.py", r#"
from adapter import HTTP
from http.server import HTTPServer
import pydantic as pd
from extension import Plugin, registry

class Handler(HTTP):
    def do_GET(self): serve()
    def log_message(self, *args): pass
    def do_cleanup(self): pass
class Local(Handler):
    def do_POST(self): serve()
class Other:
    def do_GET(self): pass
    def model_post_init(self, ctx): pass
def serve(): pass

class User(pd.BaseModel):
    def model_post_init(self, ctx): pass
    def unused(self): pass
    @registry.register
    def component(self): pass
class Admin(User):
    def stale(self): pass
class Extended(pd.BaseModel, Plugin):
    def plugin_hook(self): pass
@registry.register_component
class Job(pd.BaseModel):
    def obsolete(self): pass

if __name__ == '__main__':
    HTTPServer(('', 8000), Local)
    Other()
    Admin()
    Extended()
"#)];
    let third = &[
        ("http/__init__.py", ""),
        ("http/server.py", "class BaseHTTPRequestHandler: pass\nclass HTTPServer: pass\n"),
        ("pydantic/__init__.py", "class BaseModel: pass\n"),
    ];
    for f in [fx(first), fx_mixed(first, third)] {
        let (dc, rows) = collect(&f, &app_opts());
        for name in ["Handler.do_GET", "Handler.log_message", "Local.do_POST", "serve", "User.model_post_init"] {
            assert!(dc.level(f.node(&format!("app:{name}"))) >= level::LINKED, "{name}: {rows:?}");
        }
        for name in ["Handler.do_cleanup", "Other.do_GET", "Other.model_post_init", "User.unused", "Admin.stale", "Job.obsolete"] {
            assert_eq!(find(&rows, &format!("app:{name}")).map(|r| r.conf), Some(100), "{name}: {rows:?}");
        }
        assert_eq!(dc.why(f.node("app:User.component")), Why::Decorated);
        assert_eq!(dc.why(f.node("app:Job")), Why::Decorated);
        assert_eq!(dc.why(f.node("app:Extended.plugin_hook")), Why::ExternalBase);
    }
}

#[test]
fn inferred_presets_require_the_unit_dependency_and_the_framework_receiver() {
    let dir = temp_dir("presets");
    write_files(&dir, &[
        ("api/pyproject.toml", "[project]\ndependencies=['FastAPI[all]>=0.1', 'pydantic']\n[project.optional-dependencies]\ncli=['click']\n"),
        ("api/endpoints.py", "from fastapi import APIRouter\nrouter = APIRouter()\n"),
        ("api/routes.py", r#"
from fastapi import FastAPI as Make
from api.endpoints import router
from pydantic import BaseModel, field_validator as check
from click import command as expose
from unrelated import Other
app = Make()
fake = Other()
@app.get('/')
def index(): pass
@router.post('/')
def submit(): pass
@fake.get('/')
def lookalike(): pass
@expose()
def cli(): pass
class Live(BaseModel):
    @check('x')
    def validate_x(cls, x): return x
class Dead(BaseModel):
    @check('y')
    def validate_y(cls, y): return y
def nested(app):
    @app.get('/')
    def shadowed(): pass
Live()
nested(fake)
"#),
        ("api/test_views.py", "from fastapi import FastAPI\napp = FastAPI()\n@app.get('/')\ndef route(): pass\n"),
        ("other.py", "from fastapi import FastAPI\napp = FastAPI()\n@app.get('/')\ndef other(): pass\n"),
    ]);
    let mut projects = crate::walk::PathList::default();
    projects.push(dir.join("api/pyproject.toml").as_os_str().as_bytes()).unwrap();
    let (units, diagnostics) = ProjectUnits::discover(&dir, None, &projects);
    assert!(diagnostics.is_empty());
    let f = load_dir(&dir);
    fs::remove_dir_all(&dir).unwrap();
    let opts = DeadCodeOptions { units: Some(&units), ..app_opts() };
    let (dc, _) = collect(&f, &opts);
    for q in ["api.routes:index", "api.routes:submit", "api.routes:cli", "api.routes:Live.validate_x", "api.test_views:route"] {
        assert_eq!(dc.level(f.node(q)), level::LIVE, "{q}");
    }
    for q in ["api.routes:lookalike", "api.routes:nested.shadowed", "other:other"] {
        assert_eq!(dc.why(f.node(q)), Why::Decorated, "{q}");
    }
    assert_eq!(dc.level(f.node("api.routes:Dead.validate_y")), 0);
    let (prod, _) = collect(&f, &DeadCodeOptions { production_only: true, ..opts });
    assert_eq!(prod.roots().kind(f.node("api.test_views:route")), 0);
    let (manual, _) = collect(&f, &DeadCodeOptions { auto_presets: false, ..opts });
    assert_eq!(manual.why(f.node("api.routes:index")), Why::Decorated);
}

#[test]
fn pydantic_preset_keeps_validators_of_used_models_only() {
    let f = fx(&[(
        "models.py",
        "from pydantic import BaseModel, field_validator, model_validator\n\n\
         class Live(BaseModel):\n    x: int\n    @field_validator('x')\n    def check(cls, v):\n        return v\n    \
         @model_validator(mode='after')\n    def whole(self):\n        return self\n    def model_post_init(self, ctx):\n        pass\n\n\
         class SparePalette(BaseModel):\n    y: int\n    @field_validator('y')\n    def check_y(cls, v):\n        return v\n\n\
         def main():\n    return Live(x=1)\n\n\
         if __name__ == '__main__':\n    main()\n",
    )]);
    let mut cfg = Config::new(Path::new("/"));
    cfg.presets.push(Preset::Pydantic);
    let m = cfg.entrypoint_matcher();
    let opts = DeadCodeOptions { mode: Mode::Application, ..DeadCodeOptions::from_config(&cfg, &m, None, &[]) };
    let (dc, rows) = collect(&f, &opts);
    for q in ["models:Live.check", "models:Live.whole", "models:Live.model_post_init"] {
        assert_eq!((dc.level(f.node(q)), dc.why(f.node(q))), (level::LIVE, Why::Member), "{q}");
    }
    // The unused model is reported; its validator goes with it.
    let r = find(&rows, "models:SparePalette").expect("dead model reported");
    assert_eq!((r.rule.as_str(), r.conf), ("PM402", 100));
    assert!(find(&rows, "models:SparePalette.check_y").is_none(), "{rows:?}");
    assert_eq!(dc.level(f.node("models:SparePalette.check_y")), 0);
}

#[test]
fn config_files_reference_defs_and_modules() {
    let files: &[(&str, &str)] = &[
        ("pkg/__init__.py", ""),
        ("pkg/tools.py", "def search():\n    pass\n\ndef other():\n    pass\n"),
        ("pkg/app.py", "def create_app():\n    pass\n"),
        ("pkg/x.py", "import pkg.tools, pkg.app\n\ndef lonely_name():\n    pass\n"),
        ("main.py", "import pkg.x\n\nif __name__ == '__main__':\n    pass\n"),
    ];
    let f = fx(files);
    let mut ev = ConfigEvidence::new();
    let mut buf = Vec::new();
    for text in [
        "servers:\n  - module_name: pkg.tools\n    attr_maps:\n      - source_name: search\n",
        "[server]\nfactory = \"pkg.app:create_app\"\n",
        "{\"handler\": \"lonely_name\", \"url\": \"https://example.com/pkg/x\"}\n",
    ] {
        buf.clear();
        config_tokens(text.as_bytes(), &mut buf);
        ev.push_file(&buf);
    }
    let opts = DeadCodeOptions { config: Some(&ev), ..app_opts() };
    let (dc, rows) = collect(&f, &opts);
    let lv = |q: &str| (dc.level(f.node(q)), dc.why(f.node(q)));
    assert_eq!(lv("pkg.app:create_app"), (level::REFERENCED, Why::ConfigRef));
    assert_eq!(lv("pkg.tools:search"), (level::LINKED, Why::ConfigLinked));
    assert_eq!(lv("pkg.x:lonely_name"), (level::EVIDENCE, Why::ConfigName));
    let r = find(&rows, "pkg.x:lonely_name").expect("reported at 50");
    assert_eq!((r.conf, r.reasons, r.phrase), (50, reason::CONFIG_REFERENCE, Some(dc_rules::USE_CONFIG_NAME)));
    let r = find(&rows, "pkg.tools:search").expect("reported at 10");
    assert_eq!((r.conf, r.reasons, r.phrase), (10, reason::CONFIG_REFERENCE, Some(dc_rules::USE_CONFIG_LINKED)));
    assert_eq!(find(&rows, "pkg.tools:other").map(|r| r.conf), Some(100));

    // Off (no config evidence): the same defs look unused.
    let (dc, rows) = collect(&f, &app_opts());
    assert_eq!(dc.level(f.node("pkg.app:create_app")), 0);
    assert_eq!(find(&rows, "pkg.tools:search").map(|r| r.conf), Some(100));
    // Without the name fallback config evidence is not used either.
    let opts = DeadCodeOptions { config: Some(&ev), name_fallback: false, ..app_opts() };
    let (dc, _) = collect(&f, &opts);
    assert_eq!(dc.level(f.node("pkg.app:create_app")), 0);
}

#[test]
fn auto_mode_ignores_helper_guards_and_records_why() {
    let guard = "def run():\n    pass\n\nif __name__ == '__main__':\n    run()\n";
    let test_guard = "def test_api(): pass\nif __name__ == '__main__': pass\n";
    let base: Vec<(&str, &str)> = vec![
        ("pkg/__init__.py", ""),
        ("pkg/core.py", "def api():\n    pass\n"),
        ("pkg/util/_doctools.py", guard),
        ("pkg/tests/io/generate_legacy.py", guard),
        ("pkg/test_thing.py", test_guard),
        ("pkg/thing_test.py", test_guard),
        ("pkg/testing/io/runner.py", test_guard),
        ("test_apps/runner.py", guard),
        ("conftest/runner.py", guard),
        ("pkg/conftest.py", guard),
        ("pkg/scripts/bump.py", guard),
        ("pkg/benchmarks/bench.py", guard),
    ];
    let dir = temp_dir("auto");
    write_files(&dir, &base);
    let f = load_dir(&dir);
    let units = crate::roots::ProjectUnits::single(&dir, None);
    let modes = crate::reach::FileModes::resolve(&f.ix, Mode::Auto, &units, true);
    assert!(modes.unit_is_library(0));
    assert_eq!(modes.reason(0), ModeReason::NoEntryPoints);
    assert_eq!(modes.ignored_guards(0).0, 10);
    let mut line = String::new();
    modes.describe(&f.ix, &units, &dir, 0, &mut line);
    assert!(line.starts_with("library (no [project.scripts] and no plausible __main__ guard; ignored 10 __main__ guards"), "{line}");
    // Without units (module paths): the same decision.
    let single = crate::reach::FileModes::auto_single(&f.ix, false);
    assert!(single.unit_is_library(0));
    assert_eq!(single.ignored_guards(0).0, 10);
    // Guards stay roots: code under them runs.
    let (dc, _) = f.run_with(&DeadCodeOptions { mode: Mode::Auto, ..DeadCodeOptions::default() });
    assert_eq!(dc.level(f.node("pkg.util._doctools:run")), level::LIVE);
    assert_eq!(dc.level(f.node("pkg.core:api")), level::LIVE);
    for module in ["pkg.test_thing", "pkg.thing_test", "pkg.testing.io.runner"] {
        assert_ne!(dc.roots().kind(f.node(module)) & root_kind::MAIN, 0);
        assert_ne!(dc.roots().kind(f.node(&format!("{module}:test_api"))) & root_kind::TEST, 0);
    }

    // A real entry point (a public module's guard, or a package `__main__`) decides.
    write_files(&dir, &[("pkg/cli.py", "import sys\n\nif __name__ == '__main__':\n    sys.exit(0)\n")]);
    let f = load_dir(&dir);
    let modes = crate::reach::FileModes::resolve(&f.ix, Mode::Auto, &units, true);
    assert!(!modes.unit_is_library(0));
    let ModeReason::MainGuard(file, line_no) = modes.reason(0) else { panic!("{:?}", modes.reason(0)) };
    assert!(f.ix.file_path(file).ends_with("pkg/cli.py"));
    assert_eq!(line_no, 3);
    let mut line = String::new();
    modes.describe(&f.ix, &units, &dir, 0, &mut line);
    assert!(line.starts_with("application (__main__ guard at pkg/cli.py:3; ignored 10"), "{line}");
    fs::remove_file(dir.join("pkg/cli.py")).expect("rm");
    write_files(&dir, &[("pkg/__main__.py", "print('hi')\n")]);
    let f = load_dir(&dir);
    let modes = crate::reach::FileModes::resolve(&f.ix, Mode::Auto, &units, true);
    assert!(matches!(modes.reason(0), ModeReason::MainModule(_)), "{:?}", modes.reason(0));
    // A forced mode says so.
    let modes = crate::reach::FileModes::resolve(&f.ix, Mode::Library, &units, true);
    assert_eq!(modes.reason(0), ModeReason::Forced);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn explicit_imports_can_use_public_names_omitted_from_all() {
    let f = fx(&[("api.py", "__all__ = ['listed']\ndef listed(): pass\ndef documented():\n    '''Public API.'''\n    pass\ndef _old(): pass\n")]);
    let (dc, _) = collect(&f, &DeadCodeOptions { mode: Mode::Library, ..DeadCodeOptions::default() });
    assert_eq!(dc.level(f.node("api:listed")), level::LIVE);
    assert_eq!(dc.confidence(f.node("api:documented")), 70);
    assert_eq!(dc.confidence(f.node("api:_old")), 100);
    let (dc, _) = collect(&f, &app_opts());
    assert_eq!(dc.confidence(f.node("api:documented")), 100);
}

#[test]
fn reasons_and_wording_match_the_evidence() {
    let f = fx(&[
        (
            "main.py",
            "import lib\n\n\
             def dead():\n    chained()\n\ndef chained():\n    pass\n\n\
             def repeat(n):\n    return repeat(n-1) if n else 0\n\n\
             def run(x=None):\n    x.frobnicate()\n    lib.elsewhere_marker\n\n\
             if __name__ == '__main__':\n    run()\n",
        ),
        (
            "lib.py",
            "class Store:\n    def frobnicate(self):\n        deep()\n\ndef deep():\n    pass\n\n\
             def named():\n    inner()\n\ndef inner():\n    pass\n\nStore\n",
        ),
        ("other.py", "print(obj.named)\n"),
    ]);
    let (_, rows) = collect(&f, &app_opts());
    let get = |q: &str| find(&rows, q).unwrap_or_else(|| panic!("{q} not reported: {rows:?}")).clone();
    // A recursive call is a real site, even without a path from a root.
    let r = get("main:repeat");
    assert_eq!((r.conf, r.reasons), (100, reason::ONLY_USED_BY_UNUSED_CODE));
    assert_ne!(r.phrase, Some(dc_rules::USE_NEVER));
    let r = get("main:dead");
    assert_eq!((r.conf, r.phrase, r.reasons), (100, Some(dc_rules::USE_NEVER), reason::NO_REFERENCES));
    // Called only by dead code.
    let r = get("main:chained");
    assert_eq!((r.conf, r.phrase, r.reasons), (100, Some(dc_rules::USE_ONLY_UNUSED), reason::ONLY_USED_BY_UNUSED_CODE));
    // Reached only through a possible call.
    let r = get("lib:Store.frobnicate");
    assert_eq!((r.conf, r.phrase, r.reasons), (50, Some(dc_rules::USE_POSSIBLE), reason::POSSIBLE_CALL_ONLY));
    // Its callee inherits the level: "only used by code that may be unused".
    let r = get("lib:deep");
    assert_eq!(r.conf, 50);
    assert_eq!(r.phrase, Some(dc_rules::USE_MAYBE_UNUSED));
    assert_eq!(r.reasons, reason::POSSIBLE_CALL_ONLY | reason::ONLY_USED_BY_UNUSED_CODE);
    // The name occurs in another (unrelated) file.
    let r = get("lib:named");
    assert_eq!((r.conf, r.phrase, r.reasons), (50, Some(dc_rules::USE_NAME_ELSEWHERE), reason::NAME_ELSEWHERE));
    // The message must agree with the reason.
    for r in &rows {
        assert_ne!(r.reasons, 0, "{r:?}");
        if r.phrase == Some(dc_rules::USE_NEVER) {
            assert_eq!(r.reasons & reason::NO_REFERENCES, reason::NO_REFERENCES, "{r:?}");
        }
    }
}
