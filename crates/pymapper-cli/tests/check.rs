//! End-to-end tests of `pymapper check`: the real binary on small generated projects.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

/// `args`, preceded by `--output-format concise` unless they choose a format: these tests
/// read concise lines, and the default format is `human`.
fn concise<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let chooses = args.iter().any(|a| *a == "--llm" || *a == "--format" || a.starts_with("--output-format") || a.starts_with("--format="));
    let mut v = if chooses { Vec::new() } else { vec!["--output-format", "concise"] };
    v.extend_from_slice(args);
    v
}

/// A throwaway project directory, removed on drop.
struct Project {
    dir: PathBuf,
}

impl Project {
    fn new(name: &str) -> Project {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pymapper-e2e-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create project dir");
        // Resolve symlinks (macOS /var -> /private/var) so displayed paths are predictable.
        let dir = dir.canonicalize().expect("canonicalize");
        Project { dir }
    }

    /// Writes `text` to `rel` (parents created).
    fn file(&self, rel: &str, text: &str) -> &Project {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("create parents");
        std::fs::write(&p, text).expect("write file");
        self
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    /// Runs `pymapper check <args>` in the project directory.
    fn check(&self, args: &[&str]) -> Run {
        self.check_in("", args)
    }

    /// Runs `pymapper check <args>` in the directory `rel` of the project.
    fn check_in(&self, rel: &str, args: &[&str]) -> Run {
        self.check_exact(rel, &concise(args))
    }

    /// As [`Project::check_in`], without choosing the concise format.
    fn check_exact(&self, rel: &str, args: &[&str]) -> Run {
        let out = Command::new(env!("CARGO_BIN_EXE_pymapper"))
            .args(["check", "--preview"])
            .args(args)
            .current_dir(self.dir.join(rel))
            .env_remove("VIRTUAL_ENV")
            .output()
            .expect("run pymapper");
        Run::from(out)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Result of one run.
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl From<Output> for Run {
    fn from(o: Output) -> Run {
        Run {
            code: o.status.code().expect("exited normally"),
            stdout: String::from_utf8(o.stdout).expect("utf-8 stdout"),
            stderr: String::from_utf8(o.stderr).expect("utf-8 stderr"),
        }
    }
}

impl Run {
    /// Finding lines (`path:line:col: CODE message`) of concise output.
    fn findings(&self) -> Vec<&str> {
        self.stdout.lines().filter(|l| l.contains(": PM")).collect()
    }

    /// Rule codes of the findings, in output order.
    fn codes(&self) -> Vec<&str> {
        self.findings()
            .iter()
            .map(|l| {
                let i = l.find(": PM").expect("code") + 2;
                &l[i..i + 5]
            })
            .collect()
    }

    #[track_caller]
    fn expect_code(&self, code: i32) -> &Run {
        assert_eq!(self.code, code, "exit code\nstdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }
}

/// A function with McCabe 12 and cognitive complexity well above 15.
const COMPLEX: &str = "\
def tangled(a, b, c):
    if a:
        if b:
            if c:
                return 1
            elif a > 1:
                return 2
        elif c:
            return 3
    for i in range(a):
        if i % 2:
            while b:
                b -= 1
    try:
        pass
    except ValueError:
        pass
    except KeyError:
        pass
    if a and b or c:
        return 4
    return 0
";

fn simple_project(name: &str) -> Project {
    let p = Project::new(name);
    p.file("pyproject.toml", "[project]\nname = \"app\"\n")
        .file("app/__init__.py", "")
        .file("app/main.py", "from app.util import helper\n\n\ndef run():\n    return helper()\n\n\nif __name__ == '__main__':\n    run()\n")
        .file("app/util.py", "def helper():\n    return 1\n");
    p
}

/// Adds `app/tangled.py` (complex) and makes `app.main` use it, so only complexity rules fire.
fn add_tangled(p: &Project, text: &str) {
    p.file("app/tangled.py", text).file(
        "app/main.py",
        "from app.tangled import tangled\nfrom app.util import helper\n\n\ndef run():\n    return helper() + tangled(1, 2, 3)\n\n\nif __name__ == '__main__':\n    run()\n",
    );
}

#[test]
fn cpython_callback_reaches_helpers_without_exempting_a_package() {
    let p = Project::new("stdlib-callback");
    p.file("sqlite3/__init__.py", "")
        .file("sqlite3/dump.py", "def _iterdump(connection): return _quote(connection)\ndef _quote(x): return x\ndef _old(): pass\n");
    let check = || p.check(&["--select", "PM401", "--confidence", "0", "--mode", "library"]).stdout;
    assert!(!check().contains("native-callback"));
    p.file("sqlite3/dbapi2.py", "from _sqlite3 import *\n");
    let out = check();
    assert_eq!(out.matches("native-callback").count(), 2, "{out}");
    let out = p.check(&["--select", "PM401", "--mode", "library"]).stdout;
    assert!(out.contains("_old") && !out.contains("_iterdump") && !out.contains("_quote"), "{out}");
    p.file("_sqlite3.py", "");
    assert!(!check().contains("native-callback"));
}

#[test]
fn native_callbacks_need_matching_modules_imports_and_signatures() {
    let p = Project::new("native-owners");
    let layout = "def get_layout(cls, input_fields, is_struct, base): return padding_spec()\ndef padding_spec(): pass\n";
    p.file("ctypes/__init__.py", "")
        .file("ctypes/_layout.py", &format!("from _ctypes import CField\n{layout}"))
        .file("other.py", layout)
        .file("copyreg.py", "def _reduce_ex(self, other): pass\n")
        .file("pickle.py", "import _pickle\n");
    let check = || p.check(&["--select", "PM401", "--mode", "application", "--confidence", "0"]).stdout;
    let out = check();
    assert_eq!(out.matches("native-callback").count(), 2, "{out}");
    assert!(out.lines().filter(|l| l.contains("native-callback")).all(|l| l.contains("ctypes._layout:")));
    for shadow in ["get_layout = None", "def get_layout(obj): pass", "from other import get_layout"] {
        p.file("ctypes/_layout.py", &format!("import _ctypes\n{layout}{shadow}\n"));
        assert!(!check().contains("native-callback"), "{shadow}");
    }
    p.file("ctypes/_layout.py", &format!("from typing import TYPE_CHECKING\nif TYPE_CHECKING: import _ctypes\n{layout}"));
    assert!(!check().contains("native-callback"));
}

#[test]
fn native_evidence_requires_an_owner_and_is_opt_in() {
    let p = Project::new("native-evidence");
    p.file("app.py", "if __name__=='__main__': pass\n")
        .file("left.py", "def hook(): pass\ndef idle(): pass\n")
        .file("right.py", "def hook(): pass\n")
        .file("bridge.c", "PyObject *m = PyImport_ImportModule(\"left\");\nPyObject *cb = PyObject_GetAttrString(m, \"hook\");\n")
        .file("sample.so", "left\0hook\0unrelated\0idle\0")
        .file("bridge.pyx", "from left import hook\n");
    assert_eq!(p.check(&["--select", "PM401"]).findings().len(), 3);
    for path in ["bridge.c", "sample.so", "bridge.pyx"] {
        let out = p.check(&["--select", "PM401", "--native-file", path]).stdout;
        assert!(!out.contains("left:hook") && out.contains("right:hook") && out.contains("left:idle"), "{path}: {out}");
    }
    p.check(&["--select", "PM401", "--native-file", "missing.c"]).expect_code(2);
    p.check(&["--select", "PM105", "--native-file", "missing.c"]).expect_code(0);
}

#[test]
fn plugin_scans_require_a_loader_using_the_loop_variable_and_stay_in_the_directory() {
    let p = Project::new("plugin-scan");
    p.file("pymapper.toml", "mode='application'\n")
        .file("app.py", "import os, importlib\nfor name in os.listdir('jobs/plugins'):\n    importlib.import_module('jobs.plugins.' + name)\nif __name__=='__main__': pass\n")
        .file("jobs/__init__.py", "")
        .file("jobs/plugins/__init__.py", "")
        .file("jobs/plugins/one.py", "")
        .file("jobs/plugins/sub/__init__.py", "")
        .file("jobs/plugins/sub/two.py", "")
        .file("jobs/plugins_extra/__init__.py", "")
        .file("jobs/plugins_extra/three.py", "");
    let check = || p.check(&["--select", "PM404"]).stdout;
    let out = check();
    assert!(!out.contains("one.py") && out.contains("two.py") && out.contains("three.py"), "{out}");
    p.file("app.py", "import pkgutil, importlib, jobs.plugins as p\nfor _, name, _ in pkgutil.walk_packages(p.__path__):\n    importlib.import_module(name)\n");
    let out = check();
    assert!(!out.contains("one.py") && !out.contains("two.py") && out.contains("three.py"), "{out}");
    p.file("app.py", "import os, importlib\nfor name in os.listdir('jobs/plugins'):\n    importlib.import_module('unrelated')\n");
    assert!(check().contains("one.py"));
    p.file("app.py", "import os\nfrom importlib import import_module as load\ndef load(x): pass\nfor name in os.listdir('jobs/plugins'): load(name)\n");
    assert!(check().contains("one.py"));
    p.file("app.py", "import os\nfiles = os.listdir('jobs/plugins')\nimport other as os\nfor f in files: __import__('jobs.plugins.' + f[:-3])\n");
    assert!(!check().contains("one.py"), "the listing was computed before the rebinding");
    for (listing, stem) in [
        ("os.listdir('jobs/plugins')", "f[:-3]"),
        ("glob.glob('jobs/plugins/*.py')", "Path(f).stem"),
        ("Path('jobs/plugins').glob('*.py')", "f.stem"),
        ("pkgutil.iter_modules(p.__path__)", "f.name"),
    ] {
        let scan = format!("import glob, os, pkgutil, importlib, jobs.plugins as p\nfrom pathlib import Path\nfiles = {listing}\n");
        let load = format!("for f in files: importlib.import_module('jobs.plugins.' + {stem})\n");
        p.file("app.py", &format!("{scan}{load}"));
        let out = check();
        assert!(!out.contains("one.py") && out.contains("two.py") && out.contains("three.py"), "{listing}: {out}");
        p.file("app.py", &format!("{scan}files = []\n{load}"));
        assert!(check().contains("one.py"), "{listing}");
        p.file("app.py", &format!("{scan}{}", load.replace("jobs.plugins.", "other.plugins.")));
        assert!(check().contains("one.py"), "{listing}");
    }
    p.file("app.py", "import pkgutil, importlib, jobs.plugins as p\np = other\nfiles = pkgutil.iter_modules(p.__path__)\nfor f in files: importlib.import_module(f.name)\n");
    assert!(check().contains("one.py"));
    p.file("pymapper.toml", "mode='application'\n[entrypoints]\nplugin-dirs=['jobs/plugins']\n");
    let out = check();
    assert!(!out.contains("one.py") && !out.contains("two.py") && out.contains("three.py"), "{out}");
}

#[test]
fn relative_plugin_scan_supplies_only_sibling_module_evidence() {
    let p = Project::new("relative-plugins");
    let source = r#"import glob
from os.path import basename, dirname, isfile, join

def _collect():
    names = glob.glob(join(dirname(__file__), '*.py'))
    names = [
        basename(f)[:-3] for f in names if isfile(f) and not f.endswith('__init__.py')
    ]
    for name in names:
        mod = __import__(name, globals(), locals(), [], 1)
"#;
    let scanner = "pkg/_plugins/__init__.py";
    p.file("pymapper.toml", "mode='application'\n")
        .file("app.py", "import pkg._plugins\nif __name__=='__main__': pass\n")
        .file("pkg/__init__.py", "")
        .file("pkg/_plugins/loaded.py", "def old(): pass\ndef _unused(): pass\n")
        .file("pkg/_plugins/nested/__init__.py", "")
        .file("pkg/_plugins/nested/child.py", "")
        .file("pkg/_other/__init__.py", "")
        .file("pkg/_other/spare.py", "");
    let run = || p.check(&["--select", "PM404"]);
    p.file(scanner, source);
    assert!(run().stdout.contains("loaded.py"), "the collector never runs");
    let called = format!("{source}\n_collect()\n");
    p.file(scanner, &called);
    let out = run().stdout;
    assert!(!out.contains("loaded.py") && out.contains("child.py") && out.contains("spare.py"), "{out}");
    let defs = p.check(&["--select", "PM401"]).stdout;
    assert!(defs.contains("loaded:old") && defs.contains("loaded:_unused"), "{defs}");
    let multiline = called.replace("    names = [", "    glob = other\n    names = [")
        .replace("    names = glob.", "    import glob\n    names = glob.")
        .replace("__(name, globals(), locals(), [], 1)", "__(\n            name, globals(), locals(), [], 1,\n        )");
    p.file(scanner, &multiline);
    assert!(!run().stdout.contains("loaded.py"), "{multiline}");
    for changed in [
        called.replace("*.py", "*.txt"),
        called.replace("[], 1", "[], 2"),
        called.replace("basename(f)", "basename(other)"),
        called.replace("for name in names", "for name in other"),
        called.replace("mod = __import__", "name = fixed\n        mod = __import__"),
        called.replace("    names = glob.", "    import fake as glob\n    names = glob.")
            .replace("    names = [", "    import glob\n    names = ["),
        called.replace("    names = glob.", "    glob = other\n    names = glob.")
            .replace("    names = [", "    import glob\n    names = ["),
        format!("def __import__(*args): pass\n{called}"),
    ] {
        p.file(scanner, &changed);
        assert!(run().stdout.contains("loaded.py"), "{changed}");
    }
}

#[test]
fn configured_reexport_reaches_the_implementation_and_retains_the_evidence_site() {
    let p = Project::new("reexport");
    p.file("app.py", "if __name__=='__main__': pass\n")
        .file("pkg/__init__.py", "from .bridge import build as start\n")
        .file("pkg/bridge.py", "from .impl import build\n")
        .file("pkg/impl.py", "def build(): pass\n")
        .file("pkg/unused.py", "def build(): pass\n")
        .file("job.yaml", "secret: confidential\n_target_: pkg.start\n");
    let check = || p.check(&["--select", "PM404", "--mode", "application"]);
    let out = check().stdout;
    assert!(out.contains("pkg.unused") && !out.contains("pkg.impl") && !out.contains("pkg.bridge"), "{out}");
    let out = Command::new(env!("CARGO_BIN_EXE_pymapper")).current_dir(&p.dir).env_remove("VIRTUAL_ENV")
        .args(["explain", "pkg.impl:build", "--select", "PM4", "--mode", "application"]).output().expect("explain");
    let text = String::from_utf8(out.stdout).expect("utf8");
    assert!(out.status.success() && text.contains("job.yaml:2") && !text.contains("confidential"), "{text}");
    p.file("pkg/__init__.py", "from .bridge import build as start\nstart = None\n");
    assert!(check().stdout.contains("pkg.impl"));
}

#[test]
fn notebook_evidence_uses_code_only_and_invalidates_on_edits() {
    let p = Project::new("cells");
    p.file("app.py", "if __name__ == '__main__': pass\n")
        .file("chart.py", "def plot(): pass\ndef stale(): pass\n")
        .file("report.ipynb", r#"{"cells":[
          {"cell_type":"markdown","source":"from chart import stale; stale()"},
          {"source":["from chart ","import plot"],"cell_type":"code"},
          {"cell_type":"code","source":"plot()","outputs":[{"text":"stale()"}]}
        ],"metadata":{"text":"stale()"}}"#);
    let check = || p.check(&["--select", "PM401", "--confidence", "50", "--mode", "application"]);
    for _ in 0..2 {
        let r = check();
        assert!(r.stdout.contains("stale") && !r.stdout.contains("plot"), "{}", r.stdout);
    }
    p.file("report.ipynb", r#"{"cells":[{"cell_type":"code","source":"%magic\nfrom chart import stale; stale()"}]}"#);
    let r = check();
    assert!(r.stdout.contains("plot") && !r.stdout.contains("stale"), "{}", r.stdout);
    assert!(r.stderr.contains("NotebookMagic"), "{}", r.stderr);
    let r = p.check(&["--select", "PM401", "--extend-exclude", "*.ipynb"]);
    assert!(r.stdout.contains("plot") && r.stdout.contains("stale"), "{}", r.stdout);
}

#[test]
fn clean_project_exits_zero() {
    let p = simple_project("clean");
    let r = p.check(&[]);
    r.expect_code(0);
    assert!(r.findings().is_empty(), "{}", r.stdout);
    assert!(r.stdout.contains("All checks passed!"), "{}", r.stdout);
}

#[test]
fn complexity_findings_exit_one_with_ruff_style_lines() {
    let p = simple_project("complex");
    add_tangled(&p, COMPLEX);
    let r = p.check(&[]);
    r.expect_code(1);
    let lines = r.findings();
    assert!(lines.iter().any(|l| l.starts_with("app/tangled.py:1:5: PM101 ")), "{}", r.stdout);
    assert!(lines.iter().any(|l| l.starts_with("app/tangled.py:1:5: PM102 ")), "{}", r.stdout);
    assert!(r.stdout.contains("files checked"), "{}", r.stdout);
}

#[test]
fn select_and_ignore() {
    let p = simple_project("select");
    add_tangled(&p, COMPLEX);
    let r = p.check(&["--select", "PM101"]);
    r.expect_code(1);
    assert_eq!(r.codes(), ["PM101"]);
    let r = p.check(&["--ignore", "PM1"]);
    r.expect_code(0);
    assert!(r.codes().is_empty(), "{}", r.stdout);
    // Rules ignored in the config file, re-enabled by a more specific selector.
    p.file("pymapper.toml", "[rules]\nignore = [\"PM1\"]\n");
    p.check(&[]).expect_code(0);
    let r = p.check(&["--extend-select", "PM102"]);
    assert_eq!(r.expect_code(1).codes(), ["PM102"]);
}

#[test]
fn production_review_changes_only_pm4_and_filters_test_config() {
    let p = simple_project("production");
    p.file("app/util.py", "def helper(): pass\ndef tested(): pass\ndef for_tests(): pass\ndef for_app(): pass\n")
        .file("integration_tests/testcase.py", "from app.util import tested\ndef integrate_test_upload(a,b,c,d,e,f,g,h): tested()\n")
        .file("integration_tests/plugin.yaml", "target: app.util.for_tests\n")
        .file("integration_tests/plugin/pyproject.toml", "[project]\nname = 'plugin'\n[project.scripts]\ncmd = 'app.util:for_tests'\n")
        .file("app/plugin.yaml", "target: app.util.for_app\n");
    p.check(&["--select", "PM105,PM401"]).expect_code(0);
    let r = p.check(&["--select", "PM105,PM401", "--production-only"]);
    assert_eq!(r.expect_code(1).codes(), ["PM401", "PM401"], "{}", r.stdout);
    assert!(r.stdout.contains("resolved test caller") && r.stdout.contains("app.util:for_tests"));
    p.file("pymapper.toml", "src = ['integration_tests', '.']\n[analysis]\nproduction-only = true\n");
    let r = p.check(&["--select", "PM105,PM401"]);
    assert_eq!(r.expect_code(1).codes(), ["PM401", "PM401"], "{}", r.stdout);
    let r = p.check(&["--select", "PM105,PM401", "--config", "analysis.include-tests-in-metrics=true"]);
    assert_eq!(r.expect_code(1).codes(), ["PM401", "PM401", "PM105"], "{}", r.stdout);
}

#[test]
fn fixture_imports_are_checked_on_request_and_in_real_scripts() {
    let p = simple_project("fixtures");
    p.file("test-examples/x.py", "import os\n")
        .file("test-examples/guard.py", "import os\nif __name__ == '__main__': pass\n")
        .file("test-examples/shebang.py", "#!/usr/bin/env python3\nimport os\n")
        .file("test-examples/runner.py", "import os\nprint(1)\n")
        .file("scripts/bump-version.py", "import os\n")
        .file("other-test-examples/x.py", "import os\n");
    let r = p.check(&["--select", "PM405", "."]);
    assert_eq!(r.expect_code(1).codes(), ["PM405"; 5], "{}", r.stdout);
    assert!(!r.findings().iter().any(|s| s.starts_with("test-examples/x.py:")));
    for path in ["test-examples/x.py", "test-examples"] {
        let r = p.check(&["--select", "PM405", path]);
        assert!(r.expect_code(1).findings().iter().any(|s| s.starts_with("test-examples/x.py:")));
    }
}

#[test]
fn scoped_file_headers_only_suppress_unused_imports() {
    let p = Project::new("file-noqa");
    p.file("pymapper.toml", "mode = 'application'\n")
        .file("a.py", "# ruff: noqa: E501, F401\nfrom lib import (\n    x,\n    y,\n)\ndef unused(a,b,c,d,e,f,g,h): pass\n")
        .file("b.py", "# flake8: noqa\nimport z\n")
        .file("c.py", "# noqa: F401\nimport math\nimport sys # noqa: F401\n")
        .file("d.py", "# ruff: noqa: E501\nimport json\n")
        .file("e.py", "# ruff: noqa: F401, oops\nimport os\n");
    for _ in 0..2 {
        let r = p.check(&["--select", "PM105,PM401,PM405"]);
        assert_eq!(r.expect_code(1).codes(), ["PM105", "PM401", "PM405", "PM405", "PM405"], "{}", r.stdout);
        assert!(r.stdout.contains("c.py:2:") && r.stdout.contains("d.py:2:") && r.stdout.contains("e.py:2:"));
    }
    p.check(&["--select", "PM405", "a.py"]).expect_code(0);
}

#[test]
fn generated_files_supply_evidence_and_remain_inspectable() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new("generated");
    p.file("pymapper.toml", "mode = 'application'\n")
        .file("app.py", "import codegen.generated\n\ndef callback(): pass\nif __name__ == '__main__': print(codegen.generated)\n")
        .file("codegen/__init__.py", "")
        .file("codegen/generated.py", "# Generated file. DO NOT EDIT\nfrom app import callback\nimport os\ncallback()\n\
            def unused(a,b,c,d,e,f,g,h): pass\n")
        .file("scripts/build-it.py", "# Generated file. DO NOT EDIT\nimport os\nif __name__ == '__main__': pass\n")
        .file("runner.py", "#!/usr/bin/env python3\n# @generated\nimport os\n");
    let args = ["--select", "PM105,PM401,PM405"];
    let r = p.check(&args);
    assert_eq!(r.expect_code(1).codes(), ["PM405", "PM405"], "{}", r.stdout);
    assert!(r.stdout.contains("scripts/build-it.py") && r.stdout.contains("runner.py"));
    p.check(&["--select", "PM301"]).expect_code(1);
    for path in ["codegen/generated.py", "codegen"] {
        let r = p.check(&[args[0], args[1], path]);
        assert_eq!(r.expect_code(1).codes(), ["PM405", "PM105", "PM401"], "{}", r.stdout);
    }
    // The cached marker records the header, not the file's permissions.
    std::fs::set_permissions(p.path("codegen/generated.py"), std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let r = p.check(&args);
    assert!(r.stdout.contains("codegen/generated.py"), "{}", r.stdout);
}

#[test]
fn generated_duplicate_does_not_flag_the_handwritten_copy() {
    let p = Project::new("generated-duplicate");
    p.file("pymapper.toml", "[thresholds]\ndupes-min-tokens=20\ndupes-min-lines=4\n")
        .file("manual.py", COMPLEX)
        .file("auto.py", &format!("# @generated\n{COMPLEX}"));
    p.check(&["--select", "PM501"]).expect_code(0);
    p.check(&["--select", "PM501", "auto.py"]).expect_code(1);
}

#[test]
fn inline_suppressions_and_per_file_ignores() {
    let p = simple_project("suppress");
    let suppressed = COMPLEX.replacen("def tangled(a, b, c):", "def tangled(a, b, c):  # pymapper: ignore[PM101, PM102]", 1);
    add_tangled(&p, &suppressed);
    let r = p.check(&["--select", "PM101,PM102"]);
    r.expect_code(0);
    assert!(r.stdout.contains("suppressed") || r.codes().is_empty(), "{}", r.stdout);

    add_tangled(&p, &suppressed.replace("[PM101, PM102]", " [PM101]"));
    let r = p.check(&["--select", "PM101,PM102"]);
    assert_eq!(r.expect_code(1).codes(), ["PM102"]);

    add_tangled(&p, COMPLEX);
    p.file("tests/test_x.py", &COMPLEX.replace("tangled", "test_tangled"));
    // Test code is out of the metric rules by default.
    let r = p.check(&["--select", "PM101"]);
    assert_eq!(r.expect_code(1).codes(), ["PM101"]);
    let r = p.check(&["--select", "PM101", "--config", "analysis.include-tests-in-metrics = true"]);
    assert_eq!(r.expect_code(1).codes(), ["PM101", "PM101"]);
    p.file("pymapper.toml", "[analysis]\ninclude-tests-in-metrics = true\n[rules.per-file-ignores]\n\"tests/\" = [\"PM1\"]\n");
    let r = p.check(&["--select", "PM101"]);
    let lines = r.expect_code(1).findings();
    assert_eq!(lines.len(), 1, "{}", r.stdout);
    assert!(lines[0].starts_with("app/tangled.py:"), "{}", r.stdout);
}

/// A project with an import cycle `app.a -> app.b -> app.a`.
fn cycle_project(name: &str) -> Project {
    let p = simple_project(name);
    p.file("app/a.py", "from app import b\n\n\ndef fa():\n    return b.fb()\n")
        .file("app/b.py", "from app import a\n\n\ndef fb():\n    return a.fa\n")
        .file("app/main.py", "from app.a import fa\n\n\nif __name__ == '__main__':\n    fa()\n");
    p
}

#[test]
fn import_cycle_in_every_format() {
    let p = cycle_project("formats");
    let r = p.check(&["--select", "PM301"]);
    assert_eq!(r.expect_code(1).codes(), ["PM301"]);
    let first = r.findings()[0];
    assert!(first.starts_with("app/a.py:1:") || first.starts_with("app/b.py:1:"), "{}", r.stdout);
    assert!(first.contains("import cycle (2 modules): "), "{}", r.stdout);

    let r = p.check(&["--select", "PM301", "--format", "json"]);
    r.expect_code(1);
    assert!(r.stdout.starts_with("{\"version\":2,"), "{}", r.stdout);
    assert!(r.stdout.contains("\"code\":\"PM301\""), "{}", r.stdout);
    assert!(r.stdout.contains("\"path\":\"app/"), "{}", r.stdout);
    assert!(r.stdout.contains("\"cycle\":{\"size\":2,\"members\":[\"app.a\",\"app.b\"],\"witness\":["), "{}", r.stdout);

    let r = p.check(&["--select", "PM301", "--output-format", "sarif"]);
    r.expect_code(1);
    assert!(r.stdout.contains("\"version\":\"2.1.0\"") || r.stdout.contains("\"version\": \"2.1.0\""), "{}", r.stdout);
    assert!(r.stdout.contains("PM301"), "{}", r.stdout);

    let r = p.check(&["--select", "PM301", "--format", "github"]);
    r.expect_code(1);
    assert!(r.stdout.lines().any(|l| l.starts_with("::") && l.contains("file=app/")), "{}", r.stdout);

    // The format can come from the config file too.
    p.file("pymapper.toml", "output-format = \"json\"\n");
    let r = p.check_exact("", &["--select", "PM301"]);
    assert!(r.expect_code(1).stdout.starts_with('{'), "{}", r.stdout);
}

#[test]
fn forbidden_targets_keep_their_dotted_names_in_baselines() {
    let p = Project::new("forbidden-targets");
    p.file("pymapper.toml", r#"
[[contracts]]
name = "ban"
kind = "forbidden"
source = ["app"]
forbidden = ["db.old", "db.new"]
transitive = true
"#);
    p.file("app.py", "import db.old\nimport bridge\n");
    p.file("bridge.py", "from db import old\n");
    p.check(&["--select", "PM303", "--update-baseline"]).expect_code(0);
    let args = ["--select", "PM303", "--baseline", ".pymapper-baseline.json"];
    p.check(&args).expect_code(0);
    p.file("app.py", "import db.new\nimport bridge\n");
    p.file("bridge.py", "from db import new\n");
    let r = p.check(&args);
    assert_eq!(r.expect_code(1).codes(), ["PM303", "PM303"]);
    assert!(r.findings().iter().all(|s| s.contains("db.new")), "{}", r.stdout);
    let r = p.check(&["--select", "PM303", "--output-format", "json"]);
    assert!(r.stdout.contains("app -> bridge -> db.new"), "{}", r.stdout);
    assert!(r.stdout.contains("change the import of `bridge` in `app`"), "{}", r.stdout);
}

#[test]
fn baselines_report_only_new_findings() {
    let p = cycle_project("baseline");
    let r = p.check(&["--save-baseline", "baseline.json"]);
    r.expect_code(0);
    assert!(r.stdout.is_empty(), "{}", r.stdout);
    assert!(r.stderr.contains("saved"), "{}", r.stderr);
    let text = std::fs::read_to_string(p.path("baseline.json")).expect("baseline written");
    assert!(text.contains("\"PM301\""), "{text}");
    let leftovers = std::fs::read_dir(&p.dir).expect("list project").flatten();
    let tmp: Vec<_> = leftovers.filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
    assert!(tmp.is_empty(), "temporary files left: {tmp:?}");

    p.check(&["--baseline", "baseline.json"]).expect_code(0);
    // From the config file, relative to it.
    p.file("pymapper.toml", "baseline = \"baseline.json\"\n");
    p.check(&[]).expect_code(0);

    // A new finding is reported; the baselined one is not.
    add_tangled(&p, COMPLEX);
    p.file("app/main.py", "from app.a import fa\nfrom app.tangled import tangled\n\n\nif __name__ == '__main__':\n    fa()\n    tangled(1, 2, 3)\n");
    let r = p.check(&[]);
    r.expect_code(1);
    assert!(!r.codes().contains(&"PM301"), "{}", r.stdout);
    assert!(r.codes().contains(&"PM101"), "{}", r.stdout);

    // A missing or corrupt baseline is a fatal error.
    std::fs::write(p.path("baseline.json"), "{nope").expect("write");
    let r = p.check(&[]);
    r.expect_code(2);
    assert!(r.stderr.contains("invalid baseline"), "{}", r.stderr);
    let r = p.check(&["--baseline", "missing.json"]);
    r.expect_code(2);
    assert!(r.stderr.contains("cannot read baseline"), "{}", r.stderr);
}

#[test]
fn usage_and_config_errors_exit_two() {
    let p = simple_project("errors");
    let r = p.check(&["--no-such-flag"]);
    r.expect_code(2);
    let r = p.check(&["--select", "XX1"]);
    r.expect_code(2);
    let r = p.check(&["--confidence", "101"]);
    r.expect_code(2);
    p.file("pymapper.toml", "selcet = [\"PM1\"]\n");
    let r = p.check(&[]);
    r.expect_code(2);
    assert!(r.stderr.contains("pymapper.toml:1:1"), "{}", r.stderr);
    assert!(r.stderr.contains("unknown option `selcet`"), "{}", r.stderr);
    p.file("pymapper.toml", "[rules.per-file-ignores]\n\"[z-a\" = [\"PM1\"]\n");
    let r = p.check(&[]);
    r.expect_code(2);
    assert!(r.stderr.contains("per-file-ignores"), "{}", r.stderr);
}

#[test]
fn missing_paths_exit_two() {
    let p = simple_project("missing");
    // A mistyped explicit path is a usage error, even next to a valid one.
    for args in [&["missing_dir"][..], &["app", "missing_dir"], &["app/main.py/x"]] {
        let r = p.check(args);
        r.expect_code(2);
        assert!(r.stderr.contains("pymapper: error: path `"), "{args:?}: {}", r.stderr);
        assert!(r.stderr.contains("does not exist"), "{args:?}: {}", r.stderr);
        assert!(!r.stdout.contains("All checks passed"), "{args:?}: {}", r.stdout);
    }
    let r = p.check(&["missing_dir"]);
    assert!(r.stderr.contains(&format!("`{}`", p.path("missing_dir").display())), "{}", r.stderr);
    // A stale configured path too, naming the config file.
    p.file("pymapper.toml", "paths = [\"app\", \"gone\"]\n");
    let r = p.check(&[]);
    r.expect_code(2);
    assert!(r.stderr.contains("(from `paths` in "), "{}", r.stderr);
    assert!(r.stderr.contains("pymapper.toml"), "{}", r.stderr);
    // Positional paths only filter the report: the configured paths are still loaded, so a
    // stale one fails even when the positional path is fine.
    p.check(&["app"]).expect_code(2);
    p.file("pymapper.toml", "paths = [\"app\"]\n");
    p.check(&["app"]).expect_code(0);
}

#[test]
fn unknown_selectors_are_usage_errors() {
    let p = simple_project("unknown-sel");
    let r = p.check(&["--select", "PM999,PM1"]);
    r.expect_code(2);
    assert!(r.stderr.contains("unknown rule selector `PM999`"), "{}", r.stderr);
    assert!(!r.stdout.contains("All checks passed"), "{}", r.stdout);
    let r = p.check(&["--select", "PM1", "--ignore", "PM9"]);
    r.expect_code(2);
    assert!(r.stderr.contains("unknown rule selector `PM9`"), "{}", r.stderr);
    // A near miss gets a suggestion, from the CLI and from the config file alike.
    let r = p.check(&["--select", "PM409"]);
    r.expect_code(2);
    assert!(r.stderr.contains("did you mean `PM401`?"), "{}", r.stderr);
    p.file("pymapper.toml", "[rules]\nextend-select = [\"PM108\"]\n");
    let r = p.check(&[]);
    r.expect_code(2);
    assert!(r.stderr.contains("unknown rule selector `PM108`") && r.stderr.contains("did you mean `PM10"), "{}", r.stderr);
    p.file("pymapper.toml", "[rules.per-file-ignores]\n\"tests/\" = [\"PM77\"]\n");
    p.check(&[]).expect_code(2);
    std::fs::remove_file(p.path("pymapper.toml")).expect("remove config");
    let r = p.check(&["--select", "PM1"]);
    r.expect_code(0);
    assert!(!r.stderr.contains("unknown rule selector"), "{}", r.stderr);
}

/// Selections whose rules cannot run in `check` fail or say so; never a silent "All checks
/// passed!".
#[test]
fn selections_that_cannot_run() {
    let p = simple_project("cannot-run");
    for sel in ["PM302", "PM303", "PM304", "contracts"] {
        let r = p.check(&["--select", sel]);
        r.expect_code(2);
        assert!(r.stderr.contains("no [[contracts]] are configured"), "{sel}: {}", r.stderr);
        assert!(r.stdout.is_empty());
    }
    for sel in ["PM6", "PM601", "PM501", "PM5,PM6", "PM1,PM501", "dependencies"] {
        let r = p.check(&["--select", sel]);
        r.expect_code(0);
        assert!(!r.stdout.contains("skipped"), "{sel}: {}", r.stdout);
    }
    let r = p.check(&["--select", "PM1", "--ignore", "PM1"]);
    r.expect_code(2);
    assert!(r.stderr.contains("no rule is selected"), "{}", r.stderr);
    let r = p.check(&["--select", "ALL"]);
    r.expect_code(0);
    assert!(r.stdout.contains("3 skipped (PM302-PM304: no [[contracts]])"), "{}", r.stdout);
    // `PM3` without contracts is a normal way to ask for cycles: no warning.
    let r = p.check(&["--select", "PM3"]);
    r.expect_code(0);
    assert!(!r.stderr.contains("does not run"), "{}", r.stderr);
    assert!(r.stdout.contains("1 rule ran, 3 skipped"), "{}", r.stdout);
    // The default selection prints no rule counts (skipping gated rules is the default).
    let r = p.check(&[]);
    assert!(!r.stdout.contains("skipped"), "{}", r.stdout);
    // `--stats` lists the counts and reasons.
    let r = p.check(&["--select", "ALL", "--stats"]);
    assert!(r.stderr.contains("rules_run") && r.stderr.contains("skipped PM302-PM304: no [[contracts]]"), "{}", r.stderr);
}

#[test]
fn stats_go_to_stderr() {
    let p = cycle_project("stats");
    let plain = p.check(&["--no-cache"]);
    let r = p.check(&["--no-cache", "--stats"]);
    r.expect_code(1);
    assert_eq!(r.stdout, plain.stdout, "--stats must not change stdout");
    for key in ["pymapper: stats", "roots", "files", "load.extract", "resolve.imports", "cycles", "total", "peak_rss"] {
        assert!(r.stderr.contains(key), "missing {key}:\n{}", r.stderr);
    }
    assert!(!r.stderr.contains("cache_hits"), "{}", r.stderr);
    let lean = p.check(&["--no-cache", "--stats", "--select", "PM1"]);
    assert!(stat(&lean.stderr, "facts_bytes") > 0);
    assert!(stat(&lean.stderr, "facts_bytes") < stat(&r.stderr, "facts_bytes"));
    assert_eq!(stat(&lean.stderr, "metrics_bytes"), stat(&r.stderr, "metrics_bytes"));
    assert!(stat(&lean.stderr, "metrics_bytes") > 0);
}

#[test]
fn cache_is_written_reused_and_optional() {
    let p = cycle_project("cache");
    add_tangled(&p, COMPLEX);
    let cold = p.check(&["--stats"]);
    cold.expect_code(1);
    assert!(p.path(".pymapper_cache").is_dir());
    assert!(cold.stderr.contains("cache_misses"), "{}", cold.stderr);
    let warm = p.check(&["--stats"]);
    assert_eq!(warm.stdout, cold.stdout);
    for key in ["facts_bytes", "metrics_bytes"] {
        assert_eq!(stat(&cold.stderr, key), stat(&warm.stderr, key));
    }
    let hits = |s: &str| -> u64 {
        let line = s.lines().find(|l| l.trim_start().starts_with("cache_hits")).expect("cache_hits");
        line.split_whitespace().nth(1).expect("value").parse().expect("number")
    };
    assert_eq!(hits(&cold.stderr), 0);
    assert!(hits(&warm.stderr) >= 6, "{}", warm.stderr);
    // An edit is picked up.
    p.file("app/tangled.py", "def tangled(a, b, c):\n    return 0\n");
    let edited = p.check(&[]);
    assert!(!edited.codes().contains(&"PM101"), "{}", edited.stdout);

    let q = simple_project("nocache");
    q.check(&["--no-cache"]).expect_code(0);
    assert!(!q.path(".pymapper_cache").exists());
    q.check(&["--cache-dir", "elsewhere"]).expect_code(0);
    assert!(q.path("elsewhere").is_dir());
}

#[test]
fn equivalent_unicode_identifiers_match_without_moving_source_locations() {
    let p = Project::new("nfkc");
    p.file("lib.py", "def café():return 1\ndef Kelvin():return 2\n");
    p.file("app.py", "from lib import cafe\u{301}, Kelvin\ndef helper():pass\nif __name__=='__main__':\n    ｈｅｌｐｅｒ()\n    print(café(),Kelvin())\n");
    for flag in [&["-n"][..], &[], &[]] {
        let mut args = vec!["--select", "PM401,PM405"];
        args.extend_from_slice(flag);
        p.check(&args).expect_code(0);
    }
    p.file("app.py", "from lib import cafe\u{301}, Kelvin\nprint(café())\n");
    let run = p.check(&["--select", "PM405"]);
    assert!(run.expect_code(1).stdout.contains("app.py:1:25: PM405"), "{}", run.stdout);
}

#[test]
fn sarif_uses_characters_and_json_keeps_byte_columns() {
    let p = Project::new("columns");
    p.file("app.py", "π = 0; import math\r\nx = '🍊'; import json\n");
    let sarif = p.check(&["--select", "PM405", "--output-format", "sarif"]);
    let text = &sarif.expect_code(1).stdout;
    assert!(text.contains("\"startLine\":1,\"startColumn\":15"), "{text}");
    assert!(text.contains("\"startLine\":2,\"startColumn\":17"), "{text}");
    assert!(text.contains("\"originalUriBaseIds\""));
    assert!(text.contains("\"reasons\":[\"no-references\"]"));
    let json = p.check(&["--select", "PM405", "--output-format", "json"]);
    let text = &json.expect_code(1).stdout;
    assert!(text.contains("\"line\":1,\"col\":16"), "{text}");
    assert!(text.contains("\"line\":2,\"col\":20"), "{text}");
    assert!(text.contains("\"PM405\":{\"count\":2,\"url\":"), "{text}");
}

#[test]
fn ids_remain_unique_when_paths_and_confidence_hide_a_collision() {
    let p = Project::new("id-prefix");
    // Both PM405 keys start with 7be6. Filtering by path or confidence hides one.
    p.file("app59.py", "if maybe:\n    import json\n");
    p.file("app129.py", "import json\n");
    for filter in [&["app129.py"][..], &["--confidence", "100"]] {
        let args = [&["--select", "PM405", "--format", "json"][..], filter].concat();
        let run = p.check(&args);
        assert!(run.expect_code(1).stdout.contains("PM405-7be6e"), "{}", run.stdout);
        assert!(!run.stdout.contains("PM405-7be60"));
    }
}

#[test]
fn confidence_gate_and_threads() {
    let p = simple_project("confidence");
    // A nested function returned by its parent looks used only through the return value.
    p.file("app/util.py", "def helper():\n    def inner():\n        return 1\n    return inner\n");
    let default = p.check(&[]);
    let all = p.check(&["--confidence", "0"]);
    assert!(all.findings().len() > default.findings().len(), "{}\n---\n{}", all.stdout, default.stdout);
    assert!(default.stdout.contains("below min-confidence"), "{}", default.stdout);
    let one = p.check(&["--confidence", "0", "--threads", "1"]);
    assert_eq!(one.stdout, all.stdout);
    let j = p.check(&["--confidence", "0", "-j", "3", "--no-cache"]);
    assert_eq!(j.stdout, all.stdout);
}

#[test]
fn layering_contracts_from_config() {
    let p = simple_project("layers");
    p.file("app/ui.py", "from app import db\n\n\ndef show():\n    return db.get()\n")
        .file("app/db.py", "from app import ui\n\n\ndef get():\n    return ui\n")
        .file(
            "pymapper.toml",
            "[[contracts]]\nname = \"ui above db\"\nkind = \"layers\"\nlayers = [\"app.ui\", \"app.db\"]\n",
        );
    let r = p.check(&["--select", "PM302"]);
    let lines = r.expect_code(1).findings();
    assert_eq!(lines.len(), 1, "{}", r.stdout);
    assert!(lines[0].starts_with("app/db.py:1:"), "{}", r.stdout);
    assert!(lines[0].contains("ui above db"), "{}", r.stdout);
    // A contract naming an unknown required layer is invalid.
    p.file(
        "pymapper.toml",
        "[[contracts]]\nname = \"typo\"\nkind = \"layers\"\nlayers = [\"app.ui\", \"app.dbb\"]\n",
    );
    let r = p.check(&["--select", "PM302"]);
    r.expect_code(2);
    assert!(r.stderr.contains("app.dbb"), "{}", r.stderr);
}

#[test]
fn missing_forbidden_source_cannot_pass_or_replace_a_baseline() {
    let p = Project::new("contract-source");
    p.file("app.py", "import json\n").file("pymapper.toml", r#"
[[contracts]]
name = "no-web"
kind = "forbidden"
source = ["app", "absent"]
forbidden = ["external.web"]
"#);
    for format in ["human", "json", "sarif"] {
        let r = p.check(&["--select", "PM303", "--output-format", format]);
        assert!(r.expect_code(2).stderr.contains("source `absent`"), "{}", r.stderr);
        assert!(r.stdout.is_empty(), "{}", r.stdout);
    }
    p.file("base.json", "keep me");
    p.check(&["--update-baseline", "--baseline", "base.json"]).expect_code(2);
    assert_eq!(std::fs::read_to_string(p.path("base.json")).unwrap(), "keep me");
    p.check(&["--select", "PM302"]).expect_code(0);
    p.file("absent/__init__.pyi", "pass\n");
    p.check(&["--select", "PM303"]).expect_code(2);
    p.file("absent/implementation.py", "pass\n");
    p.check(&["--select", "PM303"]).expect_code(0);
}

#[test]
fn mixed_transitive_layers_report_independent_witnesses() {
    let p = Project::new("mixed-layers");
    p.file("pymapper.toml", r#"
[[contracts]]
name = "layers"
kind = "layers"
layers = ["top", ["a", "b", "c"], "low"]
independent-siblings = true
transitive = true
"#);
    p.file("a.py", "import bridge\n").file("bridge.py", "import a, top, low, inner\n")
        .file("inner.py", "import a, c\n").file("top.py", "").file("b.py", "").file("c.py", "").file("low.py", "");
    let r = p.check(&["--select", "PM304"]);
    assert!(r.expect_code(1).stdout.contains("a -> bridge -> inner -> c"), "{}", r.stdout);
    let r = p.check(&["--select", "contracts"]);
    assert_eq!(r.expect_code(1).codes(), ["PM302", "PM304"]);
    assert!(r.stdout.contains("a -> bridge -> top"), "{}", r.stdout);
}

#[test]
fn contract_statements_use_the_module_token() {
    let p = Project::new("contract-statements");
    p.file("pymapper.toml", r#"
[[contracts]]
name = "ban"
kind = "forbidden"
source = ["app"]
forbidden = ["db"]
"#);
    p.file("db.py", "a = b = 1\n");
    p.file("app.py", "from db import (\n    a,\n    b,\n)\nimport db; import db\n");
    let r = p.check(&["--select", "PM303"]);
    let lines = r.expect_code(1).findings();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].starts_with("app.py:1:6:") && lines[1].starts_with("app.py:5:8:") && lines[2].starts_with("app.py:5:19:"));
    p.file("app.py", "from db import (  # pymapper: ignore[PM303]\n    a,\n    b,\n)\n");
    p.check(&["--select", "PM303"]).expect_code(0);
    p.file("app.py", "import db, db as other; import db\n");
    let r = p.check(&["--select", "PM303"]);
    assert_eq!(r.expect_code(1).codes(), ["PM303", "PM303"]);
}

#[test]
fn closed_stdout_is_not_an_error() {
    let p = Project::new("epipe");
    let many: String = (0..3000).map(|i| format!("from os import path as p{i}\n")).collect();
    p.file("app/__init__.py", "from app import many\n").file("app/many.py", &many);
    let mut child = Command::new(env!("CARGO_BIN_EXE_pymapper"))
        .args(["check", "--preview", "--no-cache", "--output-format", "concise"])
        .current_dir(&p.dir)
        .env_remove("VIRTUAL_ENV")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut out = child.stdout.take().expect("stdout");
    let mut first = [0u8; 16];
    std::io::Read::read_exact(&mut out, &mut first).expect("some output");
    drop(out);
    let o = child.wait_with_output().expect("wait");
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{stderr}");
    assert!(!stderr.contains("error"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn no_files_warns() {
    let p = Project::new("empty");
    p.file("pyproject.toml", "[project]\nname = \"empty\"\n").file("notes.txt", "x");
    let r = p.check(&[]);
    r.expect_code(0);
    assert!(r.stderr.contains("no first-party Python files"), "{}", r.stderr);
}

/// Value of a `--stats` counter.
fn stat(stderr: &str, key: &str) -> u64 {
    let line = stderr
        .lines()
        .find(|l| l.split_whitespace().next() == Some(key) && !l.ends_with(" ms"))
        .unwrap_or_else(|| panic!("no {key} in:\n{stderr}"));
    line.split_whitespace().nth(1).expect("value").parse().expect("number")
}

#[test]
fn third_party_code_is_loaded_with_deps_but_never_reported() {
    let p = simple_project("deps");
    p.file("pyproject.toml", "[project]\nname = 'app'\nversion = '1'\ndependencies = ['foo']\n");
    p.file("app/util.py", "import foo\n\n\ndef helper():\n    return foo.bar()\n")
        .file(".venv/pyvenv.cfg", "home = /nonexistent/bin\nversion = 3.12.4\n")
        .file(".venv/lib/python3.12/site-packages/foo/__init__.py", COMPLEX.replace("tangled", "bar").as_str())
        .file(".venv/lib/python3.12/site-packages/foo-1.0.dist-info/METADATA", "Metadata-Version: 2.1\nName: foo\nVersion: 1.0\n")
        .file(".venv/lib/python3.12/site-packages/foo-1.0.dist-info/top_level.txt", "foo\n")
        .file(
            ".venv/lib/python3.12/site-packages/foo-1.0.dist-info/RECORD",
            "foo/__init__.py,,\nfoo-1.0.dist-info/METADATA,,\nfoo-1.0.dist-info/RECORD,,\n",
        );
    let without = p.check(&["--no-cache", "--stats"]);
    without.expect_code(0);
    assert_eq!(stat(&without.stderr, "files"), stat(&without.stderr, "first_party_files"));
    let with = p.check(&["--no-cache", "--stats", "--deps"]);
    with.expect_code(0);
    assert_eq!(with.stdout, without.stdout);
    assert_eq!(stat(&with.stderr, "files"), stat(&with.stderr, "first_party_files") + 1, "{}", with.stderr);
    // Through the cache: the same result, cold and warm.
    let cold = p.check(&["--deps"]);
    let warm = p.check(&["--deps", "--stats"]);
    assert_eq!(cold.stdout, without.stdout);
    assert_eq!(warm.stdout, without.stdout);
    assert!(stat(&warm.stderr, "cache_hits") >= 1, "{}", warm.stderr);
    // The stdlib is found through PATH when an interpreter is installed; when it is not found
    // that is a warning, not an error. Either way first-party results do not change.
    let r = p.check(&["--no-cache", "--stdlib", "--deps", "--stats"]);
    r.expect_code(0);
    assert_eq!(r.stdout, without.stdout);
    let extra = stat(&r.stderr, "files") - stat(&r.stderr, "first_party_files");
    assert!(extra > 1 || r.stderr.contains("standard library"), "{}", r.stderr);
}

/// A varied (non-periodic) function body, long enough to be a clone with default thresholds.
const DUPLICATED_BODY: &str = "    result = []
    seen = {}
    for index, item in enumerate(value):
        if item in seen:
            seen[item] += 1
            continue
        seen[item] = 1
        key = (item, index % 7, offset)
        try:
            weight = float(item) / (index + 1)
        except (TypeError, ValueError):
            weight = 0.0
        while weight > 10:
            weight = weight / 2 - offset
        result.append({'key': key, 'weight': weight, 'name': str(item).upper()})
    result.sort(key=lambda entry: (entry['weight'], entry['name']))
    total = sum(entry['weight'] for entry in result if entry['weight'] > 0)
    return result, total, len(seen)
";

#[test]
fn selecting_duplicates_enables_the_analysis() {
    let p = simple_project("dupes");
    let f = |name: &str| format!("def {name}(value, offset):\n{DUPLICATED_BODY}");
    p.file("app/one.py", &f("first")).file("app/two.py", &f("second")).file(
        "app/main.py",
        "from app.one import first\nfrom app.two import second\n\n\nif __name__ == '__main__':\n    first(1, 2)\n    second(1, 2)\n",
    );
    let r = p.check(&["--select", "PM501"]);
    r.expect_code(1);
    assert_eq!(r.stdout, p.check(&["--select", "duplicates"]).stdout);
    let r = p.check(&["--select", "PM501", "--config", "analysis.dupes = true"]);
    r.expect_code(1);
    assert!(!r.codes().is_empty() && r.codes().iter().all(|c| *c == "PM501"), "{}", r.stdout);
    // Warm cache with fingerprints gives the same findings.
    let again = p.check(&["--select", "PM501", "--config", "analysis.dupes = true"]);
    assert_eq!(again.stdout, r.stdout);
}

#[test]
fn module_constants_are_opt_in_and_have_independent_ids() {
    let p = Project::new("constant-ids");
    p.file("pymapper.toml", "mode='application'\n")
        .file("app.py", "x=2; STALE_PRICE: int = -2\nVISITED = 10\nprint(VISITED)\nPROVIDER = register()\nMISSING: int\nclass HTTP: pass\n");
    assert!(!p.check(&[]).stdout.contains("PM406"));
    let args = ["--select", "unused-constant", "--format", "json"];
    let first = p.check(&args);
    first.expect_code(1);
    assert!(!first.stderr.contains("no entry points"), "{}", first.stderr);
    assert_eq!(first.stdout.matches(r#""code":"PM406""#).count(), 1, "{}", first.stdout);
    assert!(first.stdout.contains(r#""line":1,"col":6,"end_line":1,"symbol":"app:STALE_PRICE""#), "{}", first.stdout);
    assert_eq!(p.check(&args).stdout, first.stdout);
    let id = first.stdout.split_once(r#""id":""#).unwrap().1.split('"').next().unwrap();
    for target in [id, "app:STALE_PRICE", "app:VISITED", "app:PROVIDER", "app:MISSING", "app:HTTP"] {
        let out = Command::new(env!("CARGO_BIN_EXE_pymapper")).current_dir(&p.dir)
            .args(["explain", target]).env_remove("VIRTUAL_ENV").output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{target} {text}");
        if target == "app:HTTP" {
            assert!(text.contains("PM402") && !text.contains("PM406"), "{text}");
            continue;
        }
        assert!(text.contains("application (forced"), "{target} {text}");
        if target == id || target.ends_with("STALE_PRICE") {
            assert!(text.contains(id) && text.contains("app:STALE_PRICE"), "{text}");
        } else {
            assert!(text.contains("No PM406 finding"), "{text}");
        }
    }
    p.check(&["--select", "PM406", "--save-baseline", "prior.json"]).expect_code(0);
    p.file("app.py", "NEW_PRICE = 1\nSTALE_PRICE = 2\nSKIP = 0 # pymapper: ignore[PM406]\n");
    let r = p.check(&["--select", "PM406", "--baseline", "prior.json"]);
    assert_eq!(r.codes(), ["PM406"]);
    assert!(r.findings()[0].contains("NEW_PRICE"), "{}", r.stdout);
}

#[test]
fn constant_reads_follow_straight_line_receiver_rebindings() {
    let p = Project::new("constant-rebinding");
    p.file("pymapper.toml", "mode='application'\n")
        .file("app.py", "BEFORE=1\nSAVED=2\nSTALE_PRICE=3\nATTR=4\nKEY=5\n")
        .file("other.py", "STALE_PRICE=6\n")
        .file("read.py", "\
import app, other
print(app.BEFORE)
saved = app
app = Thing()
print(app.STALE_PRICE, getattr(app, 'ATTR'), vars(app)['KEY'])
print(saved.SAVED)
app = other
print(app.STALE_PRICE)
");
    let r = p.check(&["--select", "PM406", "--confidence", "0"]);
    let findings = r.findings();
    assert_eq!(findings.len(), 3, "{}", r.stdout);
    for name in ["STALE_PRICE", "ATTR", "KEY"] {
        assert!(findings.iter().any(|s| s.starts_with("app.py:") && s.contains(name)), "{}", r.stdout);
    }
}

#[test]
fn module_constants_respect_consumers_exports_and_production_mode() {
    let p = Project::new("constant-refs");
    p.file("pymapper.toml", "mode='application'\n")
        .file("pkg/__init__.py", "")
        .file("pkg/prices.py", "BASE=1\nPUBLIC=2\nTESTED=3\nSTALE=4\nCONFIG=5\nREBOUND=6\nREBOUND=7\n__all__=['PUBLIC']\n")
        .file("app.py", "import pkg.prices\nprint(pkg.prices.BASE, other.STALE)\n")
        .file("tests/test_cost.py", "from pkg.prices import TESTED as cost\nprint(cost)\n")
        .file("settings.yaml", "key: pkg.prices.CONFIG\n");
    let r = p.check(&["--select", "PM406"]);
    assert_eq!(r.codes(), ["PM406"], "{}", r.stdout);
    assert!(r.findings()[0].contains("STALE"));
    let r = p.check(&["--select", "PM406", "--confidence", "0"]);
    assert!(r.stdout.contains("used-only-in-tests") && r.findings().len() == 2, "{}", r.stdout);
    let r = p.check(&["--select", "PM406", "--production-only"]);
    assert_eq!(r.findings().len(), 2, "{}", r.stdout);
    let r = p.check(&["--select", "PM406", "--mode", "library", "--confidence", "0"]);
    assert!(r.stdout.contains("confidence 70") && !r.stdout.contains("PUBLIC"), "{}", r.stdout);
    p.file("pkg/prices.py", "STALE = 1\n");
    let r = p.check(&["--select", "PM406", "--mode", "library", "--confidence", "0"]);
    assert!(r.stdout.contains("confidence 30"), "{}", r.stdout);
}

#[test]
fn duplicate_notebook_ranges_follow_decoded_code_cells() {
    let p = Project::new("dupe-notebook");
    let body = format!("def work(value, offset):\n{DUPLICATED_BODY}");
    let n = body.lines().count();
    let notebook = format!(r#"{{"cells":[
        {{"cell_type":"markdown","source":{body:?}}},
        {{"cell_type":"code","source":"import os\n"}},
        {{"cell_type":"code","source":{body:?}}}
    ]}}"#);
    p.file("app.py", &body).file("notes.ipynb", &notebook);
    let args = ["--select", "PM501", "--output-format", "json"];
    let r = p.check(&args);
    assert!(r.stdout.contains(r#""PM501":{"count":2,"pairs":1"#), "{}", r.stdout);
    assert_eq!(r.stdout.matches(&format!(r#""line":2,"col":1,"cell":3,"cell_line":1,"end_line":{}"#, n + 1)).count(), 2, "{}", r.stdout);
    assert_eq!(p.check(&args).stdout, r.stdout);
    let r = p.check(&["--select", "PM501", "--format", "sarif", "app.py"]);
    assert!(r.stdout.contains(&format!(r#""virtualStartLine":2,"virtualEndLine":{},"cell":3,"cellLine":1"#, n + 1)), "{}", r.stdout);
    assert!(!r.stdout.contains(r#""uri":"notes.ipynb","uriBaseId":"%SRCROOT%"},"region""#), "{}", r.stdout);
}

#[test]
fn duplicate_pairs_count_visible_copy_findings() {
    let p = Project::new("dupe-counts");
    let body = format!("def work(value, offset):\n{DUPLICATED_BODY}");
    p.file("a.py", &body).file("b.py", &body).file("c.py", &body);
    let json = |args: &[&str]| p.check(&[&["--select", "PM501", "--format", "json"][..], args].concat()).stdout;
    let all = json(&[]);
    assert!(all.contains(r#""PM501":{"count":3,"pairs":2"#), "{all}");
    assert_eq!(all.matches(r#""other":{"path":"#).count(), 3);
    let one = json(&["b.py"]);
    assert!(one.contains(r#""PM501":{"count":1,"pairs":1"#), "{one}");
    assert!(one.contains(r#""other":{"path":"a.py""#), "{one}");
    let ignored = json(&["--config", r#"rules.per-file-ignores={"c.py"=["PM501"]}"#]);
    assert!(ignored.contains(r#""file_ignored":1"#) && ignored.contains(r#""PM501":{"count":2,"pairs":1"#), "{ignored}");
    p.file("c.py", &body.replacen(":\n", ":  # pymapper: ignore[PM501]\n", 1));
    let suppressed = json(&[]);
    assert!(suppressed.contains(r#""suppressed":1"#) && suppressed.contains(r#""PM501":{"count":2,"pairs":1"#), "{suppressed}");
    p.check(&["--select", "PM501", "--save-baseline", "old.json"]).expect_code(0);
    p.file("c.py", &body);
    let new = json(&["--baseline", "old.json"]);
    assert!(new.contains(r#""baselined":2"#) && new.contains(r#""PM501":{"count":1,"pairs":1"#), "{new}");
    let llm = p.check(&["--select", "PM501", "--llm", "--limit", "1"]);
    assert!(llm.stdout.contains("2 pairs, 3 copy findings") && llm.stdout.contains("1 more finding not displayed"), "{}", llm.stdout);
}

#[test]
fn project_scripts_are_entrypoints() {
    let p = simple_project("scripts");
    p.file("app/cli.py", "def main():\n    return 0\n");
    let r = p.check(&["--select", "PM401", "--confidence", "0"]);
    assert!(r.stdout.contains("app.cli:main"), "{}", r.stdout);
    p.file("pyproject.toml", "[project]\nname = \"app\"\n\n[project.scripts]\napp = \"app.cli:main\"\n");
    let r = p.check(&["--select", "PM401", "--confidence", "0"]);
    assert!(!r.stdout.contains("app.cli:main"), "{}", r.stdout);
}

/// A monorepo of two units: `apps/app` declares a script (application mode), `libs/lib` does
/// not (library mode). The root unit has no Python files.
fn monorepo(name: &str) -> Project {
    let p = Project::new(name);
    p.file("pyproject.toml", "[project]\nname = \"mono\"\n\n[tool.pymapper]\nsrc = [\"apps/app\", \"libs/lib\"]\n")
        .file("apps/app/pyproject.toml", "[project]\nname = \"app\"\n\n[project.scripts]\napp = \"appkg.cli:main\"\n")
        .file("apps/app/appkg/__init__.py", "")
        .file("apps/app/appkg/cli.py", "from appkg.helpers import used\n\n\ndef main():\n    return used()\n")
        .file("apps/app/appkg/helpers.py", "def used():\n    return 1\n\n\ndef orphan():\n    return 2\n")
        .file("libs/lib/pyproject.toml", "[project]\nname = \"lib\"\n")
        .file("libs/lib/libkg/__init__.py", "")
        .file("libs/lib/libkg/api.py", "def public_tool():\n    return 1\n\n\ndef _private_unused():\n    return 2\n");
    p
}

#[test]
fn auto_mode_is_decided_per_project_unit() {
    let p = monorepo("units");
    let r = p.check(&["--no-cache", "--stats", "--select", "PM4"]);
    r.expect_code(1);
    let f = r.findings().join("\n");
    // Application unit: what the script does not reach is dead.
    assert!(f.contains("appkg.helpers:orphan"), "{f}");
    // Library unit: public names are API; private unused ones are still dead.
    assert!(!f.contains("public_tool"), "{f}");
    assert!(f.contains("libkg.api:_private_unused"), "{f}");
    assert_eq!(stat(&r.stderr, "deadcode.units"), 2, "{}", r.stderr);
    assert_eq!(stat(&r.stderr, "deadcode.library"), 1);
    assert_eq!(stat(&r.stderr, "deadcode.application"), 1);
    assert!(!r.stderr.contains("no entry points"), "{}", r.stderr);
    // Forcing application mode reports the library's public function too (PM404 off, so the
    // module finding does not contain it), and warns about the unit that has no entry point
    // (only that one).
    let r = p.check(&["--no-cache", "--stats", "--select", "PM401", "--mode", "application"]);
    let f = r.findings().join("\n");
    assert!(f.contains("libkg.api:public_tool") && f.contains("appkg.helpers:orphan"), "{f}");
    assert_eq!(stat(&r.stderr, "deadcode.application"), 2);
    let warnings: Vec<&str> = r.stderr.lines().filter(|l| l.contains("no entry points found")).collect();
    assert_eq!(warnings.len(), 1, "{}", r.stderr);
    assert!(warnings[0].ends_with("every definition will look unused. Consider --mode library or [entrypoints]"), "{}", warnings[0]);
    assert!(warnings[0].contains(&format!("in {} (", p.path("libs/lib").display())), "{}", warnings[0]);
    // Forcing library mode keeps the app's public helper.
    let r = p.check(&["--no-cache", "--select", "PM4", "--mode", "library"]);
    assert!(!r.stdout.contains("orphan") && !r.stdout.contains("public_tool"), "{}", r.stdout);
}

#[test]
fn unit_mode_overrides_are_exact_and_global_mode_wins() {
    let p = monorepo("unit-overrides");
    p.file("pymapper.toml", "[unit-modes]\n'apps/app'='library'\n'libs/lib'='application'\n")
        .file("libs/library/pyproject.toml", "[project]\nname='other'\n")
        .file("libs/library/extra.py", "def unrelated(): pass\n");
    let r = p.check(&["-n", "--select", "PM401", "--stats"]);
    r.expect_code(1);
    assert!(r.stdout.contains("public_tool") && !r.stdout.contains("orphan") && !r.stdout.contains("unrelated"), "{}", r.stdout);
    assert!(r.stderr.contains("unit-modes"), "{}", r.stderr);
    let r = p.check(&["-n", "--select", "PM401", "--mode", "library"]);
    assert!(!r.stdout.contains("public_tool"), "{}", r.stdout);
    let r = p.check(&["-n", "--select", "PM401", "--mode", "application"]);
    assert!(r.stdout.contains("orphan") && r.stdout.contains("unrelated"), "{}", r.stdout);
}

#[test]
fn a_library_can_ship_a_cli_and_a_demo_without_losing_its_api() {
    let p = Project::new("mixed-api");
    p.file("pyproject.toml", "[project]\nname='pkg'\n")
        .file("pkg/__init__.py", "")
        .file("pkg/api.py", "def endpoint(): pass\ndef _old(): pass\n")
        .file("pkg/worker.py", "def _demo(): pass\nif __name__ == '__main__': _demo()\n");
    let run = || p.check(&["-n", "--select", "PM401", "--stats"]);
    let r = run();
    assert!(r.stdout.contains("_old") && !r.stdout.contains("endpoint") && !r.stdout.contains("_demo"), "{}", r.stdout);
    p.file("pkg/__main__.py", "print('hello')\n");
    assert!(run().stdout.contains("endpoint"), "the package launcher is an entry point");
    p.file("pkg/__init__.py", "from .api import endpoint\n__all__=['endpoint']\n")
        .file("pkg/cli.py", "def main(): pass\n")
        .file("pkg/api.py", "def endpoint(): pass\ndef another_api(): pass\ndef _old(): pass\n")
        .file("pyproject.toml", "[project]\nname='pkg'\n[project.scripts]\npkg='pkg.cli:main'\n");
    let r = run();
    assert!(r.stderr.contains("library") && r.stderr.contains("pkg/__init__.py"), "{}", r.stderr);
    assert!(r.stdout.contains("_old") && !r.stdout.contains("another_api"), "{}", r.stdout);
    for init in ["from pkg.api import endpoint\n", "def exported(): pass\n"] {
        p.file("pkg/__init__.py", init);
        assert!(!run().stdout.contains("another_api"), "{init}");
    }
    p.file("pkg/__init__.py", "")
        .file("pkg/implementation.py", "__all__=['utility']\ndef utility(): pass\n");
    assert!(run().stdout.contains("another_api"), "implementation exports must not change CLI mode");
}

#[test]
fn sibling_launcher_respects_the_public_package_and_unit_boundary() {
    let p = Project::new("sibling-launcher");
    let wrapper = "def main():\n    from solver.commands import _start as invoke\n    invoke()\n\
                   if __name__ == '__main__': main()\n";
    p.file("pyproject.toml", "[project]\nname='solver'\n")
        .file("solver/__init__.py", "from .api import solve\n__all__=['solve']\n")
        .file("solver/api.py", "def solve(): pass\ndef secondary(): pass\ndef _stale(): pass\n")
        .file("solver/commands.py", "def _start(): pass\n")
        .file("shell.py", wrapper)
        .file("client/pyproject.toml", "[project]\nname='client'\n")
        .file("client/runner.py", wrapper)
        .file("client/jobs.py", "def retired(): pass\n");
    let run = || p.check(&["-n", "--select", "PM401", "--stats"]);
    let r = run();
    assert_eq!(stat(&r.stderr, "deadcode.library"), 1, "{}", r.stderr);
    assert!(r.stderr.contains("public package exports in solver/__init__.py"), "{}", r.stderr);
    assert!(r.stdout.contains("_stale") && r.stdout.contains("retired"), "{}", r.stdout);
    assert!(!r.stdout.contains("secondary") && !r.stdout.contains("_start"), "{}", r.stdout);

    for startup in [
        "from solver.api import solve\nif __name__ == '__main__': print('unrelated')\n",
        "from solver.api import solve\ninitial = solve\nsolve = external\nif __name__ == '__main__': solve()\n",
        "from solver.api import solve\nif __name__ == '__main__': factory().solve()\n",
        "from solver.api import solve\nif __name__ == '__main__': solve.__class__()\n",
        "from solver.api import solve\ndef main(): solve()\nsolve = external\nif __name__ == '__main__': main()\n",
        "from solver.api import solve\ndef main(): solve()\nmain = external\nif __name__ == '__main__': main()\n",
        "from somewhere import launch\nif __name__ == '__main__': launch()\n",
        "from solver.api import solve\ndef process(): solve()\nif __name__ == '__main__': process()\n",
    ] {
        p.file("shell.py", startup);
        assert!(run().stdout.contains("secondary"), "{startup}");
    }
    p.file("shell.py", "import solver.commands as tool\nif __name__ == '__main__': tool._start()\n");
    assert!(!run().stdout.contains("secondary"));
    p.file("main.py", wrapper);
    assert!(run().stdout.contains("secondary"));
}

#[test]
fn a_declared_sibling_command_cannot_hide_an_unrelated_service() {
    let p = Project::new("declared-wrapper");
    let manifest = "[project]\nname='pkg'\n[project.scripts]\ntool='shell:main'\n";
    p.file("pyproject.toml", manifest)
        .file("pkg/__init__.py", "from .api import run\n__all__=['run']\n")
        .file("pkg/api.py", "def run(): pass\n")
        .file("shell.py", "from pkg import run\ndef main(): run()\nif __name__ == '__main__': main()\n")
        .file("service.py", "def serve(): pass\ndef leftover(): pass\n");
    let run = || p.check(&["-n", "--select", "PM401", "--stats"]);
    assert_eq!(stat(&run().stderr, "deadcode.library"), 1);
    p.file("pyproject.toml", &format!("{manifest}service='service:serve'\n"));
    assert!(run().stdout.contains("leftover"));
}

#[test]
fn single_scripts_and_helper_launchers_are_still_applications() {
    for name in ["project/task.py", "demo.py", "scripts/main.py", "tools/cli.py"] {
        let p = Project::new("launcher");
        p.file(name, "def unused(): pass\nif __name__ == '__main__': pass\n")
            .file("tests/test_launch.py", "def test_ok(): pass\n");
        let r = p.check(&["-n", "--select", "PM401"]);
        assert!(r.stdout.contains("unused"), "{name}: {}", r.stdout);
    }
}

#[test]
fn single_package_mode_is_unchanged() {
    // Application (a `__main__` guard): the unreachable public function is reported.
    let p = simple_project("single-app");
    p.file("app/extra.py", "def lonely():\n    return 1\n");
    let r = p.check(&["--no-cache", "--stats", "--select", "PM401", "--confidence", "0"]);
    assert!(r.stdout.contains("app.extra:lonely"), "{}", r.stdout);
    assert_eq!((stat(&r.stderr, "deadcode.units"), stat(&r.stderr, "deadcode.application")), (1, 1));
    let forced = p.check(&["--no-cache", "--select", "PM401", "--confidence", "0", "--mode", "application"]);
    assert_eq!(forced.stdout, r.stdout);
    // Library (no guard, no scripts): public functions are API, at any confidence.
    let p = Project::new("single-lib");
    p.file("pyproject.toml", "[project]\nname = \"lib\"\n")
        .file("lib/__init__.py", "")
        .file("lib/api.py", "def tool():\n    return 1\n");
    let r = p.check(&["--no-cache", "--stats", "--select", "PM4"]);
    r.expect_code(0);
    assert_eq!((stat(&r.stderr, "deadcode.units"), stat(&r.stderr, "deadcode.library")), (1, 1));
    let forced = p.check(&["--no-cache", "--select", "PM4", "--mode", "library"]);
    assert_eq!(forced.stdout, r.stdout);
}

#[test]
fn entrypoint_names_cover_a_whole_module() {
    // Functions a framework loads by name from YAML: `module:*` keeps them all.
    let p = monorepo("ep-names");
    let args = ["--no-cache", "--select", "PM401", "--mode", "application"];
    let r = p.check(&args);
    assert!(r.stdout.contains("libkg.api:public_tool"), "{}", r.stdout);
    let r = p.check(&[&args[..], &["--config", "entrypoints.names = [\"libkg.api:*\"]"]].concat());
    assert!(!r.stdout.contains("libkg.api:"), "{}", r.stdout);
    assert!(r.stdout.contains("appkg.helpers:orphan"), "{}", r.stdout);
}

#[test]
fn application_mode_without_entry_points_warns_and_words_findings() {
    let p = Project::new("no-entry");
    p.file("pyproject.toml", "[project]\nname = \"pkg\"\n")
        .file("pkg/__init__.py", "")
        .file("pkg/a.py", "from pkg import b\n\n\ndef f():\n    return b.g()\n")
        .file("pkg/b.py", "def g():\n    return 1\n")
        .file("pkg/c.py", "def h():\n    return 2\n");
    // `b` occurs in `a` (name evidence): confidence 50, shown with `--confidence 0`.
    let r = p.check(&["--no-cache", "--select", "PM404", "--mode", "application", "--confidence", "0"]);
    r.expect_code(1);
    let f = r.findings().join("\n");
    assert!(f.contains("module `pkg.a` has no detected importers"), "{f}");
    assert!(f.contains("module `pkg.b` is imported only by potentially unused modules"), "{f}");
    assert!(f.contains("module `pkg.c` has no detected importers"), "{f}");
    // One warning, for the project (the mode is forced and no unit has an entry point).
    let warnings: Vec<&str> = r.stderr.lines().filter(|l| l.contains("no entry points found")).collect();
    assert_eq!(warnings, [format!(
        "pymapper: warning: no entry points found in {} (no __main__ guard, [project.scripts], entrypoint rules or tests); \
         every definition will look unused. Consider --mode library or [entrypoints]",
        p.path("").display().to_string().trim_end_matches('/')
    )]);
    let r = p.check(&["--no-cache", "--select", "PM401", "--mode", "application", "--confidence", "0"]);
    let f = r.findings().join("\n");
    assert!(f.contains("function `pkg.a:f` has no detected use"), "{f}");
    assert!(f.contains("function `pkg.b:g` is referenced only from potentially unused code"), "{f}");
    assert!(f.contains("function `pkg.c:h` has no detected use"), "{f}");
    // An entry point silences the warning; what it reaches is live, the rest keeps its wording.
    p.file("pkg/a.py", "from pkg import b\n\n\ndef f():\n    return b.g()\n\n\nif __name__ == '__main__':\n    f()\n");
    let r = p.check(&["--no-cache", "--select", "PM401,PM404", "--mode", "application"]);
    assert!(!r.stderr.contains("no entry points"), "{}", r.stderr);
    assert_eq!(r.findings().len(), 1, "{}", r.stdout);
    assert!(r.stdout.contains("module `pkg.c` has no detected importers"), "{}", r.stdout);
    // Library mode: no warning either.
    let r = p.check(&["--no-cache", "--mode", "library"]);
    assert!(!r.stderr.contains("no entry points"), "{}", r.stderr);
}

// ----- positional paths filter a whole-program run -----

/// A uv workspace whose members share the PEP 420 namespace package `ns`, plus a loose script
/// (in `cli/`: a `__main__` guard under a helper directory such as `tools/` is no entry point).
/// No venv: the members' import roots come from their `pyproject.toml` files.
fn namespace_workspace(name: &str) -> Project {
    let p = Project::new(name);
    p.file("pyproject.toml", "[project]\nname = \"mono\"\n[tool.uv.workspace]\nmembers = [\"libs/*\"]\n")
        .file("libs/core/pyproject.toml", "[project]\nname = \"ns-core\"\n")
        .file("libs/core/ns/core/util.py", "def used():\n    return _helper()\n\n\ndef _helper():\n    return 1\n\n\ndef _unused_private():\n    return 2\n")
        .file("libs/core/ns/core/_orphan.py", "def _orphan():\n    return 1\n")
        .file("libs/app/pyproject.toml", "[project]\nname = \"ns-app\"\n[project.scripts]\napp = \"ns.app.main:main\"\n")
        .file(
            "libs/app/ns/app/main.py",
            "import os\nfrom ns.core.util import used\n\n\ndef main():\n    return used()\n\n\ndef dead_app():\n    return 3\n",
        )
        .file("libs/app/ns/app/stale.py", "def stale():\n    return 1\n")
        .file("cli/run.py", "def tool_dead():\n    pass\n\n\nif __name__ == '__main__':\n    print(1)\n");
    p
}

/// Finding lines of `whole` whose path starts with one of `prefixes`.
fn restricted<'a>(whole: &'a Run, prefixes: &[&str]) -> Vec<&'a str> {
    whole.findings().into_iter().filter(|l| prefixes.iter().any(|p| l.starts_with(p))).collect()
}

/// Finding lines whose paths are relative to the project root, as shown from its
/// subdirectory `dir` (paths are relative to the working directory). Order is kept: callers
/// compare sets of lines from runs in the same directory.
fn rebased(lines: &[&str], dir: &str) -> Vec<String> {
    let depth = dir.split('/').count();
    let mut out: Vec<String> = lines
        .iter()
        .map(|l| match l.strip_prefix(&format!("{dir}/")) {
            Some(rest) => rest.to_owned(),
            None => {
                // Up to the shared directory, then down.
                let base: Vec<&str> = dir.split('/').collect();
                let parts: Vec<&str> = l.split('/').collect();
                let shared = base.iter().zip(&parts).take_while(|(a, b)| a == b).count();
                format!("{}{}", "../".repeat(depth - shared), parts[shared..].join("/"))
            }
        })
        .collect();
    out.sort();
    out
}

fn sorted(lines: Vec<&str>) -> Vec<String> {
    let mut v: Vec<String> = lines.into_iter().map(str::to_owned).collect();
    v.sort();
    v
}

#[test]
fn positional_paths_filter_the_whole_program_findings() {
    let p = namespace_workspace("scope-ns");
    let args = ["--confidence", "0"];
    let whole = p.check(&args);
    whole.expect_code(1);
    // Module names come from the members' import roots: `ns.app.main`, not `app.main`.
    let all = whole.findings().join("\n");
    for needle in ["ns.app.main:dead_app", "ns.core.util:_unused_private", "module `ns.app.stale`", "cli.run:tool_dead"] {
        assert!(all.contains(needle), "{needle}:\n{all}");
    }
    assert!(!all.contains("`app.") && !all.contains("`core."), "{all}");
    for scope in [
        &["libs/app"][..],
        &["libs/app/"],
        &["libs/core/ns/core/util.py"],
        &["libs/app/ns/app/main.py", "cli"],
        &["libs/core", "libs/core/ns"],
        &["libs/app/ns/app/__init__.py/.."],
    ] {
        let r = p.check(&[&args[..], scope].concat());
        let prefixes: Vec<String> = scope.iter().map(|s| s.replace("/__init__.py/..", "").trim_end_matches('/').to_owned()).collect();
        let prefixes: Vec<&str> = prefixes.iter().map(String::as_str).collect();
        assert_eq!(r.findings(), restricted(&whole, &prefixes), "{scope:?}\n{}{}", r.stdout, r.stderr);
        assert!(!r.findings().is_empty(), "{scope:?}");
        assert!(r.stdout.contains("Filtered to "), "{scope:?}: {}", r.stdout);
        assert!(r.stdout.contains("the whole project was analysed"), "{scope:?}: {}", r.stdout);
    }
    // The footer counts the files in scope.
    let r = p.check(&[&args[..], &["libs/core/ns/core/util.py"]].concat());
    assert!(r.stdout.contains("Found 1 finding in 1 file (1 file checked)."), "{}", r.stdout);
    assert!(r.stdout.contains("Filtered to libs/core/ns/core/util.py (1 of 5 first-party files)"), "{}", r.stdout);
    // A file with no findings passes, but only because it is clean.
    p.file("libs/core/ns/core/clean.py", "from ns.core.util import used\n\nVALUE = used()\n");
    let r = p.check(&[&args[..], &["libs/core/ns/core/clean.py"]].concat());
    r.expect_code(0);
    assert!(r.stdout.contains("All checks passed! (1 file checked)"), "{}", r.stdout);
    // From inside a member, with relative paths, warm cache: the same answers (paths shown
    // relative to the working directory).
    let r = p.check_in("libs/app", &[&args[..], &["."]].concat());
    assert_eq!(sorted(r.findings()), rebased(&restricted(&whole, &["libs/app"]), "libs/app"), "{}{}", r.stdout, r.stderr);
    let r = p.check_in("libs/app/ns/app", &[&args[..], &["main.py"]].concat());
    assert_eq!(sorted(r.findings()), rebased(&restricted(&whole, &["libs/app/ns/app/main.py"]), "libs/app/ns/app"), "{}{}", r.stdout, r.stderr);
    // No positional path: the whole project, wherever it runs from.
    let r = p.check_in("libs/app", &args);
    assert_eq!(sorted(r.findings()), rebased(&whole.findings(), "libs/app"));
    assert!(!r.stdout.contains("Filtered to"), "{}", r.stdout);
    // A path covering the project root filters nothing.
    let r = p.check(&[&args[..], &["."]].concat());
    assert_eq!(r.findings(), whole.findings());
    assert!(!r.stdout.contains("Filtered to"), "{}", r.stdout);
    // Only one cache, in the workspace root.
    assert!(p.path(".pymapper_cache").is_dir());
    assert!(!p.path("libs/app/.pymapper_cache").exists());
    // JSON reports the same restricted set.
    let r = p.check(&["--confidence", "0", "--format", "json", "libs/app"]);
    assert_eq!(r.stdout.matches("\"code\":").count(), restricted(&whole, &["libs/app"]).len(), "{}", r.stdout);
}

/// A `pyproject.toml` shipped inside a package (pandas' wheel) is not a project root.
#[test]
fn nested_pyproject_inside_a_package_is_not_the_root() {
    let p = Project::new("scope-nested");
    p.file("pyproject.toml", "[project]\nname = \"pkg\"\n")
        .file("pkg/__init__.py", "from pkg.core.window.rolling import Rolling\n\n__all__ = [\"Rolling\"]\n")
        .file("pkg/pyproject.toml", "[project]\nname = \"pkg\"\n[build-system]\nbuild-backend = \"mesonpy\"\n")
        .file("pkg/core/__init__.py", "")
        .file("pkg/core/window/__init__.py", "")
        .file("pkg/core/window/rolling.py", "import sys\n\n\nclass Rolling:\n    pass\n")
        .file("pkg/core/window/ewm.py", "def ewm():\n    return 1\n");
    let whole = p.check(&["--confidence", "0"]);
    let all = whole.findings().join("\n");
    assert!(all.contains("pkg/core/window/rolling.py:1:8: PM405"), "{all}");
    for dir in ["pkg/core/window", "pkg", "pkg/core/window/rolling.py"] {
        let r = p.check(&["--confidence", "0", dir]);
        assert_eq!(r.findings(), restricted(&whole, &[dir]), "{dir}\n{}{}", r.stdout, r.stderr);
        assert!(!r.stdout.contains("module core.window") && !r.stdout.contains("`core."), "{dir}: {}", r.stdout);
    }
}

#[test]
fn paths_outside_the_project_and_symlinks() {
    let p = simple_project("scope-outside");
    let other = Project::new("scope-other");
    other.file("pyproject.toml", "[project]\nname = \"other\"\n").file("other/__init__.py", "").file("other/x.py", "import os\n");
    // The first path picks the project: findings are relative to the other project's root.
    let o = other.path("other");
    let r = p.check(&[o.to_str().expect("utf-8")]);
    r.expect_code(1);
    assert!(r.stdout.contains("other/x.py:1:8: PM405"), "{}", r.stdout);
    assert!(!r.stderr.contains("outside the project root"), "{}", r.stderr);
    // Mixed roots must never be silently truncated.
    let r = p.check(&["app", o.to_str().expect("utf-8")]);
    r.expect_code(2);
    assert!(r.stderr.contains("is outside the project root"), "{}", r.stderr);
    assert!(r.stdout.is_empty());

    // Symlinks are not followed: neither inside the project nor as a positional path.
    std::os::unix::fs::symlink(other.path("other"), p.path("linked")).expect("symlink");
    let r = p.check(&["--confidence", "0"]);
    assert!(!r.stdout.contains("linked") && !r.stdout.contains("x.py"), "{}", r.stdout);
    let r = p.check(&["linked"]);
    r.expect_code(2);
    assert!(r.stderr.contains("no first-party Python files found under"), "{}", r.stderr);
    assert!(!r.stdout.contains("x.py"), "{}", r.stdout);
}

#[test]
fn external_settings_do_not_redirect_the_check() {
    let p = Project::new("project");
    p.file("pymapper.toml", "threads=1\n").file("src/app.py", "import json\n");
    let config = Project::new("settings");
    config.file("pymapper.toml", "paths=['src']\n").file("src/other.py", "pass\n");
    let file = config.path("pymapper.toml");
    for path in ["src/app.py", "."] {
        let r = p.check(&[path, "--config", file.to_str().unwrap(), "--select", "imports", "--format", "json"]);
        assert!(r.expect_code(1).stdout.contains("\"path\":\"src/app.py\""), "{}", r.stdout);
        assert!(r.stdout.contains("\"files_checked\":1"));
        assert!(!r.stdout.contains("other.py"));
    }
}

#[test]
fn explicit_empty_checks_cannot_replace_a_baseline() {
    let p = Project::new("excluded");
    p.file("app.py", "import os\n").file("notes.txt", "").file("pymapper.toml", "");
    p.file("saved.json", "untouched");
    p.check(&["--exclude", "app.py", "app.py", "-e"]).expect_code(2);
    p.check(&["--baseline", "saved.json", "--update-baseline", "notes.txt"]).expect_code(2);
    assert_eq!(std::fs::read_to_string(p.path("saved.json")).unwrap(), "untouched");
    let r = p.check(&["app.py", "notes.txt", "--format", "json"]);
    assert!(r.expect_code(1).stdout.contains("\"skipped_targets\":1"), "{}", r.stdout);
    assert!(r.stderr.contains("notes.txt"));
}

#[test]
fn partial_input_cannot_replace_saved_findings() {
    let p = Project::new("partial-baseline");
    let save = || p.check(&["--select", "PM405", "--update-baseline", "--baseline", "debt.json"]);
    p.file("app.py", "import math\n");
    save().expect_code(0);
    let saved = std::fs::read(p.path("debt.json")).unwrap();
    p.file("app.py", "def broken(:\n");
    save().expect_code(2);
    p.file("app.py", "pass\n").file("notes.ipynb", "{\"cells\":[");
    save().expect_code(2);
    assert_eq!(std::fs::read(p.path("debt.json")).unwrap(), saved);
}

#[test]
fn partial_parses_keep_recovered_findings_and_warn() {
    let p = Project::new("partial");
    p.file("app.py", "def broken(:\n");
    let r = p.check(&[]);
    assert!(r.expect_code(0).stdout.contains("partial"), "{}", r.stdout);
    assert!(r.stderr.contains("app.py:1:"), "{}", r.stderr);
    p.file("another.py", "import json\n");
    let r = p.check(&["--format", "json", "--select", "PM405"]);
    assert!(r.expect_code(1).stdout.contains("\"parse_files\":1"), "{}", r.stdout);
    assert!(r.stdout.contains("another.py"));
}

#[test]
fn malformed_suppressions_are_reported() {
    let p = simple_project("bad-sup");
    p.file(
        "app/util.py",
        "import os  # pymapper: ignore[pm405]\nimport re  # pymapper: ignore[E501]\nimport io  # pymapper: ignore[]\n\
         import sys  # pymapper: ignore [PM999, PM405]\n\n\ndef helper():\n    return 1\n",
    );
    let r = p.check(&["--no-cache"]);
    r.expect_code(1);
    for needle in [
        "app/util.py:1: invalid suppression code `pm405` suppresses nothing; did you mean `PM405`?",
        "app/util.py:2: `E501` is not a pymapper rule code",
        "app/util.py:3: empty `# pymapper: ignore[]` suppresses nothing",
        "app/util.py:4: suppression code `PM999` matches no known rule",
    ] {
        assert!(r.stderr.contains(needle), "{needle}:\n{}", r.stderr);
    }
    // The malformed ones suppress nothing; the valid code next to an unknown one still works.
    assert_eq!(r.codes(), ["PM405", "PM405", "PM405"], "{}", r.stdout);
    assert!(!r.stdout.contains("`sys`"), "{}", r.stdout);
    // Files outside the positional paths are not diagnosed.
    let r = p.check(&["--no-cache", "app/main.py"]);
    assert!(!r.stderr.contains("suppression"), "{}", r.stderr);
}

#[test]
fn entrypoint_patterns_that_match_nothing_warn() {
    let p = monorepo("ep-unmatched");
    let args = ["--no-cache", "--select", "PM401", "--mode", "application"];
    let set = "entrypoints.names = [\"libkg.api\", \"no_such_name\", \"pkg.gone:*\"]";
    let r = p.check(&[&args[..], &["--config", set, "--config", "entrypoints.decorators = [\"never.used\"]"]].concat());
    // A bare module name means `module:*`.
    assert!(!r.stdout.contains("libkg.api:"), "{}", r.stdout);
    for pat in ["no_such_name", "pkg.gone:*", "never.used"] {
        assert!(r.stderr.contains(&format!("entrypoint pattern `{pat}`")), "{pat}:\n{}", r.stderr);
    }
    assert!(!r.stderr.contains("pattern `libkg.api`"), "{}", r.stderr);
    assert_eq!(r.stderr.matches("matches nothing").count(), 3, "{}", r.stderr);
    // No dead-code pass, no matching, no warning.
    let r = p.check(&["--no-cache", "--select", "PM1", "--config", set]);
    assert!(!r.stderr.contains("matches nothing"), "{}", r.stderr);
}

/// Whole-program warnings about units are limited to units overlapping the positional paths.
#[test]
fn unit_warnings_follow_the_positional_paths() {
    let p = monorepo("scope-unit-warn");
    let args = ["--no-cache", "--select", "PM401", "--mode", "application"];
    let r = p.check(&args);
    assert!(r.stderr.contains("no entry points found in") && r.stderr.contains("libs/lib"), "{}", r.stderr);
    let r = p.check(&[&args[..], &["apps/app"]].concat());
    assert!(!r.stderr.contains("no entry points found"), "{}", r.stderr);
    let r = p.check(&[&args[..], &["libs/lib/libkg/api.py"]].concat());
    assert!(r.stderr.contains("no entry points found"), "{}", r.stderr);
}

#[test]
fn explicit_targets_cross_ignored_ancestors_without_loading_siblings() {
    let p = Project::new("explicit-ignore");
    p.file("pymapper.toml", "extend-exclude = ['excluded.py']\n")
        .file(".gitignore", "generated/\n*.tmp.py\n")
        .file("regular.py", "pass\n")
        .file("generated/other.py", "import os\n")
        .file("generated/pkg/.gitignore", "local.py\n")
        .file("generated/pkg/live.py", "import os\n")
        .file("generated/pkg/local.py", "import os\n")
        .file("generated/pkg/other.tmp.py", "import os\n")
        .file("generated/pkg/excluded.py", "import os\n")
        .file("root.tmp.py", "import os\n");

    // Asking for the project itself does not opt in to ignored descendants.
    for args in [&[][..], &["."]] {
        let result = p.check(args);
        result.expect_code(0);
        assert!(result.stdout.contains("1 file checked"), "{}", result.stdout);
    }
    let dir = p.check(&["generated/pkg"]);
    dir.expect_code(1);
    assert_eq!(dir.codes(), ["PM405"]);
    assert!(dir.stdout.contains("generated/pkg/live.py:1:8"), "{}", dir.stdout);
    assert!(dir.stdout.contains("1 of 2 first-party files"), "{}", dir.stdout);

    let file = p.check(&["generated/pkg/local.py"]);
    file.expect_code(1);
    assert!(file.stdout.contains("generated/pkg/local.py:1:8"), "{}", file.stdout);
    assert!(file.stdout.contains("1 of 2 first-party files"), "{}", file.stdout);

    let shown = p.check(&["--show-files", ".", "generated/pkg", "generated/pkg/local.py",
        "generated/pkg/excluded.py", "root.tmp.py", "generated/pkg/./live.py"]);
    shown.expect_code(0);
    let files: Vec<_> = shown.stdout.lines().map(|s| std::path::Path::new(s).strip_prefix(&p.dir).unwrap().to_str().unwrap()).collect();
    assert_eq!(files, ["generated/pkg/live.py", "generated/pkg/local.py", "regular.py", "root.tmp.py"]);
}

#[test]
fn explanations_preserve_shared_helpers_and_qualify_text_matches() {
    let p = Project::new("shared-helper");
    p.file("app.py", "import json\nimport json\ndef shared(): pass\ndef old_a(): shared()\ndef old_b(): shared()\nif __name__ == '__main__': pass\n");
    let explain = |name: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_pymapper")).current_dir(&p.dir)
            .args(["explain", name, "-n"]).env_remove("VIRTUAL_ENV").output().unwrap();
        let run = Run::from(out);
        run.expect_code(0);
        run.stdout
    };
    let out = explain("old_a");
    assert!(out.contains("app:shared") && out.contains("other caller: app:old_b"), "{out}");
    assert!(!out.contains("also unused once") && !out.contains("delete it with"));
    let out = explain("PM405-6c1f");
    assert!(out.contains("also appears on line 2") && !out.contains("strings or comments"), "{out}");
    let agent = p.check(&["--llm"]);
    assert!(!agent.stdout.contains("also dead if it goes"), "{}", agent.stdout);
    let human = p.check(&["--format", "human"]);
    assert!(human.stdout.contains("Dead-code mode: application"), "{}", human.stdout);
    assert!(!human.stdout.contains("never used"), "{}", human.stdout);
}
