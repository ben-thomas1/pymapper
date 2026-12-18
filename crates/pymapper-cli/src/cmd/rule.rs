//! Static rule help. No project discovery, file walk or cache.

use std::fmt::Write;
use std::process::ExitCode;

use anyhow::Context;
use pymapper_core::config::Thresholds;
use pymapper_core::output::json::push_str;
use pymapper_core::rules::{self, ConfidenceModel};

use super::config::print_text;

#[derive(clap::Args)]
pub struct Args {
    /// A rule code or name (PM401, unused-function).
    #[arg(required_unless_present = "all")]
    rule: Option<String>,
    /// List all rules, including preview rules.
    #[arg(long, conflicts_with = "rule")]
    all: bool,
    /// Output format.
    #[arg(long, value_parser = ["text", "json"], default_value = "text")]
    output_format: String,
}

pub fn run(args: Args) -> anyhow::Result<ExitCode> {
    let mut defs = rules::all().collect::<Vec<_>>();
    if let Some(name) = &args.rule {
        let def = rules::lookup_code(name).or_else(|| rules::lookup_name(name))
            .with_context(|| format!("unknown rule `{name}` (see `pymapper rule --all`)"))?;
        defs.retain(|d| d.code == def.code);
    }
    let mut text = String::new();
    let json = args.output_format == "json";
    if json && args.all {
        text.push('[');
    }
    for (i, d) in defs.iter().enumerate() {
        let status = if d.preview() { "preview" } else { "stable" };
        if json {
            let mut buf = Vec::new();
            if i > 0 {
                text.push_str(",\n");
            }
            write!(text, "{{\"code\":\"{}\",\"status\":\"{status}\",\"default\":{}", d.rule(), d.default_enabled && !d.preview())?;
            for (k, value) in [("name", d.name), ("group", d.group().as_str()), ("summary", d.summary),
                ("severity", d.severity.as_str()), ("cost", d.cost.as_str()), ("explanation", d.explanation),
                ("preview_reason", d.preview_reason().unwrap_or_default())] {
                buf.clear();
                push_str(&mut buf, value.as_bytes());
                write!(text, ",\"{k}\":{}", std::str::from_utf8(&buf)?)?;
            }
            text.push('}');
        } else if args.all {
            writeln!(text, "{}  {:<13} {:<8} {:<29} {}", d.rule(), d.group().as_str(), status, d.name, d.summary)?;
        } else {
            writeln!(text, "{} ({})\n{} · {} · {} · {}\n\n{}\n", d.name, d.rule(), d.group().as_str(), status,
                d.severity.as_str(), d.cost.as_str(), d.summary)?;
            if let Some(reason) = d.preview_reason() {
                writeln!(text, "Known limitation\n  {reason}\n")?;
            }
            writeln!(text, "{}", d.explanation)?;
            if let ConfidenceModel::Scored(model) = d.confidence {
                writeln!(text, "\nConfidence\n  {model}")?;
            }
            for &key in d.thresholds {
                writeln!(text, "thresholds.{} = {}", key.key(), key.get(&Thresholds::default()))?;
            }
            writeln!(text, "\nRun     pymapper check --select {}\nIgnore  # pymapper: ignore[{}]", d.rule(), d.rule())?;
        }
    }
    if json {
        text.push_str(if args.all { "]\n" } else { "\n" });
    }
    print_text(&text)
}
