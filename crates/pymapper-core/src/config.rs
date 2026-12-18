//! Configuration: `[tool.pymapper]` in `pyproject.toml`, or a standalone `[.]pymapper.toml`
//! (design: Checks / CLI).
//!
//! Precedence, lowest to highest: built-in defaults, the discovered (or explicit) config file,
//! `--config KEY=VALUE` TOML fragments, typed CLI flags. Every source is validated strictly:
//! unknown keys, wrong types and out-of-range values are errors (with "did you mean"
//! suggestions), and all errors of a source are reported together with file:line:col.
//!
//! Config is read once per run, so this module optimises for clear errors over speed; the
//! pieces used on hot paths ([`EntrypointMatcher`], [`RuleConfig::is_enabled`]) are
//! allocation-free lookups.
//!
//! Every option is documented, with its default and performance cost, in
//! `pymapper.toml.template` at the repository root ([`TEMPLATE`]).

mod glob;
mod parse;
mod presets;
mod suggest;
pub(crate) use suggest::closest;
mod write;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};

pub use glob::{Glob, GlobError, GlobSet};
pub use parse::TABLES;
pub use presets::Preset;

/// The fully commented configuration template documenting every option.
pub const TEMPLATE: &str = include_str!("../../../pymapper.toml.template");

/// Standalone config file name (top-level keys, no `[tool.pymapper]` prefix).
pub const STANDALONE_FILE: &str = "pymapper.toml";
/// Project file name; options live under `[tool.pymapper]`.
pub const PYPROJECT_FILE: &str = "pyproject.toml";
/// Default cache directory, relative to the project root.
pub const DEFAULT_CACHE_DIR: &str = ".pymapper_cache";
/// Default `exclude` globs (gitignore syntax, relative to the project root).
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".bzr",
    ".direnv",
    ".eggs",
    ".git",
    ".hg",
    ".mypy_cache",
    ".nox",
    ".pants.d",
    ".pymapper_cache",
    ".pytest_cache",
    ".pytype",
    ".ruff_cache",
    ".svn",
    ".tox",
    ".venv",
    "__pycache__",
    "__pypackages__",
    "_build",
    "buck-out",
    "build",
    "dist",
    "node_modules",
    "site-packages",
    "venv",
];
/// Default minimum confidence (0-100) a finding needs to be reported by `check`.
pub const DEFAULT_MIN_CONFIDENCE: u8 = 80;
/// Largest accepted `threads` value.
pub const MAX_THREADS: u32 = 4096;
/// Default cap on the items of `llm` output (0 = no cap).
pub const DEFAULT_LIMIT: u32 = 50;

/// Generates a closed string-valued enum: `ALL`, `as_str`, `Display` and a `FromStr` whose
/// error suggests the closest valid name.
macro_rules! name_enum {
    ($(#[$meta:meta])* $name:ident, $what:literal, { $($(#[$vmeta:meta])* $variant:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
        }

        impl $name {
            /// Every variant, in declaration order.
            pub const ALL: &[$name] = &[$($name::$variant,)+];
            /// Every accepted spelling, in declaration order.
            pub const NAMES: &[&str] = &[$($text,)+];

            /// The config-file spelling of this value.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl ::std::str::FromStr for $name {
            type Err = $crate::config::UnknownName;

            fn from_str(s: &str) -> Result<Self, $crate::config::UnknownName> {
                match s {
                    $($text => Ok($name::$variant),)+
                    _ => Err($crate::config::UnknownName::new($what, s, $name::NAMES)),
                }
            }
        }
    };
}
pub(crate) use name_enum;

name_enum!(
    /// How dead-code analysis treats the public API (design: dead code (e)).
    Mode, "mode", {
        /// Decide per unit from commands, launchers and published package APIs.
        Auto = "auto",
        /// Only code reachable from entry points is live.
        Application = "application",
        /// Public (non-underscore) names of public modules are roots too.
        Library = "library",
    }
);

name_enum!(
    /// Finding output format (design: Output).
    OutputFormat, "output format", {
        /// For people: grouped by category (or file), merged per symbol, coloured on a terminal.
        Human = "human",
        /// For agents: a compact, prioritised, capped report with ids, fix hints and next steps.
        Llm = "llm",
        /// `path:line:col: CODE message`, one finding per line.
        Concise = "concise",
        /// One JSON document.
        Json = "json",
        /// SARIF 2.1.0.
        Sarif = "sarif",
        /// GitHub Actions workflow commands (`::error file=...`).
        Github = "github",
    }
);

name_enum!(
    /// How the human output groups findings.
    GroupBy, "grouping", {
        /// Sections per category (architecture, complexity, ... dead code), files inside.
        Category = "category",
        /// One section per file.
        File = "file",
    }
);

name_enum!(
    /// When human output uses ANSI colour.
    ColorChoice, "color choice", {
        /// Only when stdout is a terminal and `NO_COLOR` is unset.
        Auto = "auto",
        /// Always (even when piped).
        Always = "always",
        /// Never.
        Never = "never",
    }
);

impl ColorChoice {
    /// Whether to colour output, given whether stdout is a terminal. `NO_COLOR` (set and
    /// non-empty) turns `auto` off; `always` wins over it.
    pub fn resolve(self, is_terminal: bool) -> bool {
        match self {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => is_terminal && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        }
    }
}

name_enum!(
    /// Kind of an import contract (design: layering contracts).
    ContractKindName, "contract kind", {
        /// Ordered layers: a layer may import lower layers, never higher ones.
        Layers = "layers",
        /// `source` modules may not import `forbidden` modules.
        Forbidden = "forbidden",
        /// The listed modules may not import each other.
        Independence = "independence",
    }
);

/// Error for an unrecognised enum spelling; carries a suggestion when one is close.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("unknown {what} `{value}` (expected one of: {})", .expected.join(", "))]
pub struct UnknownName {
    /// What was being parsed, e.g. "output format".
    pub what: &'static str,
    /// The rejected input.
    pub value: String,
    /// Every valid spelling.
    pub expected: &'static [&'static str],
    /// The closest valid spelling, if any is close enough.
    pub suggestion: Option<&'static str>,
}

impl UnknownName {
    fn new(what: &'static str, value: &str, expected: &'static [&'static str]) -> UnknownName {
        let suggestion = suggest::closest(value, expected.iter().copied());
        UnknownName { what, value: value.to_owned(), expected, suggestion }
    }
}

/// A Python `major.minor` version. Only Python 3 is supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PythonVersion {
    /// Always 3.
    pub major: u8,
    /// Minor version, e.g. 13.
    pub minor: u8,
}

impl fmt::Display for PythonVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Error for a malformed `python-version`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PythonVersionError {
    /// Not of the form `3.N`.
    #[error("invalid Python version `{0}` (expected `3.N`, e.g. `3.13`)")]
    Syntax(String),
    /// Python 2 (or any non-3 major) is unsupported.
    #[error("unsupported Python version `{0}`: only Python 3 is supported")]
    Unsupported(String),
}

impl FromStr for PythonVersion {
    type Err = PythonVersionError;

    fn from_str(s: &str) -> Result<Self, PythonVersionError> {
        let syntax = || PythonVersionError::Syntax(s.to_owned());
        let (major, minor) = s.split_once('.').ok_or_else(syntax)?;
        let all_digits = |t: &str| !t.is_empty() && t.len() <= 3 && t.bytes().all(|b| b.is_ascii_digit());
        if !all_digits(major) || !all_digits(minor) {
            return Err(syntax());
        }
        let major: u8 = major.parse().map_err(|_| syntax())?;
        let minor: u8 = minor.parse().map_err(|_| syntax())?;
        if major != 3 {
            return Err(PythonVersionError::Unsupported(s.to_owned()));
        }
        Ok(PythonVersion { major, minor })
    }
}

name_enum!(
    /// User-facing selectors split PM3xx and PM4xx into distinct checks.
    RuleGroup, "rule group", {
        Complexity = "complexity",
        Coupling = "coupling",
        Cycles = "cycles",
        Contracts = "contracts",
        DeadCode = "deadcode",
        Imports = "imports",
        Duplicates = "duplicates",
        Dependencies = "dependencies",
    }
);

impl RuleGroup {
    pub(crate) const fn of(code: u16) -> Option<Self> {
        match code {
            101..=199 => Some(Self::Complexity),
            201..=299 => Some(Self::Coupling),
            301 => Some(Self::Cycles),
            302..=304 => Some(Self::Contracts),
            401..=404 | 406 => Some(Self::DeadCode),
            405 => Some(Self::Imports),
            501..=599 => Some(Self::Duplicates),
            601..=699 => Some(Self::Dependencies),
            _ => None,
        }
    }
}

/// Selects rules by group, rule name or code prefix.
///
/// Rule codes are `PM` followed by exactly three digits; the numeric part is passed to
/// [`RuleSelector::matches`] as a `u16` in `0..1000`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RuleSelector {
    /// Every rule.
    All,
    /// All the rules in a named group.
    Group(RuleGroup),
    /// Codes whose first `digits` digits equal `value` (`digits == 0` selects every `PM` rule).
    Prefix {
        /// The prefix digits as a number (`PM01` -> 1).
        value: u16,
        /// Number of digits given (0..=3).
        digits: u8,
    },
}

const POW10: [u16; 4] = [1, 10, 100, 1000];

impl RuleSelector {
    /// A specific category, named rule or numeric prefix opts into preview rules.
    pub fn is_explicit(self) -> bool {
        !matches!(self, Self::All | Self::Prefix { digits: 0, .. })
    }

    /// Whether this selector selects rule `PM{code:03}`. `code` must be `< 1000`.
    #[inline]
    pub fn matches(self, code: u16) -> bool {
        debug_assert!(code < 1000, "rule code out of range: {code}");
        match self {
            RuleSelector::All => true,
            RuleSelector::Group(group) => RuleGroup::of(code) == Some(group),
            RuleSelector::Prefix { value, digits } => code / POW10[3 - digits as usize] == value,
        }
    }

    /// How specific the selector is: `ALL` 0, `PM` 1, `PM1` 2, ..., `PM101` 4. When a rule is
    /// matched by both a select and an ignore selector, the more specific one wins.
    #[inline]
    pub fn specificity(self) -> u8 {
        match self {
            RuleSelector::All => 0,
            RuleSelector::Group(_) => 2,
            RuleSelector::Prefix { digits, .. } => digits + 1,
        }
    }
}

impl fmt::Display for RuleSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            RuleSelector::All => f.write_str("ALL"),
            RuleSelector::Group(group) => group.fmt(f),
            RuleSelector::Prefix { digits: 0, .. } => f.write_str("PM"),
            RuleSelector::Prefix { value, digits } => write!(f, "PM{value:0width$}", width = digits as usize),
        }
    }
}

/// Error for a malformed rule selector.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid rule selector `{value}` (expected `ALL`, a category such as `cycles`, a rule name or a code such as `PM1` or `PM101`)")]
pub struct RuleSelectorError {
    /// The rejected input.
    pub value: String,
    /// A corrected spelling (e.g. upper-cased), if one is valid.
    pub suggestion: Option<String>,
}

impl FromStr for RuleSelector {
    type Err = RuleSelectorError;

    fn from_str(s: &str) -> Result<Self, RuleSelectorError> {
        if let Some(sel) = parse_selector_exact(s) {
            return Ok(sel);
        }
        let upper = s.trim().to_ascii_uppercase();
        let suggestion = parse_selector_exact(&upper).map(|_| upper).or_else(|| {
            closest(s, RuleGroup::NAMES.iter().copied().chain(crate::rules::all().map(|d| d.name))).map(str::to_owned)
        });
        Err(RuleSelectorError { value: s.to_owned(), suggestion })
    }
}

pub(crate) fn parse_selector_exact(s: &str) -> Option<RuleSelector> {
    if s == "ALL" {
        return Some(RuleSelector::All);
    }
    let Some(digits) = s.strip_prefix("PM") else {
        if let Some(&group) = RuleGroup::ALL.iter().find(|g| g.as_str() == s) {
            return Some(RuleSelector::Group(group));
        }
        return crate::rules::lookup_name(s).map(|d| RuleSelector::Prefix { value: d.code, digits: 3 });
    };
    if digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value = 0u16;
    for b in digits.bytes() {
        value = value * 10 + u16::from(b - b'0');
    }
    Some(RuleSelector::Prefix { value, digits: digits.len() as u8 })
}

/// Rule selection (design: Rules).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuleConfig {
    /// Replaces the registry's default rule set when set.
    pub select: Option<Vec<RuleSelector>>,
    /// Added on top of `select` (or of the default set).
    pub extend_select: Vec<RuleSelector>,
    /// Rules to disable.
    pub ignore: Vec<RuleSelector>,
    /// Per-path ignores, sorted by pattern.
    pub per_file_ignores: Vec<PerFileIgnore>,
}

/// `per-file-ignores` entry: rules ignored in files matching a gitignore-style glob.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PerFileIgnore {
    /// Glob (gitignore syntax) relative to the project root.
    pub pattern: String,
    /// Rules ignored in matching files.
    pub rules: Vec<RuleSelector>,
}

impl PerFileIgnore {
    /// Whether this entry ignores rule `PM{code:03}`.
    pub fn ignores(&self, code: u16) -> bool {
        self.rules.iter().any(|s| s.matches(code))
    }
}

/// Most specific selector in `list` matching `code`, as `specificity + 1` (0 = no match).
#[inline]
fn best_match(list: &[RuleSelector], code: u16) -> u8 {
    let mut best = 0;
    for sel in list {
        if sel.matches(code) {
            best = best.max(sel.specificity() + 1);
        }
    }
    best
}

impl RuleConfig {
    /// Whether rule `PM{code:03}` runs. `default_enabled` is the registry's default for rules
    /// not mentioned by `select`.
    ///
    /// Ruff semantics: the most specific matching selector wins; on a tie, `ignore` wins.
    /// Without `select`, default-enabled rules count as selected at the lowest specificity.
    pub fn is_enabled(&self, code: u16, default_enabled: bool) -> bool {
        let selected = match &self.select {
            Some(select) => best_match(select, code),
            None => u8::from(default_enabled),
        }
        .max(best_match(&self.extend_select, code));
        selected != 0 && selected > best_match(&self.ignore, code)
    }
}

/// Per-rule numeric thresholds, named after the metric (design: Metric definitions). Each rule
/// documents which threshold it reads; a finding is raised when a value is strictly beyond it.
///
/// Decision (for the rules steps): thresholds are keyed by metric name with a fixed key set, not
/// by rule code (ruff-like, and stable when rule codes are renumbered). Adding a threshold means
/// updating this struct, `parse::THRESHOLD_KEYS` / `apply_thresholds`, `write.rs`, the template
/// and the template tests together; the template tests fail if one is missed.
#[derive(Clone, Debug, PartialEq)]
pub struct Thresholds {
    /// McCabe cyclomatic complexity per function (ruff C901 semantics).
    pub max_mccabe: u32,
    /// Cognitive complexity per function (SonarSource).
    pub max_cognitive: u32,
    /// Block nesting depth per function.
    pub max_nesting: u32,
    /// Lines per function (inclusive span).
    pub max_function_loc: u32,
    /// Parameters per function (excluding `self` / `cls`).
    pub max_params: u32,
    /// Minimum maintainability index (0-100) per function.
    pub min_maintainability: f64,
    /// Lines per module.
    pub max_module_loc: u32,
    /// Distinct first-party modules imported by one module (efferent coupling).
    pub max_fan_out: u32,
    /// Distance from the main sequence `|A + I - 1|` (0-1) per module.
    pub max_distance: f64,
    /// Smallest total coupling `Ca + Ce` of a module judged by the main-sequence distance.
    pub distance_min_coupling: u32,
    /// Classes and functions per module (god module, with `max_module_coupling`).
    pub max_module_symbols: u32,
    /// Total coupling `Ca + Ce` per module (god module, with `max_module_symbols`).
    pub max_module_coupling: u32,
    /// Weighted methods per class: summed McCabe complexity (god class, with
    /// `max_class_fan_out`).
    pub max_class_wmc: u32,
    /// Distinct other classes a class's methods call (god class, with `max_class_wmc`).
    pub max_class_fan_out: u32,
    /// Minimum token run reported as a duplicate (needs `analysis.dupes`).
    pub dupes_min_tokens: u32,
    /// Minimum line count of a reported duplicate (needs `analysis.dupes`).
    pub dupes_min_lines: u32,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            max_mccabe: 10,
            max_cognitive: 15,
            max_nesting: 4,
            max_function_loc: 100,
            max_params: 7,
            min_maintainability: 10.0,
            max_module_loc: 1000,
            max_fan_out: 30,
            max_distance: 0.7,
            distance_min_coupling: 10,
            max_module_symbols: 80,
            max_module_coupling: 25,
            max_class_wmc: 47,
            max_class_fan_out: 5,
            dupes_min_tokens: 50,
            dupes_min_lines: 6,
        }
    }
}

/// User-declared entrypoint rules (design: dead code (d)). Presets add to these; use
/// [`Config::entrypoint_matcher`] for the merged, compiled form.
///
/// Patterns are stored as [`Glob`]s, which can only be built from valid patterns, so code that
/// builds or edits a `Config` directly cannot make [`Config::entrypoint_matcher`] fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntrypointConfig {
    /// Globs over a decorator's dotted name as written, without call arguments
    /// (`@app.route("/")` -> `app.route`).
    pub decorators: Vec<Glob>,
    /// Globs over fully qualified base classes (`django.db.models.Model`); subclasses (and their
    /// methods) are roots.
    pub bases: Vec<Glob>,
    /// Globs over symbol names: patterns without `.`/`:` match the simple name, others match the
    /// qualified id (`pkg.mod:Class.method`).
    pub names: Vec<Glob>,
    /// Globs over a method's decorators (dotted name as written) or its name: matching methods
    /// are live with their class, without being roots themselves (pydantic validators).
    pub members: Vec<Glob>,
    /// Treat `[project.scripts]`, `[project.gui-scripts]`, `[project.entry-points]` and
    /// `entry_points.txt` targets as roots.
    pub project_scripts: bool,
    /// Directories whose modules are loaded by a plugin manager at runtime.
    pub plugin_dirs: Vec<PathBuf>,
}

impl Default for EntrypointConfig {
    fn default() -> Self {
        EntrypointConfig { decorators: Vec::new(), bases: Vec::new(), names: Vec::new(), members: Vec::new(), project_scripts: true, plugin_dirs: Vec::new() }
    }
}

/// Default `analysis.config-evidence-globs`.
pub const DEFAULT_CONFIG_EVIDENCE_GLOBS: &[&str] = &["*.yaml", "*.yml", "*.toml", "*.json", "*.cfg", "*.ini"];

/// Analysis toggles; the expensive ones are off by default (design: Performance rules).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnalysisConfig {
    /// Duplicate-code detection (expensive).
    pub dupes: bool,
    /// Exact transitive reachability sets instead of HyperLogLog estimates (expensive).
    pub exact_reachability: bool,
    /// Dead code: treat a name referenced anywhere (attribute names, identifier-like string
    /// literals) as possibly live, lowering confidence instead of reporting it (O(n)).
    pub name_fallback: bool,
    /// Dead code: identifiers and dotted / `module:attr` paths in non-Python config files
    /// (YAML, TOML, JSON, ...) of the first-party walk are evidence (O(config bytes), cached).
    pub config_evidence: bool,
    /// File-name globs of the config files read for `config_evidence`.
    pub config_evidence_globs: Vec<String>,
    /// PM602: explicitly used command-line tools, plugins and runtime-only distributions.
    pub runtime_dependencies: Vec<String>,
    /// Optional native/Cython files with evidence of callbacks into Python.
    pub native_files: Vec<PathBuf>,
    /// Call resolution: link a call on an unknown receiver to the only method with that name
    /// (confidence `possible`) (O(calls)).
    pub unique_method_fallback: bool,
    /// Count `if TYPE_CHECKING:` imports when finding import cycles.
    pub type_checking_cycles: bool,
    /// Report complexity (PM1xx), coupling (PM2xx) and duplication (PM5xx) findings in test
    /// code too (see [`crate::analysis::testfiles`]); off by default.
    pub include_tests_in_metrics: bool,
    /// PM4xx: exclude test findings, test roots and evidence supplied by tests.
    pub production_only: bool,
    /// coverage.py JSON report used as dead-code evidence (P6).
    pub coverage: Option<PathBuf>,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        AnalysisConfig {
            dupes: false,
            exact_reachability: false,
            name_fallback: true,
            config_evidence: true,
            config_evidence_globs: DEFAULT_CONFIG_EVIDENCE_GLOBS.iter().map(|g| (*g).to_owned()).collect(),
            runtime_dependencies: Vec::new(),
            native_files: Vec::new(),
            unique_method_fallback: true,
            type_checking_cycles: false,
            include_tests_in_metrics: false,
            production_only: false,
            coverage: None,
        }
    }
}

/// An import contract (design: layering contracts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract {
    /// Unique name, used in findings.
    pub name: String,
    /// Kind-specific module lists.
    pub kind: ContractKind,
    /// Exempt `if TYPE_CHECKING:` imports.
    pub allow_type_checking: bool,
    /// Also check indirect (transitive) imports: O(V+E) per contract instead of O(E).
    pub transitive: bool,
    /// Import edges exempt from this contract.
    pub ignore_imports: Vec<ImportPattern>,
}

/// Kind-specific part of a [`Contract`]. Module names are dotted (`pkg.sub`) and cover their
/// submodules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContractKind {
    /// Highest layer first; a layer may import any lower layer, never a higher one.
    Layers {
        /// Each layer is one or more sibling modules.
        layers: Vec<Vec<String>>,
        /// When non-empty, `layers` are relative to each container (`container.layer`).
        containers: Vec<String>,
        /// Siblings within one layer may not import each other.
        independent_siblings: bool,
    },
    /// `source` modules may not import `forbidden` modules.
    Forbidden {
        /// Importing modules.
        source: Vec<String>,
        /// Modules they may not import.
        forbidden: Vec<String>,
    },
    /// None of `modules` may import another.
    Independence {
        /// Mutually independent modules.
        modules: Vec<String>,
    },
}

impl ContractKind {
    /// The `kind = "..."` spelling.
    pub fn name(&self) -> ContractKindName {
        match self {
            ContractKind::Layers { .. } => ContractKindName::Layers,
            ContractKind::Forbidden { .. } => ContractKindName::Forbidden,
            ContractKind::Independence { .. } => ContractKindName::Independence,
        }
    }
}

/// `importer -> imported` edge pattern; `*` matches one dotted segment, `**` any number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportPattern {
    /// Importing module pattern.
    pub importer: String,
    /// Imported module pattern.
    pub imported: String,
}

/// All options. Paths are absolute (resolved against the directory of the file that set them,
/// or the working directory for CLI flags) and lexically normalised; globs stay relative to the
/// project root.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Files and directories to analyse.
    pub paths: Vec<PathBuf>,
    /// Extra first-party import roots; empty = auto-detect (project root, `src/` layout).
    pub src: Vec<PathBuf>,
    /// Gitignore-style globs to skip; replaces [`DEFAULT_EXCLUDES`]. Only checked to be
    /// non-empty here: the walker's gitignore matcher owns the syntax and must report invalid
    /// patterns (as must the rules step for `per-file-ignores`).
    pub exclude: Vec<String>,
    /// Globs added to `exclude`.
    pub extend_exclude: Vec<String>,
    /// Honour `.gitignore` / `.ignore` / `.git/info/exclude`.
    pub respect_gitignore: bool,
    /// Analyse third-party packages from the virtualenv.
    pub include_deps: bool,
    /// Analyse the standard library.
    pub include_stdlib: bool,
    /// Virtualenv to use; `None` = `$VIRTUAL_ENV`, then `.venv` / `venv` under the root.
    pub venv: Option<PathBuf>,
    /// Target Python version; `None` = from the venv's `pyvenv.cfg`, else `requires-python`.
    pub python_version: Option<PythonVersion>,
    /// Use the on-disk cache.
    pub cache: bool,
    /// Cache directory.
    pub cache_dir: PathBuf,
    /// Worker threads; 0 = one per logical CPU.
    pub threads: u32,
    /// Library vs application dead-code mode.
    pub mode: Mode,
    /// Exact project-relative unit directories and their mode under `auto`.
    pub unit_modes: Vec<(PathBuf, Mode)>,
    /// Finding output format.
    pub output_format: OutputFormat,
    /// Grouping of the human output.
    pub group_by: GroupBy,
    /// When to colour the human output.
    pub color: ColorChoice,
    /// Cap on the items of `llm` output (0 = no cap).
    pub limit: u32,
    /// Minimum confidence (0-100) for `check` to report a finding.
    pub min_confidence: u8,
    /// Include preview rules in default and broad selections.
    pub preview: bool,
    /// Baseline file: findings recorded in it are not reported.
    pub baseline: Option<PathBuf>,
    /// Framework presets, deduplicated, in the order given.
    pub presets: Vec<Preset>,
    /// Infer framework conventions from each unit's declared dependencies.
    pub auto_presets: bool,
    /// Rule selection.
    pub rules: RuleConfig,
    /// Per-rule thresholds.
    pub thresholds: Thresholds,
    /// Entrypoint rules.
    pub entrypoints: EntrypointConfig,
    /// Analysis toggles.
    pub analysis: AnalysisConfig,
    /// Import contracts.
    pub contracts: Vec<Contract>,
}

impl Config {
    /// Defaults for a project rooted at `root` (absolute).
    pub fn new(root: &Path) -> Config {
        Config {
            paths: vec![root.to_path_buf()],
            src: Vec::new(),
            exclude: DEFAULT_EXCLUDES.iter().map(|s| (*s).to_owned()).collect(),
            extend_exclude: Vec::new(),
            respect_gitignore: true,
            include_deps: false,
            include_stdlib: false,
            venv: None,
            python_version: None,
            cache: true,
            cache_dir: root.join(DEFAULT_CACHE_DIR),
            threads: 0,
            mode: Mode::Auto,
            unit_modes: Vec::new(),
            output_format: OutputFormat::Human,
            group_by: GroupBy::Category,
            color: ColorChoice::Auto,
            limit: DEFAULT_LIMIT,
            min_confidence: DEFAULT_MIN_CONFIDENCE,
            preview: false,
            baseline: None,
            presets: Vec::new(),
            auto_presets: true,
            rules: RuleConfig::default(),
            thresholds: Thresholds::default(),
            entrypoints: EntrypointConfig::default(),
            analysis: AnalysisConfig::default(),
            contracts: Vec::new(),
        }
    }

    /// Every exclude glob: `exclude` followed by `extend-exclude`.
    pub fn all_excludes(&self) -> impl Iterator<Item = &str> {
        self.exclude.iter().chain(&self.extend_exclude).map(String::as_str)
    }

    /// User entrypoint rules merged with the enabled presets, compiled for matching. Infallible:
    /// user patterns are [`Glob`]s and preset patterns are static and tested.
    ///
    /// A user `names` pattern with a `.` but no `:` names a module (`pkg.cli`, `*.views`): it
    /// matches the module and every symbol in it, as if `pkg.cli:*` were also given.
    pub fn entrypoint_matcher(&self) -> EntrypointMatcher {
        let ep = &self.entrypoints;
        let mut decorators: Vec<Glob> = Vec::new();
        let mut bases: Vec<Glob> = Vec::new();
        let mut names: Vec<Glob> = Vec::new();
        let mut members: Vec<Glob> = Vec::new();
        for preset in &self.presets {
            let rules = preset.rules();
            decorators.extend(rules.decorators.iter().map(|p| presets::glob(p)));
            bases.extend(rules.bases.iter().map(|p| presets::glob(p)));
            names.extend(rules.names.iter().map(|p| presets::glob(p)));
            members.extend(rules.members.iter().map(|p| presets::glob(p)));
        }
        let mut user: Vec<UserPattern> = Vec::new();
        for g in &ep.decorators {
            user.push(UserPattern { key: "decorators", kind: PatternKind::Decorator, text: g.clone(), globs: vec![g.clone()] });
        }
        for g in &ep.bases {
            user.push(UserPattern { key: "bases", kind: PatternKind::Base, text: g.clone(), globs: vec![g.clone()] });
        }
        for g in &ep.members {
            user.push(UserPattern { key: "members", kind: PatternKind::Member, text: g.clone(), globs: vec![g.clone()] });
        }
        let mut user_names: Vec<Glob> = Vec::new();
        for g in &ep.names {
            let mut globs = vec![g.clone()];
            if is_module_pattern(g)
                && let Ok(all) = Glob::new(&format!("{g}:*"))
            {
                globs.push(all);
            }
            user_names.extend(globs.iter().cloned());
            let kind = if is_qualified_pattern(g) { PatternKind::Qualified } else { PatternKind::Simple };
            user.push(UserPattern { key: "names", kind, text: g.clone(), globs });
        }
        let mut simple: Vec<&Glob> = Vec::new();
        let mut qualified: Vec<&Glob> = Vec::new();
        for g in names.iter().chain(&user_names) {
            if is_qualified_pattern(g) {
                qualified.push(g);
            } else {
                simple.push(g);
            }
        }
        let used = user.iter().map(|_| AtomicBool::new(false)).collect();
        EntrypointMatcher {
            decorators: GlobSet::from_globs(decorators.iter().chain(&ep.decorators)),
            bases: GlobSet::from_globs(bases.iter().chain(&ep.bases)),
            names: GlobSet::from_globs(simple),
            qualnames: GlobSet::from_globs(qualified),
            members: GlobSet::from_globs(members.iter().chain(&ep.members)),
            unused: AtomicUsize::new(user.len()),
            user,
            used,
        }
    }

    /// Serialises to `pymapper.toml` syntax; parsing the output yields an equal `Config`.
    pub fn to_toml(&self) -> String {
        write::to_toml(self)
    }
}

/// Name patterns containing `.` or `:` match the qualified id, others the bare name.
fn is_qualified_pattern(g: &Glob) -> bool {
    g.as_str().contains(['.', ':'])
}

/// A dotted name pattern without `:` names a module (see [`Config::entrypoint_matcher`]).
fn is_module_pattern(g: &Glob) -> bool {
    g.as_str().contains('.') && !g.as_str().contains(':')
}

/// What an entrypoint pattern is matched against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatternKind {
    Decorator,
    Base,
    Simple,
    Qualified,
    Member,
}

/// A user entrypoint pattern (presets excluded), tracked for "matches nothing" warnings.
#[derive(Clone, Debug)]
struct UserPattern {
    /// `[entrypoints]` key: `decorators`, `bases`, `members` or `names`.
    key: &'static str,
    kind: PatternKind,
    /// As written.
    text: Glob,
    /// What it matches: the pattern, plus `pattern:*` for a module name.
    globs: Vec<Glob>,
}

/// Compiled entrypoint rules: user rules plus presets. All lookups are allocation-free. The
/// matcher also records which user patterns matched something
/// ([`unmatched`](Self::unmatched)); that costs nothing on misses and stops entirely once every
/// user pattern has matched. Safe to share across threads.
#[derive(Debug)]
pub struct EntrypointMatcher {
    decorators: GlobSet,
    bases: GlobSet,
    names: GlobSet,
    qualnames: GlobSet,
    members: GlobSet,
    user: Vec<UserPattern>,
    /// Parallel to `user`: matched at least once.
    used: Box<[AtomicBool]>,
    /// Number of `used` flags still false.
    unused: AtomicUsize,
}

impl Clone for EntrypointMatcher {
    fn clone(&self) -> Self {
        EntrypointMatcher {
            decorators: self.decorators.clone(),
            bases: self.bases.clone(),
            names: self.names.clone(),
            qualnames: self.qualnames.clone(),
            members: self.members.clone(),
            user: self.user.clone(),
            used: self.used.iter().map(|u| AtomicBool::new(u.load(AtomicOrdering::Relaxed))).collect(),
            unused: AtomicUsize::new(self.unused.load(AtomicOrdering::Relaxed)),
        }
    }
}

impl EntrypointMatcher {
    /// Records that `text` matched a set of `kind` (called on hits only).
    #[inline]
    fn hit(&self, kind: PatternKind, text: &[u8]) -> bool {
        if self.unused.load(AtomicOrdering::Relaxed) != 0 {
            self.mark(kind, text);
        }
        true
    }

    #[cold]
    fn mark(&self, kind: PatternKind, text: &[u8]) {
        for (p, used) in self.user.iter().zip(&self.used) {
            if p.kind == kind
                && !used.load(AtomicOrdering::Relaxed)
                && p.globs.iter().any(|g| g.is_match(text))
                && !used.swap(true, AtomicOrdering::Relaxed)
            {
                self.unused.fetch_sub(1, AtomicOrdering::Relaxed);
            }
        }
    }

    /// User patterns (presets excluded) that have not matched anything so far, as
    /// `(entrypoints key, pattern)`, in config order. Ask after the analysis that used the
    /// matcher.
    pub fn unmatched(&self) -> impl Iterator<Item = (&'static str, &Glob)> + '_ {
        let all_used = self.unused.load(AtomicOrdering::Relaxed) == 0;
        self.user
            .iter()
            .zip(&self.used)
            .filter(move |(_, u)| !all_used && !u.load(AtomicOrdering::Relaxed))
            .map(|(p, _)| (p.key, &p.text))
    }

    /// Whether a decorator (dotted name as written, no call arguments) marks a root.
    #[inline]
    pub fn decorator(&self, dotted: &[u8]) -> bool {
        self.decorators.is_match(dotted) && self.hit(PatternKind::Decorator, dotted)
    }

    /// Whether subclasses of this fully qualified base class are roots.
    #[inline]
    pub fn base(&self, qualified: &[u8]) -> bool {
        self.bases.is_match(qualified) && self.hit(PatternKind::Base, qualified)
    }

    /// Whether a symbol is a root by name: `simple` is its bare name, `qualified` its stable id
    /// (`pkg.mod:Class.method`). When [`has_qualified_names`](Self::has_qualified_names) is
    /// false, prefer [`simple_name`](Self::simple_name) and skip building the qualified id.
    #[inline]
    pub fn name(&self, simple: &[u8], qualified: &[u8]) -> bool {
        // Both sides run, so every matching pattern is recorded as used.
        self.simple_name(simple) | self.qualified_name(qualified)
    }

    /// Whether a bare symbol name matches a name pattern without `.`/`:`.
    #[inline]
    pub fn simple_name(&self, simple: &[u8]) -> bool {
        self.names.is_match(simple) && self.hit(PatternKind::Simple, simple)
    }

    /// Whether a qualified id (`pkg.mod:Class.method`) matches a name pattern with `.`/`:`.
    #[inline]
    pub fn qualified_name(&self, qualified: &[u8]) -> bool {
        self.qualnames.is_match(qualified) && self.hit(PatternKind::Qualified, qualified)
    }

    /// Whether any name pattern matches qualified ids. When false, callers need not build
    /// per-symbol qualified ids for name matching.
    #[inline]
    pub fn has_qualified_names(&self) -> bool {
        !self.qualnames.is_empty()
    }

    /// Whether any base-class pattern is configured (callers can skip class hierarchy work).
    #[inline]
    pub fn has_bases(&self) -> bool {
        !self.bases.is_empty()
    }

    /// Whether a method's decorator (dotted name) or name matches a member pattern: live with
    /// its class.
    #[inline]
    pub fn member(&self, text: &[u8]) -> bool {
        self.members.is_match(text) && self.hit(PatternKind::Member, text)
    }

    /// Whether any member pattern is configured.
    #[inline]
    pub fn has_members(&self) -> bool {
        !self.members.is_empty()
    }

    /// Whether no rule is configured at all (callers can skip matching).
    pub fn is_empty(&self) -> bool {
        self.decorators.is_empty() && self.bases.is_empty() && self.names.is_empty() && self.qualnames.is_empty()
    }
}

/// Which kind of file a config came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigFileKind {
    /// `pymapper.toml` (or any explicit non-pyproject file): top-level keys.
    Standalone,
    /// `pyproject.toml`: the `[tool.pymapper]` table.
    Pyproject,
}

/// Where the project is and which files configured it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    /// Project root: the config file's directory, else
    /// [`find_project_root`](crate::roots::find_project_root) from the start directory (uv
    /// workspace root, else top of the git repository, else the outermost directory with a
    /// `pyproject.toml` / `pymapper.toml`, else the start directory). Globs are relative to it.
    pub root: PathBuf,
    /// The config file applied, if any.
    pub config_file: Option<(PathBuf, ConfigFileKind)>,
    /// `pyproject.toml` at the project root, if present (`[project]` metadata for entry points
    /// and dependency hygiene).
    pub pyproject: Option<PathBuf>,
}

/// Result of [`load`].
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    /// Project location and config provenance.
    pub project: Project,
    /// Effective options.
    pub config: Config,
    /// Non-fatal notes (e.g. a shadowed `[tool.pymapper]`), for the CLI to print.
    pub warnings: Vec<String>,
    /// The positional paths ([`Overrides::paths`]), absolute and normalised: the files and
    /// directories whose findings are reported. Empty = report everything. The whole project
    /// is analysed either way; a positional path inside the project root that the configured
    /// `paths` do not cover is appended to [`Config::paths`] so that it is loaded. Paths outside
    /// the project root are not loaded (their files would have no module names).
    pub scope: Vec<PathBuf>,
}

/// Command-line overrides, applied on top of the config file. Relative paths are resolved
/// against the working directory passed to [`load`].
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// Use this config file instead of discovering one.
    pub config_file: Option<PathBuf>,
    /// Ignore all config files (defaults + overrides only).
    pub isolated: bool,
    /// Paths to report on (see [`Loaded::scope`]); the first one is where config and project
    /// root discovery start (else the working directory). They never change the project root
    /// or module names: the whole project is analysed and findings are filtered to them.
    pub paths: Vec<PathBuf>,
    /// TOML fragments in `pymapper.toml` syntax, e.g. `thresholds.max-mccabe = 12`; applied in
    /// order, before the typed flags below.
    pub set: Vec<String>,
    /// Replaces `preview`.
    pub preview: Option<bool>,
    /// Replaces `rules.select`.
    pub select: Option<Vec<RuleSelector>>,
    /// Appended to `rules.extend-select`.
    pub extend_select: Vec<RuleSelector>,
    /// Appended to `rules.ignore`.
    pub ignore: Vec<RuleSelector>,
    /// Replaces `exclude`, including built-in defaults.
    pub exclude: Option<Vec<String>>,
    /// Appended to `extend-exclude`.
    pub extend_exclude: Vec<String>,
    /// Replaces `respect-gitignore`.
    pub respect_gitignore: Option<bool>,
    /// Appended to `presets`.
    pub presets: Vec<Preset>,
    /// Replaces `output-format`.
    pub output_format: Option<OutputFormat>,
    /// Replaces `group-by`.
    pub group_by: Option<GroupBy>,
    /// Replaces `color`.
    pub color: Option<ColorChoice>,
    /// Replaces `limit`.
    pub limit: Option<u32>,
    /// Replaces `min-confidence` (0-100; larger values are rejected by [`load`]).
    pub min_confidence: Option<u8>,
    /// Replaces `cache-dir`.
    pub cache_dir: Option<PathBuf>,
    /// `Some(false)` disables the cache.
    pub cache: Option<bool>,
    /// Replaces `include-deps`.
    pub include_deps: Option<bool>,
    /// Replaces `include-stdlib`.
    pub include_stdlib: Option<bool>,
    /// Replaces `venv`.
    pub venv: Option<PathBuf>,
    /// Replaces `mode`.
    pub mode: Option<Mode>,
    /// Enable analysis.production-only for this run.
    pub production_only: bool,
    /// Replaces `threads` (0-4096; larger values are rejected by [`load`]).
    pub threads: Option<u32>,
    /// Additional native evidence files.
    pub native_files: Vec<PathBuf>,
    /// Replaces `analysis.coverage`.
    pub coverage: Option<PathBuf>,
    /// Clears `analysis.coverage` (after `coverage`: wins over it).
    pub no_coverage: bool,
}

/// One validation problem, located in its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// File path, or a description of a command-line source.
    pub origin: String,
    /// 1-based line.
    pub line: u32,
    /// 1-based column (characters).
    pub col: u32,
    /// What is wrong.
    pub message: String,
    /// How to fix it (e.g. "did you mean `select`?").
    pub help: Option<String>,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}:{}: {}", self.origin, self.line, self.col, self.message)?;
        if let Some(help) = &self.help {
            write!(f, "\n  help: {help}")?;
        }
        Ok(())
    }
}

/// Configuration error.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A config file could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// File that failed.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// TOML syntax or validation errors, sorted by source position.
    #[error("invalid configuration:\n{}", DiagList(diagnostics))]
    Invalid {
        /// Every problem found.
        diagnostics: Vec<Diagnostic>,
    },
    /// A typed [`Overrides`] field is out of range (the CLI validates its flags itself; this
    /// guards library callers).
    #[error("invalid override `{field}`: {message}")]
    Override {
        /// The [`Overrides`] field.
        field: &'static str,
        /// What is wrong.
        message: String,
    },
}

struct DiagList<'a>(&'a [Diagnostic]);

impl fmt::Display for DiagList<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{d}")?;
        }
        Ok(())
    }
}

/// Discovers the config file, applies it and the overrides, and validates everything.
///
/// `cwd` must be absolute; it anchors relative override paths and is where discovery starts
/// when `overrides.paths` is empty. Discovery walks up from the start directory; in each
/// directory `pymapper.toml` wins over a `pyproject.toml` with a `[tool.pymapper]` table, and a
/// `pyproject.toml` without one is skipped.
pub fn load(cwd: &Path, overrides: &Overrides) -> Result<Loaded, ConfigError> {
    check_overrides(overrides)?;
    let mut warnings = Vec::new();
    let start = match overrides.paths.first() {
        Some(p) => normalize(&cwd.join(p)),
        None => normalize(cwd),
    };
    let start_dir = if start.is_file() { start.parent().map_or_else(|| start.clone(), Path::to_path_buf) } else { start };

    // An explicit settings file changes the options, never the project being checked.
    let mut found = if overrides.isolated { None } else { discover(&start_dir, &mut warnings)? };
    let root = match &found {
        Some((file, _, _)) => file.parent().unwrap_or(&start_dir).to_path_buf(),
        None => {
            let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| normalize(Path::new(&h)));
            crate::roots::find_project_root(&start_dir, home.as_deref())
        }
    };
    if !overrides.isolated && let Some(file) = &overrides.config_file {
        warnings.clear();
        let file = normalize(&cwd.join(file));
        let kind = if file.file_name().is_some_and(|n| n == PYPROJECT_FILE) {
            ConfigFileKind::Pyproject
        } else {
            ConfigFileKind::Standalone
        };
        let text = read(&file)?;
        found = Some((file, kind, text));
    }
    let mut config = Config::new(&root);
    let mut diagnostics = Vec::new();

    if let Some((file, kind, text)) = &found {
        let origin = file.display().to_string();
        let source = parse::Source { origin: &origin, text, base: &root };
        match kind {
            ConfigFileKind::Standalone => parse::apply_document(&source, &mut config, &mut diagnostics),
            ConfigFileKind::Pyproject => {
                if !parse::apply_pyproject(&source, &mut config, &mut diagnostics) {
                    warnings.push(format!("{origin}: no [tool.pymapper] table; using defaults"));
                }
            }
        }
    }

    for (i, fragment) in overrides.set.iter().enumerate() {
        let origin = format!("--config #{} `{fragment}`", i + 1);
        let source = parse::Source { origin: &origin, text: fragment, base: cwd };
        parse::apply_document(&source, &mut config, &mut diagnostics);
    }

    if !diagnostics.is_empty() {
        return Err(ConfigError::Invalid { diagnostics });
    }

    let configured = config.paths.len();
    apply_typed(&mut config, &root, cwd, overrides);
    if let Some(extra) = config.paths.get(configured) {
        warnings.push(format!("{} extends the configured analysis paths and can change whole-project results", extra.display()));
    }
    let pyproject = Some(root.join(PYPROJECT_FILE)).filter(|p| p.is_file());
    let project = Project { root, config_file: found.map(|(file, kind, _)| (file, kind)), pyproject };
    Ok(Loaded { project, config, warnings, scope: scope(cwd, overrides) })
}

/// Parses and validates `text` as a standalone `pymapper.toml` on top of `Config::new(base)`.
/// Relative paths resolve against `base`. Mainly for tests and tooling.
pub fn parse_standalone(text: &str, origin: &str, base: &Path) -> Result<Config, ConfigError> {
    let mut config = Config::new(base);
    let mut diagnostics = Vec::new();
    parse::apply_document(&parse::Source { origin, text, base }, &mut config, &mut diagnostics);
    if diagnostics.is_empty() { Ok(config) } else { Err(ConfigError::Invalid { diagnostics }) }
}

/// Range checks for typed overrides, matching the config-file limits.
fn check_overrides(o: &Overrides) -> Result<(), ConfigError> {
    if let Some(v) = o.min_confidence
        && v > 100
    {
        return Err(ConfigError::Override { field: "min_confidence", message: format!("{v} is out of range (0..=100)") });
    }
    if let Some(v) = o.threads
        && v > MAX_THREADS
    {
        return Err(ConfigError::Override { field: "threads", message: format!("{v} is out of range (0..={MAX_THREADS})") });
    }
    Ok(())
}

fn apply_typed(config: &mut Config, root: &Path, cwd: &Path, o: &Overrides) {
    // Positional paths filter the report; those inside the project are loaded too when the
    // configured `paths` do not cover them (see `Loaded::scope`).
    for p in scope(cwd, o) {
        if p.starts_with(root) && !config.paths.iter().any(|c| p.starts_with(c)) {
            config.paths.push(p);
        }
    }
    if let Some(select) = &o.select {
        config.rules.select = Some(select.clone());
    }
    if let Some(v) = o.preview {
        config.preview = v;
    }
    config.rules.extend_select.extend_from_slice(&o.extend_select);
    config.rules.ignore.extend_from_slice(&o.ignore);
    if let Some(globs) = &o.exclude {
        config.exclude.clone_from(globs);
    }
    config.extend_exclude.extend(o.extend_exclude.iter().cloned());
    if let Some(v) = o.respect_gitignore {
        config.respect_gitignore = v;
    }
    for &p in &o.presets {
        if !config.presets.contains(&p) {
            config.presets.push(p);
        }
    }
    if let Some(v) = o.output_format {
        config.output_format = v;
    }
    if let Some(v) = o.group_by {
        config.group_by = v;
    }
    if let Some(v) = o.color {
        config.color = v;
    }
    if let Some(v) = o.limit {
        config.limit = v;
    }
    if let Some(v) = o.min_confidence {
        config.min_confidence = v;
    }
    if let Some(v) = &o.cache_dir {
        config.cache_dir = normalize(&cwd.join(v));
    }
    if let Some(v) = o.cache {
        config.cache = v;
    }
    if let Some(v) = o.include_deps {
        config.include_deps = v;
    }
    if let Some(v) = o.include_stdlib {
        config.include_stdlib = v;
    }
    if let Some(v) = &o.venv {
        config.venv = Some(normalize(&cwd.join(v)));
    }
    if let Some(v) = o.mode {
        config.mode = v;
    }
    if o.production_only {
        config.analysis.production_only = true;
    }
    if let Some(v) = o.threads {
        config.threads = v;
    }
    config.analysis.native_files.extend(o.native_files.iter().map(|path| normalize(&cwd.join(path))));
    if let Some(v) = &o.coverage {
        config.analysis.coverage = Some(normalize(&cwd.join(v)));
    }
    if o.no_coverage {
        config.analysis.coverage = None;
    }
}

/// The positional paths of `o`, absolute and normalised, deduplicated in order.
fn scope(cwd: &Path, o: &Overrides) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::with_capacity(o.paths.len());
    for p in &o.paths {
        let p = normalize(&cwd.join(p));
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn read(path: &Path) -> Result<String, ConfigError> {
    std::fs::read_to_string(path).map_err(|source| ConfigError::Io { path: path.to_path_buf(), source })
}

type Found = (PathBuf, ConfigFileKind, String);

/// Walks up from `start` looking for a config file.
fn discover(start: &Path, warnings: &mut Vec<String>) -> Result<Option<Found>, ConfigError> {
    for dir in start.ancestors() {
        let pyproject = dir.join(PYPROJECT_FILE);
        let standalone = dir.join(STANDALONE_FILE);
        if standalone.is_file() {
            let text = read(&standalone)?;
            if pyproject.is_file() && pyproject_has_section(&read(&pyproject)?) {
                warnings.push(format!(
                    "{} takes precedence; ignoring [tool.pymapper] in {}",
                    standalone.display(),
                    pyproject.display()
                ));
            }
            return Ok(Some((standalone, ConfigFileKind::Standalone, text)));
        }
        if pyproject.is_file() {
            let text = read(&pyproject)?;
            if pyproject_has_section(&text) {
                return Ok(Some((pyproject, ConfigFileKind::Pyproject, text)));
            }
        }
    }
    Ok(None)
}

/// Whether a `pyproject.toml` has a `[tool.pymapper]` table. Unparsable files that mention
/// "pymapper" count as having one so that the syntax error is reported rather than skipped.
fn pyproject_has_section(text: &str) -> bool {
    // Cheap prefilter: most pyproject files never mention us.
    if !text.contains("pymapper") {
        return false;
    }
    parse::pyproject_has_section(text).unwrap_or(true)
}

/// Lexically normalises a path: drops `.` components and folds `..` into the preceding normal
/// component (no filesystem access, symlinks are not resolved).
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
                // `/..` is `/`.
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}
