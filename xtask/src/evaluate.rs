//! Compare annotated source locations against real CLI reports. Never import the fixtures.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

use anyhow::{Context, ensure};
use serde_json::Value;

use crate::build::repo_root;

#[derive(clap::Args)]
pub struct Args {
    /// Project name or size (small, medium, large). Default: all available projects.
    project: Option<String>,
    /// Existing CLI binary. By default build the release CLI once.
    #[arg(long)]
    bin: Option<PathBuf>,
    /// Exit 1 on missed labels or false positives, including known issues.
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

fn report(bin: &Path, cwd: &Path, rules: &str) -> anyhow::Result<Vec<Value>> {
    let out = Command::new(bin).current_dir(cwd).env_remove("VIRTUAL_ENV")
        .args(["check", "--no-cache", "--output-format", "json", "--select", rules])
        .output().with_context(|| format!("running {} in {}", bin.display(), cwd.display()))?;
    ensure!(matches!(out.status.code(), Some(0 | 1)), "check failed ({})\n{}", out.status, String::from_utf8_lossy(&out.stderr));
    let mut doc: Value = serde_json::from_slice(&out.stdout)?;
    ensure!(doc["summary"]["files_checked"].as_u64().unwrap_or(0) > 0, "no files checked in {}", cwd.display());
    let Value::Array(rows) = doc["findings"].take() else { anyhow::bail!("missing findings") };
    Ok(rows)
}

fn evaluate(bin: &Path, labels: &Path, source: &Path, total: &mut Counts) -> anyhow::Result<()> {
    let cases: Vec<Value> = serde_json::from_slice(&fs::read(labels)?)?;
    ensure!(!cases.is_empty(), "empty case list");
    let mut rules = Vec::new();
    let mut seen = HashSet::new();
    for c in &cases {
        let rule = c["rule"].as_str().context("missing rule")?;
        let file = c["file"].as_str().context("missing file")?;
        let line = c["line"].as_u64().context("missing line")?;
        ensure!(line > 0 && fs::read(source.join(file))?.split(|b| *b == b'\n').nth(line as usize - 1).is_some_and(|s| !s.is_empty()), "missing source line for {c}");
        ensure!(seen.insert((rule, file, line, c.get("symbol"))), "duplicate label {c}");
        ensure!(c.get("symbol").is_some_and(|s| s.is_string() || s.is_null()) && c["why"].is_string(), "invalid case {c}");
        ensure!(matches!(c["expected"].as_str(), Some("reported" | "clean")), "invalid expectation {c}");
        if !rules.contains(&rule) {
            rules.push(rule);
        }
    }
    let selection = rules.join(",");
    let start = Instant::now();
    let rows = report(bin, source, &selection)?;
    let elapsed = start.elapsed();
    let mut counts = Counts::default();
    for c in cases {
        let found = rows.iter().any(|f| f["code"] == c["rule"] && f["path"] == c["file"]
            && f["line"] == c["line"] && f["symbol"] == c["symbol"]);
        let label = match c["expected"] == "reported" {
            true if found => { counts.hits += 1; continue; }
            false if !found => { counts.clean += 1; continue; }
            true => { counts.misses += 1; "MISSED" }
            false => { counts.false_positives += 1; "FALSE POSITIVE" }
        };
        println!("  {label} {} {}:{}  {}", c["rule"].as_str().unwrap(), c["file"].as_str().unwrap(), c["line"], c["why"].as_str().unwrap());
    }
    counts.other = rows.len() - counts.hits - counts.false_positives;
    println!("  {}/{} found, {}/{} clean controls, {} unlabelled · {:.1} ms",
        counts.hits, counts.hits + counts.misses, counts.clean, counts.clean + counts.false_positives,
        counts.other, elapsed.as_secs_f64() * 1000.0);
    total.hits += counts.hits;
    total.misses += counts.misses;
    total.clean += counts.clean;
    total.false_positives += counts.false_positives;
    total.other += counts.other;
    Ok(())
}

pub fn run(args: &Args) -> anyhow::Result<ExitCode> {
    let root = repo_root().join("xtask/evaluation");
    let mut projects = Vec::new();
    for tier in ["small", "medium", "large"] {
        let start = projects.len();
        for entry in fs::read_dir(root.join(tier))? {
            let dir = entry?.path();
            if dir.join("expected.json").is_file() && args.project.as_ref().is_none_or(|s| s == tier || dir.file_name().is_some_and(|n| n == s.as_str())) {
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
    let mut total = Counts::default();
    let mut skipped = 0;
    for (i, dir) in projects.iter().enumerate() {
        let relative = dir.strip_prefix(&root)?;
        let name = relative.display();
        let source = if dir.join("source.toml").is_file() {
            let project = repo_root().join("sample_python").join(dir.file_name().expect("project directory"));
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
        evaluate(&bin, &dir.join("expected.json"), &source, &mut total)
            .with_context(|| format!("evaluating {name}"))?;
    }
    println!("Projects checked {} in {:.2}s · {} found · {} missed · {} clean controls · {} false positives · {} unlabelled · {} skipped",
        projects.len() - skipped, start.elapsed().as_secs_f64(), total.hits, total.misses, total.clean, total.false_positives, total.other, skipped);
    Ok(if args.strict && total.misses + total.false_positives > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}
