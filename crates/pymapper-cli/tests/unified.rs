//! Mixed PM3/4/6 reports exercise both source and manifest paths, and both name tables.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

const MANIFEST: &str = r#"[project]
name = "shop"
version = "1.0"
dependencies = ["PyYAML"]

[[tool.pymapper.contracts]]
name = "app cannot import other"
kind = "forbidden"
source = ["app"]
forbidden = ["other"]
"#;
const APP: &str = "import PIL\nimport json\nimport other\nprint(PIL, other.x)\n";

struct Project(PathBuf);

impl Project {
    fn new() -> Project {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("pymapper-mixed-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        let p = Project(dir.canonicalize().unwrap());
        fs::write(p.0.join("pyproject.toml"), MANIFEST).unwrap();
        fs::write(p.0.join("app.py"), APP).unwrap();
        fs::write(p.0.join("other.py"), "x = 1\n").unwrap();
        p
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_pymapper"));
        cmd.arg("-C").arg(&self.0).arg("check").env_remove("VIRTUAL_ENV");
        cmd
    }

    #[track_caller]
    fn check(&self, args: &[&str], code: i32) -> (String, String) {
        let result = self.command().args(args).output().unwrap();
        let out = String::from_utf8(result.stdout).unwrap();
        let err = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(code), "{args:?}\n{out}\n{err}");
        (out, err)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn default_skips_expensive_passes_and_preview_combines_reports() {
    let p = Project::new();
    let (out, err) = p.check(&["--output-format", "json", "--stats"], 1);
    assert!(out.contains("PM303") && out.contains("PM601"), "{out}");
    assert!(!out.contains("PM405") && !out.contains("PM602"), "{out}");
    for pass in ["resolve.calls", "graph.build", "config-evidence", "deadcode", "dupes."] {
        assert!(!err.contains(pass), "{err}");
    }
    let (out, _) = p.check(&["--output-format", "json", "--preview"], 1);
    for word in ["PM303", "app cannot import other", "PM405", "`json`", "PM601", "Pillow", "PM602", "PyYAML", "pyproject.toml"] {
        assert!(out.contains(word), "missing {word} in {out}");
    }
    let selected = p.check(&["--select", "contracts,imports", "--select", "dependencies", "--output-format", "json"], 1).0;
    assert_eq!(selected, out);
}

#[test]
fn one_suppression_and_baseline_path_for_python_and_toml() {
    let p = Project::new();
    p.check(&["--preview", "--update-baseline"], 0);
    let baseline = ".pymapper-baseline.json";
    let saved = fs::read_to_string(p.0.join(baseline)).unwrap();
    assert!(saved.contains("app.py") && saved.contains("pyproject.toml"), "{saved}");
    p.check(&["--preview", "--baseline", baseline], 0);
    p.check(&["--preview", "--baseline", "custom.json", "--update-baseline"], 0);
    assert_eq!(fs::read_to_string(p.0.join("custom.json")).unwrap(), saved);

    fs::write(p.0.join("pyproject.toml"), MANIFEST.replace("[\"PyYAML\"]", "[\"PyYAML\"]  # pymapper: ignore[PM602]")).unwrap();
    fs::write(p.0.join("app.py"), APP.replace("import PIL", "import PIL  # pymapper: ignore[PM601]")).unwrap();
    let (out, _) = p.check(&["--preview", "--output-format", "json"], 1);
    assert!(out.contains("\"suppressed\":2") && !out.contains("PM601") && !out.contains("PM602"), "{out}");
    p.check(&["--preview", "--config", "rules.per-file-ignores = { 'app.py' = ['PM3', 'PM4'] }"], 0);
}

#[test]
fn files_statistics_and_output_destinations() {
    let p = Project::new();
    let (files, _) = p.check(&["--show-files"], 0);
    assert_eq!(files, format!("{}/app.py\n{}/other.py\n", p.0.display(), p.0.display()));
    assert!(!p.0.join(".pymapper_cache").exists());
    let (out, _) = p.check(&["--statistics", "--output-format", "json"], 1);
    assert!(out.contains(r#""code":"PM601","name":"undeclared-dependency","count":1"#), "{out}");
    let (stdout, _) = p.check(&["--statistics", "--output-format", "json", "-o", "report.txt", "-e"], 0);
    assert!(stdout.is_empty());
    assert_eq!(fs::read_to_string(p.0.join("report.txt")).unwrap(), out);
    p.check(&["-e", "-o", "."], 2);
    p.check(&["-e", "-o", "report.txt", "--baseline", "missing.json"], 2);
    assert_eq!(fs::read_to_string(p.0.join("report.txt")).unwrap(), out);
}

#[test]
fn quiet_and_closed_pipes_preserve_findings_status() {
    let p = Project::new();
    let (out, err) = p.check(&["-q", "--select", "dependencies", "--output-format", "concise"], 1);
    assert!(err.is_empty(), "{err}");
    assert_eq!(out.lines().count(), 2, "{out}");
    assert!(out.contains("PM601") && out.contains("PM602"), "{out}");
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let result = p.command().stdout(writer).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stderr.is_empty());
}

#[test]
fn agent_report_keeps_the_invocation_and_exit_policy() {
    let p = Project::new();
    let (out, _) = p.check(&["--llm", "--limit", "1", "--exit-zero", "--mode", "application", "--select", "PM303,PM601"], 0);
    assert!(out.contains("exit 0 (--exit-zero)"), "{out}");
    assert!(out.contains("Architecture 1") && out.contains("Dependencies 1"), "{out}");
    assert!(out.contains("Verify before removing a dependency"), "{out}");
    let hint = out.lines().find_map(|line| line.split_once("verify: pymapper ")).unwrap().1;
    assert!(hint.contains("--mode application"), "{hint}");
    assert!(hint.contains("-C "), "{hint}");
    assert!(hint.contains("--select PM303"), "{hint}");
    let checked = Command::new(env!("CARGO_BIN_EXE_pymapper")).args(hint.split_whitespace()).env_remove("VIRTUAL_ENV").output().unwrap();
    assert!(checked.status.success(), "{hint}: {}", String::from_utf8_lossy(&checked.stderr));

    let (out, _) = p.check(&["--llm", "--config", "entrypoints.names = ['do_not_copy_this']"], 1);
    assert!(!out.contains("do_not_copy_this"));
    assert!(out.contains("inline"), "{out}");
}

#[test]
fn later_cache_directory_overrides_an_earlier_one() {
    let p = Project::new();
    p.check(&["--cache-dir", "first", "--cache-dir", "second"], 1);
    assert!(p.0.join("second").is_dir());
    assert!(!p.0.join("first").exists());
}
