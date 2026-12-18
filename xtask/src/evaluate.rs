//! Compare annotated findings and graph expectations with real CLI reports.
//! Only fixed read-only commands run. Never import or execute the Python fixtures.

mod query;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use anyhow::{Context, ensure};
use pymapper_core::rules;
use serde_json::Value;

use crate::build::repo_root;

#[derive(clap::Args)]
pub struct Args {
    /// Project name or size (small, medium, large). Default: all available projects.
    project: Option<String>,
    /// Existing CLI binary. By default build the release CLI once.
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Directory containing the external projects (default: sample_python in this checkout).
    #[arg(long, value_name = "DIR")]
    snapshots: Option<PathBuf>,
    /// Exit 1 on any incorrect expectation.
    #[arg(long)]
    strict: bool,
}

#[derive(Default)]
struct Counts {
    hits: usize,
    misses: usize,
    clean: usize,
    false_positives: usize,
    other: usize,
}

#[derive(Default)]
struct Checks {
    passed: usize,
    failed: usize,
}

impl Checks {
    fn record(&mut self, matched: bool) {
        if matched {
            self.passed += 1;
        } else {
            self.failed += 1;
        }
    }
}

#[derive(Default)]
struct Totals {
    original: Counts,
    extra: Counts,
    scores: Checks,
    graphs: Checks,
    explanations: Checks,
}

struct Project<'a> {
    bin: &'a Path,
    source: &'a Path,
}

impl Project<'_> {
    fn command(&self, name: &str) -> Command {
        let mut cmd = Command::new(self.bin);
        cmd.current_dir(self.source).env_remove("VIRTUAL_ENV").env("NO_COLOR", "1").arg(name);
        cmd
    }

    /// Check the annotated source, including one-based byte columns for graph sites.
    fn location(&self, row: &Value, site: bool) -> anyhow::Result<()> {
        let file = text(row, "file")?;
        ensure!(file.split('/').all(|p| !matches!(p, "" | "." | "..")), "invalid relative path {file}");
        let path = self.source.join(file);
        ensure!(path.canonicalize()?.starts_with(self.source) && path.is_file(), "outside project or missing file: {file}");
        let line = positive(row, "line")?;
        let content = fs::read(path)?;
        let bytes = content.split(|&b| b == b'\n').nth(line as usize - 1)
            .filter(|s| !s.trim_ascii().is_empty()).with_context(|| format!("missing source line {file}:{line}"))?;
        if site {
            ensure!(positive(row, "col")? <= bytes.len() as u64, "column outside {file}:{line}");
        }
        Ok(())
    }

    fn report(&self, selection: &str, scores: bool) -> anyhow::Result<Vec<Value>> {
        let mut cmd = self.command("check");
        cmd.args(["--no-cache", "--output-format", "json", "--select", selection]);
        if scores {
            cmd.args(["--confidence", "0"]);
        }
        let out = cmd.output().context("running check")?;
        ensure!(matches!(out.status.code(), Some(0 | 1)), "check failed ({})\n{}", out.status, String::from_utf8_lossy(&out.stderr));
        let mut doc: Value = serde_json::from_slice(&out.stdout)?;
        ensure!(doc["summary"]["files_checked"].as_u64().unwrap_or(0) > 0, "no files checked in {}", self.source.display());
        let Value::Array(rows) = doc["findings"].take() else { anyhow::bail!("missing findings") };
        for r in &rows {
            ensure!(r["code"].is_string() && r["path"].is_string() && r["line"].is_u64()
                && r.get("symbol").is_some_and(|v| v.is_null() || v.is_string())
                && r["confidence"].as_u64().is_some_and(|n| n <= 100)
                && r.get("reasons").is_none_or(Value::is_array), "invalid finding {r}");
        }
        Ok(rows)
    }
}

/// Reject unknown keys so a misspelled expectation cannot silently pass.
fn fields(row: &Value, allowed: &[&str]) -> anyhow::Result<()> {
    for k in row.as_object().context("expected an object")?.keys() {
        ensure!(allowed.contains(&k.as_str()), "unknown key {k:?}");
    }
    Ok(())
}

fn text<'a>(row: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    row[key].as_str().filter(|s| !s.is_empty() && *s == s.trim() && !s.chars().any(char::is_control))
        .with_context(|| format!("missing or invalid {key}"))
}

fn positive(row: &Value, key: &str) -> anyhow::Result<u64> {
    row[key].as_u64().filter(|n| (1..=u64::from(u32::MAX)).contains(n))
        .with_context(|| format!("missing or invalid {key}"))
}

fn rule(row: &Value) -> anyhow::Result<&str> {
    let code = text(row, "rule")?;
    ensure!(rules::lookup_code(code).is_some(), "unknown rule {code}");
    Ok(code)
}

fn same_location(row: &Value, label: &Value) -> bool {
    row["code"] == label["rule"] && row["path"] == label["file"]
        && row["line"] == label["line"] && row["symbol"] == label["symbol"]
}

/// Original labels, additional labels and below-threshold score checks each
/// run their own rule selection so additions cannot change the original gate.
fn selection(project: &Project<'_>, cases: &[Value], scores: bool) -> anyhow::Result<String> {
    ensure!(!cases.is_empty(), "empty case list");
    let mut rules = Vec::new();
    let mut seen = HashSet::new();
    for c in cases {
        let code = rule(c)?;
        text(c, "why")?;
        project.location(c, false).with_context(|| format!("checking {c}"))?;
        ensure!(c.get("symbol") == Some(&Value::Null) || text(c, "symbol").is_ok(), "invalid symbol {c}");
        ensure!(seen.insert((code, &c["file"], &c["line"], &c["symbol"])), "duplicate label {c}");
        if scores {
            fields(c, &["rule", "file", "line", "symbol", "why", "confidence", "reasons"])?;
            ensure!(c["confidence"].as_u64().is_some_and(|n| n <= 100), "invalid confidence {c}");
            let reasons = c["reasons"].as_array().context("missing reasons")?;
            let mut names = HashSet::new();
            for reason in reasons {
                let name = reason.as_str().context("invalid reason")?;
                ensure!(rules::dead_code::reason::NAMES.contains(&name) && names.insert(name), "unknown or repeated reason {name}");
            }
        } else {
            fields(c, &["rule", "file", "line", "symbol", "why", "expected"])?;
            ensure!(matches!(text(c, "expected")?, "reported" | "clean"), "invalid expectation {c}");
        }
        if !rules.contains(&code) {
            rules.push(code);
        }
    }
    Ok(rules.join(","))
}

fn findings(project: &Project<'_>, cases: &[Value], total: &mut Counts, title: &str) -> anyhow::Result<()> {
    let selection = selection(project, cases, false)?;
    let rows = project.report(&selection, false)?;
    let mut counts = Counts::default();
    for c in cases {
        let found = rows.iter().any(|f| same_location(f, c));
        let label = match c["expected"] == "reported" {
            true if found => { counts.hits += 1; continue; }
            false if !found => { counts.clean += 1; continue; }
            true => { counts.misses += 1; "MISSED" }
            false => { counts.false_positives += 1; "FALSE POSITIVE" }
        };
        println!("  {label} {} {}:{}  {}", text(c, "rule")?, text(c, "file")?, c["line"], text(c, "why")?);
    }
    counts.other = rows.len() - counts.hits - counts.false_positives;
    println!("  {title} · {}/{} found, {}/{} clean controls, {} unlabelled",
        counts.hits, counts.hits + counts.misses, counts.clean, counts.clean + counts.false_positives, counts.other);
    total.hits += counts.hits;
    total.misses += counts.misses;
    total.clean += counts.clean;
    total.false_positives += counts.false_positives;
    total.other += counts.other;
    Ok(())
}

fn scores(project: &Project<'_>, cases: &[Value], total: &mut Checks) -> anyhow::Result<()> {
    let selection = selection(project, cases, true)?;
    let rows = project.report(&selection, true)?;
    for c in cases {
        let row = rows.iter().find(|f| same_location(f, c));
        let expected = c["reasons"].as_array().context("missing reasons")?;
        let matched = row.is_some_and(|r| {
            let reasons = r.get("reasons").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
            r["confidence"] == c["confidence"] && reasons.len() == expected.len() && expected.iter().all(|x| reasons.contains(x))
        });
        total.record(matched);
        if !matched {
            println!("  SCORE {c}\n    actual: {}", row.unwrap_or(&Value::Null));
        }
    }
    Ok(())
}

fn evaluate(project: &Project<'_>, dir: &Path, total: &mut Totals) -> anyhow::Result<()> {
    let original = dir.join("expected.json");
    if original.is_file() {
        let cases: Vec<Value> = serde_json::from_slice(&fs::read(original)?)?;
        findings(project, &cases, &mut total.original, "original")?;
    }
    let path = dir.join("regressions.json");
    if path.is_file() {
        let extras: Value = serde_json::from_slice(&fs::read(path)?)?;
        fields(&extras, &["findings", "scores", "queries"])?;
        let mut checks = 0;
        for key in ["findings", "scores", "queries"] {
            let Some(list) = extras.get(key) else { continue };
            let cases = list.as_array().filter(|a| !a.is_empty()).with_context(|| format!("{key} must be a nonempty array"))?;
            match key {
                "findings" => findings(project, cases, &mut total.extra, "additional")?,
                "scores" => scores(project, cases, &mut total.scores)?,
                _ => query::run(project, cases, total)?,
            }
            checks += cases.len();
        }
        ensure!(checks != 0, "empty regressions.json");
        println!("  {checks} additional expectations");
    }
    Ok(())
}

pub fn run(args: &Args) -> anyhow::Result<ExitCode> {
    let root = repo_root().join("xtask/evaluation");
    let snapshots = args.snapshots.clone().unwrap_or_else(|| repo_root().join("sample_python"));
    ensure!(args.snapshots.is_none() || snapshots.is_dir(), "missing snapshot directory {}", snapshots.display());
    let mut projects = Vec::new();
    for tier in ["small", "medium", "large"] {
        let start = projects.len();
        for entry in fs::read_dir(root.join(tier))? {
            let dir = entry?.path();
            if (dir.join("expected.json").is_file() || dir.join("regressions.json").is_file())
                && args.project.as_ref().is_none_or(|s| s == tier || dir.file_name().is_some_and(|n| n == s.as_str()))
            {
                projects.push(dir);
            }
        }
        projects[start..].sort();
    }
    ensure!(!projects.is_empty(), "unknown project or size");
    let bin = if let Some(p) = &args.bin {
        p.canonicalize()?
    } else {
        let exe = std::env::current_exe()?;
        let target = exe.parent().and_then(Path::parent).context("cannot find Cargo target directory")?;
        let status = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .current_dir(repo_root()).args(["build", "--release", "--package", "pymapper-cli", "--target-dir"]).arg(target).status()?;
        ensure!(status.success(), "release build failed");
        target.join("release/pymapper")
    };
    let start = Instant::now();
    let mut total = Totals::default();
    let mut skipped = 0;
    for (i, dir) in projects.iter().enumerate() {
        let relative = dir.strip_prefix(&root)?;
        let name = relative.display();
        let source = if dir.join("source.toml").is_file() {
            let project = snapshots.join(dir.file_name().expect("project directory"));
            if !project.exists() && args.project.is_none() {
                println!("  SKIP {name} (restore the local snapshot first)");
                skipped += 1;
                continue;
            }
            ensure!(project.is_dir(), "{name} unavailable, see xtask/evaluation/README.md");
            project
        } else {
            dir.join("source")
        };
        println!("{}/{} {name} ({:.2}s elapsed)", i + 1, projects.len(), start.elapsed().as_secs_f64());
        let source = source.canonicalize().with_context(|| format!("missing source for {name}"))?;
        let project = Project { bin: &bin, source: &source };
        let began = Instant::now();
        evaluate(&project, dir, &mut total).with_context(|| format!("evaluating {name}"))?;
        println!("  {:.1} ms", began.elapsed().as_secs_f64() * 1000.0);
    }
    let mut failures = 0;
    for (name, c) in [("Original labels", total.original), ("Additional labels", total.extra)] {
        if c.hits + c.misses + c.clean + c.false_positives == 0 {
            continue;
        }
        println!("{name} · {} found · {} missed · {} clean controls · {} false positives · {} unlabelled",
            c.hits, c.misses, c.clean, c.false_positives, c.other);
        failures += c.misses + c.false_positives;
    }
    for (name, c) in [("Scores", total.scores), ("Graph queries", total.graphs), ("Explanations", total.explanations)] {
        if c.passed + c.failed == 0 {
            continue;
        }
        println!("{name} · {}/{} matched", c.passed, c.passed + c.failed);
        failures += c.failed;
    }
    println!("Projects checked {} in {:.2}s · disagreements {failures} · skipped {skipped}",
        projects.len() - skipped, start.elapsed().as_secs_f64());
    Ok(if args.strict && failures > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reject_invalid_or_duplicate_controls_before_running_the_cli() {
        let source = repo_root().join("xtask/evaluation/small/protocol/source").canonicalize().expect("fixture");
        let project = Project { bin: Path::new(""), source: &source };
        let label = json!({"rule":"PM403", "file":"app.py", "line":9, "symbol":"app:Memory.read_row",
            "expected":"clean", "why":"Called through a protocol."});
        let check = |v| selection(&project, &[v], false);
        assert_eq!(check(label.clone()).expect("valid"), "PM403");
        assert!(selection(&project, &[label.clone(), label.clone()], false).is_err());
        for (key, bad) in [
            ("rule", json!("PM999")), ("line", json!(0)), ("file", json!("../expected.json")),
            ("symbol", json!("")), ("expected", json!("cleen")), ("args", json!(["--help"])),
        ] {
            let mut copy = label.clone();
            copy[key] = bad;
            assert!(check(copy).is_err(), "accepted {key}");
        }
    }
}
