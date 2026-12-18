//! Generates `docs/rules.md` from the registry. The checked-in file is compared against this
//! output by a test; regenerate it with
//! `PYMAPPER_BLESS=1 cargo test -p pymapper-core rules::tests::docs_up_to_date`.

use std::fmt::Write;

use crate::config::Thresholds;

use super::finding::{Piece, pieces};
use super::{ArgKind, Bound, Category, ConfidenceModel, Gate, RuleDef};

/// Renders the rule reference as Markdown.
pub fn render_markdown() -> String {
    let mut out = String::with_capacity(32 * 1024);
    // Writing to a `String` cannot fail.
    let _ = render(&mut out);
    out
}

fn render(out: &mut String) -> std::fmt::Result {
    let defaults = Thresholds::default();
    out.push_str(HEADER);
    writeln!(out, "| range | category | rules |")?;
    writeln!(out, "|-------|----------|-------|")?;
    for &cat in Category::ALL {
        let rules = super::in_category(cat);
        writeln!(out, "| PM{}xx | [{}](#{}) | {} |", cat.digit(), cat.title(), anchor(cat.title()), rules.len())?;
    }
    out.push_str("\nCodes PM000-PM099 and PM700-PM999 are unassigned.\n\n## All rules\n\n");
    writeln!(out, "| code | name | selector | severity | status | default | cost | confidence | summary |")?;
    writeln!(out, "|------|------|----------|----------|--------|---------|------|------------|---------|")?;
    for def in super::all() {
        writeln!(
            out,
            "| [PM{:03}](#pm{:03}-{}) | `{}` | `{}` | {} | {} | {} | {} | {} | {} |",
            def.code,
            def.code,
            def.name,
            def.name,
            def.group(),
            def.severity.as_str(),
            if def.preview() { "preview" } else { "stable" },
            default_cell(def),
            def.cost.as_str(),
            match def.confidence {
                ConfidenceModel::Certain => "100",
                ConfidenceModel::Scored(_) => "scored",
            },
            def.summary,
        )?;
    }
    for &cat in Category::ALL {
        writeln!(out, "\n## {}\n", cat.title())?;
        for def in super::in_category(cat) {
            rule_section(out, def, &defaults)?;
        }
    }
    writeln!(out, "\n## Dead-code evidence\n")?;
    writeln!(out, "Confidence measures static evidence. Even a score of 100 can miss a runtime use.\n")?;
    writeln!(out, "| Reason | Evidence |\n|---|---|")?;
    for &name in super::dead_code::reason::NAMES {
        let text = super::dead_code::reason::description(name);
        debug_assert!(!text.is_empty(), "missing evidence description for {name}");
        writeln!(out, "| `{name}` | {text} |")?;
    }
    Ok(())
}

fn default_cell(def: &RuleDef) -> &'static str {
    if !def.default_enabled || def.gate != Gate::None {
        "off"
    } else if def.preview() {
        "with `--preview`"
    } else {
        "on"
    }
}

fn rule_section(out: &mut String, def: &RuleDef, defaults: &Thresholds) -> std::fmt::Result {
    writeln!(out, "### PM{:03} {}\n", def.code, def.name)?;
    writeln!(out, "{}.\n", def.summary)?;
    writeln!(out, "- Message: `{}`", message_shape(def))?;
    writeln!(out, "- Severity: {}", def.severity.as_str())?;
    writeln!(out, "- Default: {}", default_cell(def))?;
    if let Some((section, reason)) = def.limitation() {
        writeln!(out, "- [Preview](limitations.md#{section}). {reason}")?;
    }
    writeln!(out, "- Cost: {}", def.cost.as_str())?;
    for &key in def.thresholds {
        let what = match key.bound() {
            Bound::Max => "reported above",
            Bound::Min => "reported below",
            Bound::Param => "parameter",
        };
        writeln!(out, "- Threshold: `thresholds.{}` ({what}; default {})", key.key(), key.get(defaults))?;
    }
    match def.confidence {
        ConfidenceModel::Certain => writeln!(out, "- Confidence: always 100")?,
        ConfidenceModel::Scored(how) => writeln!(out, "- Confidence: {how}")?,
    }
    writeln!(out, "- Fix hint (`--llm`, JSON `fix`): `{}`", fix_shape(def))?;
    writeln!(out, "\n{}\n", def.explanation)?;
    writeln!(out, "Suppress on a line with `# pymapper: ignore[PM{:03}]`.\n", def.code)?;
    Ok(())
}

/// The message template with placeholders shown as `<kind>` (backticks dropped: the result is
/// shown in a code span).
fn message_shape(def: &RuleDef) -> String {
    let mut out = String::new();
    for piece in pieces(def.message) {
        match piece {
            Ok(Piece::Lit(s)) => out.push_str(&s.replace('`', "")),
            Ok(Piece::Arg(i)) => match def.args.get(i) {
                // The wordings, `[a | b]`.
                Some(ArgKind::Phrase(words)) => {
                    let _ = write!(out, "[{}]", words.join(" | "));
                }
                kind => out.push_str(kind_name(kind)),
            },
            Ok(Piece::Rest(i, sep)) => {
                let k = kind_name(def.args.get(i));
                let _ = write!(out, "{k}{sep}{k}{sep}...");
            }
            Err(_) => break,
        }
    }
    out
}

/// The fix template with placeholders shown as `<kind>` (backticks dropped, as for the message).
fn fix_shape(def: &RuleDef) -> String {
    let mut out = String::new();
    for piece in pieces(def.fix) {
        match piece {
            Ok(Piece::Lit(s)) => out.push_str(&s.replace('`', "")),
            Ok(Piece::Arg(i)) => out.push_str(kind_name(def.args.get(i))),
            Ok(Piece::Rest(..)) | Err(_) => break,
        }
    }
    out
}

fn kind_name(kind: Option<&ArgKind>) -> &'static str {
    match kind {
        Some(ArgKind::U32) => "<int>",
        Some(ArgKind::F32) => "<real>",
        Some(ArgKind::Symbol) => "<symbol>",
        Some(ArgKind::Name) => "<name>",
        Some(ArgKind::File) => "<file>",
        Some(ArgKind::Contract) => "<contract>",
        Some(ArgKind::Phrase(_)) => "<phrase>",
        None => "?",
    }
}

/// GitHub-style heading anchor: lower case, spaces to `-`, other punctuation dropped.
fn anchor(title: &str) -> String {
    title
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c.to_ascii_lowercase()),
            _ => None,
        })
        .collect()
}

const HEADER: &str = "<!-- Generated from crates/pymapper-core/src/rules by rules::render_markdown. Do not edit; \
regenerate with `PYMAPPER_BLESS=1 cargo test -p pymapper-core rules::tests::docs_up_to_date`. -->

# pymapper rules

Every finding belongs to a rule with a code `PMxxx`. Codes are grouped by category in ranges of
one hundred.

## Selecting rules

`pymapper check` runs the stable rules marked **on**. Use `--all` for every stable rule,
`--preview` to include default-enabled preview rules, or `--all --preview` for everything.
Each preview rule links to its [limitations](limitations.md) and verification guidance.

Use `--select` to replace the default set, `--extend-select` to add rules, and `--ignore`
to disable rules. Each accepts a group (`cycles`), rule name (`unused-function`), code
(`PM401`), prefix (`PM4`, `PM40`) or broad selector (`ALL`, `PM`). Repeat a flag or join
its selectors with commas. The same selectors work in the `[rules]` table.

Specific selections opt into matching preview rules. For example, `--select deadcode`
runs PM401–PM404 and PM406, `--select imports` runs PM405, and `--select PM4` runs all six.
PM406 is opt-in even with `--preview`. Select `unused-constant` or `PM406` to run it alone.
`--select duplicates` enables the expensive duplicate analysis without a second flag.
`--preview` alone skips that analysis. To include it in the default set, use
`--extend-select duplicates` or `analysis.dupes = true`.

The most specific matching selector wins. Named groups have the same priority as
one-digit prefixes. On a tie, `ignore` wins. `per-file-ignores` disables rules in files
matching a glob. Unknown selectors and selections with no runnable rules exit 2.
PM302–PM304 need `[[contracts]]`. Analyses whose rules are all disabled do no work.

## Thresholds

Metric rules read a limit from `[thresholds]` and report values strictly above a `max-*` limit
(strictly below a `min-*` limit).

## Test code

Test code includes files in `tests`, `test`, `testing`, `_tests`, `_testing`, `integration_tests`
and `integration-tests` anywhere under the project root. The same dotted module components
count, as do file stems matching `test_*`, `*_test`, `conftest`, `integrate_test_*` or
`integration_test_*`. In these files test roots include functions and methods starting with
`test`, `integrate_test_` or `integration_test_`.

Complexity (PM1xx), coupling (PM2xx) and duplication (PM5xx) skip test findings by default.
Set `analysis.include-tests-in-metrics = true` to include them. Imports still count for
cycles and contracts (PM3xx). Dead code and unused imports (PM4xx) include tests by default.
Use `--production-only` or `analysis.production-only = true` to omit test findings and test
evidence from PM4xx. Review the reported test callers and importers before removing code.

PM405 skips text snippets in `test-examples/`. It still checks files with a main guard,
module-level call, shebang or executable permissions. Name the file or fixture directory
explicitly on the command line to check its imports.

## Symbols

A finding's `symbol` is the stable qualified id of what it is about: `pkg.mod` for a module,
`pkg.mod:Class.method` for a definition. Baselines key on it. Same-named siblings (a property
and its setter, conditional definitions) are told apart by a `#N` suffix in source order: the
first is `name`, the next `name#2`, and so on. In a group with `@overload` signatures, the
implementation (the last definition of the group that is not an `@overload`) is the plain `name`
and the signatures are `name#2`, `name#3`, ... in source order, so adding an overload does not
change the id metric findings and baselines use (overload signatures themselves are never
reported by the metric rules). Unused imports (PM405) and constants (PM406) use `pkg.mod:<bound name>` in
JSON and SARIF output.

## Confidence

Every finding has a confidence from 0 to 100. Measured facts (metrics, contract violations)
always have 100; heuristic rules (dead code, dependency mapping) score each finding as described
per rule. `pymapper check` reports findings with confidence at or above `min-confidence`
(default 80, `--confidence`) and exits 1 if there are any.
Dead-code findings below 100 name the evidence that lowered the confidence: concise output
appends `(confidence 50: name-elsewhere)`, JSON a `reasons` array (absent when there are none).

## Suppressing findings

Add `# pymapper: ignore[CODES]` to the line a finding is reported on (the `def` / `class` line,
the import line, or line 1 for module-level findings). Codes are comma-separated selectors, so
`# pymapper: ignore[PM101, PM4]` suppresses PM101 and every dead-code rule on that line; a bare
`# pymapper: ignore` suppresses every rule. `pymapper check` warns on stderr
(`pymapper: warning: path:line: ...`) about codes that are not pymapper selectors (`E501`), wrong
case (`pm101`, with a suggestion), codes that match no rule (`PM999`) and empty lists
(`ignore[]`); such codes suppress nothing, and the warnings never change the exit code. Only
files in the reported paths are diagnosed.

Ruff's `# noqa` and `# noqa: F401` suppress PM405 on the import line, or on every name
of a multi-line import when placed on the statement's first line. A standalone `# noqa`
does not cover later lines. Before the first Python statement, a separate `# ruff: noqa`
or `# flake8: noqa` comment covers PM405 throughout the file. A file-wide code list must
be well formed and include F401, as in `# ruff: noqa: E501, F401`.

Generated-file headers such as `# Generated file. DO NOT EDIT` and `# @generated` skip
PM1xx, PM2xx, PM4xx and PM5xx findings by default. Their imports and calls still count.
Name the file or a subdirectory explicitly to include generated code. Scripts with
a shebang, executable permissions or a main guard remain included.

## Categories

";
