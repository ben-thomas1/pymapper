//! Command-specific flags and effective configuration. Discovery and validation live in core.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use pymapper_core::config::{self, GroupBy, Loaded, Mode, OutputFormat, Overrides, Preset, RuleSelector};

#[derive(clap::Args, Debug, Default)]
pub struct ProjectArgs {
    /// Replace built-in and configured exclusions with these globs.
    #[arg(long, value_name = "GLOB", help_heading = "File selection")]
    exclude: Option<Vec<String>>,
    /// Add an exclusion without replacing the configured list.
    #[arg(long, value_name = "GLOB", help_heading = "File selection")]
    extend_exclude: Vec<String>,
    /// Respect ignore files except for explicitly named paths (default).
    #[arg(long, overrides_with = "no_respect_gitignore", hide_short_help = true, help_heading = "File selection")]
    respect_gitignore: bool,
    /// Include paths ignored by Git.
    #[arg(long, overrides_with = "respect_gitignore", hide_short_help = true, help_heading = "File selection")]
    no_respect_gitignore: bool,
    /// Analyse installed third-party code.
    #[arg(long = "include-deps", alias = "deps", overrides_with = "no_deps", help_heading = "Analysis")]
    deps: bool,
    /// Disable loading third-party code.
    #[arg(long, overrides_with = "deps", hide_short_help = true, help_heading = "Analysis")]
    no_deps: bool,
    /// Analyse the Python standard library.
    #[arg(long = "include-stdlib", alias = "stdlib", overrides_with = "no_stdlib", help_heading = "Analysis")]
    stdlib: bool,
    /// Disable loading the standard library.
    #[arg(long, overrides_with = "stdlib", hide_short_help = true, help_heading = "Analysis")]
    no_stdlib: bool,
    /// Virtual environment to use.
    #[arg(long, value_name = "DIR", hide_short_help = true, help_heading = "Analysis")]
    venv: Option<PathBuf>,
    /// Disable cache reads and writes.
    #[arg(short = 'n', long, help_heading = "Miscellaneous")]
    no_cache: bool,
    /// Cache directory.
    #[arg(long, value_name = "DIR", overrides_with = "cache_dir", hide_short_help = true, help_heading = "Miscellaneous")]
    cache_dir: Option<PathBuf>,
    /// Worker threads (0 = one per logical CPU).
    #[arg(long, short = 'j', value_name = "N", value_parser = clap::value_parser!(u32).range(0..=config::MAX_THREADS as i64),
        hide_short_help = true, help_heading = "Miscellaneous")]
    threads: Option<u32>,
}

#[derive(clap::Args, Debug, Default)]
pub struct LoadArgs {
    #[command(flatten)]
    pub project: ProjectArgs,
    /// Output format (human, concise, json, llm).
    #[arg(long, alias = "format", value_name = "FORMAT")]
    output_format: Option<OutputFormat>,
    /// Compact output for coding agents.
    #[arg(long, conflicts_with = "output_format")]
    llm: bool,
}

impl LoadArgs {
    /// Return the safe argument suffix for commands suggested in agent output.
    pub fn load(self, paths: Vec<PathBuf>) -> anyhow::Result<(Loaded, Option<String>)> {
        let mut o = self.project.overrides(paths);
        o.output_format = if self.llm { Some(OutputFormat::Llm) } else { self.output_format };
        let cwd = std::env::current_dir()?;
        let loaded = load_overrides(&cwd, &o)?;
        let hints = if loaded.config.output_format == OutputFormat::Llm { explain_args(&cwd, &o) } else { None };
        Ok((loaded, hints))
    }
}

#[derive(clap::Args, Debug, Default)]
pub struct AnalysisArgs {
    #[command(flatten)]
    project: ProjectArgs,
    /// Enable all stable rules, including optional analyses. Combine with --preview for every rule.
    #[arg(long, conflicts_with = "select", help_heading = "Rule selection")]
    all: bool,
    /// Select groups, rule names or codes. Repeat or separate with commas.
    ///
    /// Groups: complexity, coupling, cycles, contracts, deadcode, imports, duplicates, dependencies.
    /// An explicit group or code opts in to its preview rules.
    #[arg(long, value_delimiter = ',', value_name = "RULE", help_heading = "Rule selection")]
    select: Option<Vec<RuleSelector>>,
    /// Enable additional rules or groups.
    #[arg(long, value_delimiter = ',', value_name = "RULE", help_heading = "Rule selection")]
    extend_select: Vec<RuleSelector>,
    /// Disable rules or groups.
    #[arg(long, value_delimiter = ',', value_name = "RULE", help_heading = "Rule selection")]
    ignore: Vec<RuleSelector>,
    /// Include experimental rules in the default set or --all.
    #[arg(long, overrides_with = "no_preview", help_heading = "Rule selection")]
    preview: bool,
    /// Disable preview mode from configuration.
    #[arg(long, overrides_with = "preview", hide_short_help = true, help_heading = "Rule selection")]
    no_preview: bool,
    /// Minimum finding confidence (0-100, default 80).
    #[arg(long = "confidence", alias = "min-confidence", value_name = "N", value_parser = clap::value_parser!(u8).range(0..=100), help_heading = "Rule selection")]
    min_confidence: Option<u8>,
    /// Dead-code mode (auto, application, library).
    #[arg(long, help_heading = "Analysis")]
    mode: Option<Mode>,
    /// Review dead code and unused imports without counting tests as uses (PM4 only).
    #[arg(long, help_heading = "Analysis")]
    production_only: bool,
    /// Enable framework conventions (flask, fastapi, django, click, pytest, pydantic).
    #[arg(long, value_delimiter = ',', value_name = "PRESET", hide_short_help = true, help_heading = "Analysis")]
    preset: Vec<Preset>,
    /// Inspect one native extension, C/C++ source, Cython file or stub for Python callbacks. Repeatable.
    #[arg(long, value_name = "FILE", hide_short_help = true, help_heading = "Analysis")]
    native_file: Vec<PathBuf>,
    /// Use coverage.py JSON as dead-code evidence.
    #[arg(long, value_name = "FILE", overrides_with = "no_coverage", hide_short_help = true, help_heading = "Analysis")]
    coverage: Option<PathBuf>,
    /// Ignore configured coverage.
    #[arg(long, overrides_with = "coverage", hide_short_help = true, help_heading = "Analysis")]
    no_coverage: bool,
}

#[derive(clap::Args, Debug, Default)]
pub struct ConfigArgs {
    #[command(flatten)]
    analysis: AnalysisArgs,
    /// Output format (human, concise, json, sarif, github, llm).
    #[arg(long, alias = "format", value_name = "FORMAT")]
    output_format: Option<OutputFormat>,
    /// Compact output for coding agents.
    #[arg(long, conflicts_with = "output_format")]
    llm: bool,
    /// Group human output by category or file.
    #[arg(long, value_name = "BY", hide_short_help = true)]
    group_by: Option<GroupBy>,
    /// Maximum items in agent output (default 50, 0 = all).
    #[arg(long, value_name = "N", hide_short_help = true)]
    limit: Option<u32>,
}

fn tristate(yes: bool, no: bool) -> Option<bool> {
    (yes || no).then_some(yes)
}

impl ProjectArgs {
    pub fn no_deps(&self) -> bool {
        self.no_deps
    }

    fn overrides(self, paths: Vec<PathBuf>) -> Overrides {
        Overrides {
            paths,
            exclude: self.exclude,
            extend_exclude: self.extend_exclude,
            respect_gitignore: tristate(self.respect_gitignore, self.no_respect_gitignore),
            cache_dir: self.cache_dir,
            cache: self.no_cache.then_some(false),
            include_deps: tristate(self.deps, self.no_deps),
            include_stdlib: tristate(self.stdlib, self.no_stdlib),
            venv: self.venv,
            threads: self.threads,
            ..crate::settings().overrides.clone()
        }
    }
}

impl AnalysisArgs {
    pub fn overrides(self, paths: Vec<PathBuf>) -> Overrides {
        Overrides {
            preview: tristate(self.preview, self.no_preview),
            select: if self.all { Some(vec![RuleSelector::All]) } else { self.select },
            extend_select: self.extend_select,
            ignore: self.ignore,
            presets: self.preset,
            min_confidence: self.min_confidence,
            mode: self.mode,
            production_only: self.production_only,
            native_files: self.native_file,
            coverage: self.coverage,
            no_coverage: self.no_coverage,
            ..self.project.overrides(paths)
        }
    }
}

impl ConfigArgs {
    pub fn into_overrides(self, paths: Vec<PathBuf>) -> Overrides {
        Overrides {
            output_format: if self.llm { Some(OutputFormat::Llm) } else { self.output_format },
            group_by: self.group_by,
            limit: self.limit,
            ..self.analysis.overrides(paths)
        }
    }
}

/// Reproduce analysis settings in a copyable explain command. Avoid replaying output
/// destinations, watches or arbitrary inline configuration in an agent transcript.
pub(super) fn explain_args(cwd: &Path, o: &Overrides) -> Option<String> {
    use super::explain::shell_word;

    let mut args = String::new();
    let mut add = |key: &str, value: &str| {
        args.push(' ');
        if !key.is_empty() {
            args.push_str(key);
            args.push(' ');
        }
        args.push_str(&shell_word(value));
    };
    if crate::settings().changed_dir {
        add("-C", cwd.to_str()?);
    }
    if o.isolated {
        add("", "--isolated");
    }
    if let Some(file) = &o.config_file {
        add("--config", file.to_str()?);
    }
    for fragment in &o.set {
        let (key, value) = fragment.split_once('=')?;
        let value = value.trim();
        // Only reproduce known scalar overrides. Strings, comments and compound
        // values can contain private data, even when the parsed value is harmless.
        if !(matches!(value, "true" | "false") || value.parse::<f64>().is_ok())
            || !key.trim().bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            return None;
        }
        add("--config", &format!("{}={value}", key.trim()));
    }
    for (flag, group) in [("--select", o.select.as_deref().unwrap_or_default()), ("--extend-select", &o.extend_select), ("--ignore", &o.ignore)] {
        for selector in group {
            add(flag, &selector.to_string());
        }
    }
    for (flag, values) in [("--exclude", o.exclude.as_deref().unwrap_or_default()), ("--extend-exclude", &o.extend_exclude)] {
        for glob in values {
            add(flag, glob);
        }
    }
    if let Some(mode) = o.mode {
        add("--mode", mode.as_str());
    }
    if o.production_only {
        add("", "--production-only");
    }
    for preset in &o.presets {
        add("--preset", preset.as_str());
    }
    if let Some(n) = o.min_confidence {
        add("--confidence", &n.to_string());
    }
    if let Some(dir) = &o.cache_dir {
        add("--cache-dir", dir.to_str()?);
    }
    if let Some(venv) = &o.venv {
        add("--venv", venv.to_str()?);
    }
    for path in &o.native_files {
        add("--native-file", path.to_str()?);
    }
    if let Some(path) = &o.coverage {
        add("--coverage", path.to_str()?);
    }
    if o.no_coverage {
        add("", "--no-coverage");
    }
    for (value, yes, no) in [
        (o.include_deps, "--include-deps", "--no-deps"),
        (o.include_stdlib, "--include-stdlib", "--no-stdlib"),
        (o.respect_gitignore, "--respect-gitignore", "--no-respect-gitignore"),
        (o.preview.filter(|_| o.select.is_some() || !o.extend_select.is_empty()), "--preview", "--no-preview"),
    ] {
        if let Some(on) = value {
            add("", if on { yes } else { no });
        }
    }
    if !o.paths.is_empty() {
        add("", "--");
        for path in &o.paths {
            add("", path.to_str()?);
        }
    }
    (!args.contains(['\n', '\r'])).then_some(args)
}

pub fn load_overrides(cwd: &Path, overrides: &Overrides) -> anyhow::Result<Loaded> {
    let loaded = config::load(cwd, overrides)?;
    for warning in &loaded.warnings {
        crate::pipeline::warn(format_args!("{warning}"));
    }
    Ok(loaded)
}

#[derive(clap::Args)]
pub struct Args {
    /// Option to describe, e.g. thresholds.max-mccabe.
    option: Option<String>,
    /// Print all options with documentation and defaults.
    #[arg(long, conflicts_with_all = ["option", "isolated", "config"])]
    template: bool,
}

pub fn run(args: Args) -> anyhow::Result<ExitCode> {
    if args.template {
        return print_text(config::TEMPLATE);
    }
    let mut text = String::new();
    for &(table, keys) in config::TABLES {
        for &key in keys {
            let name = if table.is_empty() { key.to_owned() } else { format!("{table}.{key}") };
            if let Some(option) = &args.option {
                if *option == name {
                    return describe(table, key);
                }
            } else {
                text.push_str(&name);
                text.push('\n');
            }
        }
    }
    if let Some(option) = args.option {
        bail!("unknown configuration option `{option}` (run `pymapper config` for a list)");
    }
    print_text(&text)
}

// Keep help in sync with the commented template rather than maintaining a second reference.
fn describe(table: &str, key: &str) -> anyhow::Result<ExitCode> {
    if table.is_empty() && config::TABLES.iter().any(|&(t, _)| t == key) {
        let mut names = String::new();
        for &(group, keys) in config::TABLES {
            if group == key {
                for field in keys {
                    names.push_str(&format!("{key}.{field}\n"));
                }
            }
        }
        return print_text(&names);
    }
    let section = match table {
        "" => config::TEMPLATE,
        "contracts" => config::TEMPLATE.split_once("[[contracts]]").map_or(config::TEMPLATE, |(_, s)| s),
        _ => config::TEMPLATE.split_once(&format!("\n[{table}]\n")).context("missing template section")?.1,
    };
    for paragraph in section.split("\n\n") {
        if paragraph.lines().any(|l| l.trim_start_matches('#').trim_start().strip_prefix(key)
            .is_some_and(|tail| tail.trim_start().starts_with(['=', '-']))) {
            let mut text = String::new();
            for line in paragraph.lines() {
                text.push_str(line.strip_prefix("# ").unwrap_or(line));
                text.push('\n');
            }
            return print_text(&text);
        }
    }
    bail!("no documentation for `{table}.{key}` in the template")
}

pub fn show_settings(loaded: &Loaded) -> anyhow::Result<ExitCode> {
    let source = loaded.project.config_file.as_ref().map_or_else(|| "none (defaults)".to_owned(), |(path, _)| path.display().to_string());
    let mut text = format!("# Effective pymapper configuration\n# project root: {}\n# config file: {source}\n\n", loaded.project.root.display());
    text.push_str(&loaded.config.to_toml());
    print_text(&text)
}

pub fn print_text(text: &str) -> anyhow::Result<ExitCode> {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => Err(e).context("cannot write to stdout"),
        _ => Ok(ExitCode::SUCCESS),
    }
}
