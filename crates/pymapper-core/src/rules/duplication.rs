//! PM5xx: duplicated code (owned by the dupes analysis). Expensive, opt in by selecting PM501.

use super::{ArgKind, ConfidenceModel, CostClass, Gate, Pass, Rule, RuleDef, Severity, ThresholdKey};

/// Rule handles.
pub mod codes {
    use super::Rule;

    /// PM501 `duplicate-code`.
    pub const DUPLICATE_CODE: Rule = Rule(501);
}

pub(super) const RULES: &[RuleDef] = &[RuleDef {
    code: codes::DUPLICATE_CODE.0,
    name: "duplicate-code",
    summary: "Block of code with a similar token sequence elsewhere",
    message: "{0} code lines similar to {1}:{2}",
    args: &[ArgKind::U32, ArgKind::File, ArgKind::U32],
    explanation: "A match requires at least `dupes-min-tokens` normalised tokens and \
`dupes-min-lines` code lines in each copy. Count a line if a retained token starts on it. \
Blank lines, comments, import statements, standalone strings such as docstrings and overload \
signatures do not count. Stub files are skipped. Source ranges still include intervening lines.\n\n\
Each copy gets one finding pointing to its best match. A pair groups the visible findings \
for two matching ranges, regardless of direction. Three copies can give three findings and \
two pairs. Filtering, suppressions and baselines apply to individual findings. JSON preserves \
both ranges and their `code_lines` counts. The PM501 summary gives `count` for findings and \
`pairs` for the distinct reported pairs.\n\n\
Fix: compare both blocks before extracting shared logic into a function or base class.\n\n\
Use `pymapper check --select duplicates` to enable token-window hashing across first-party files.",
    fix: "compare both blocks before extracting shared logic",
    severity: Severity::Info,
    default_enabled: true,
    cost: CostClass::Expensive,
    gate: Gate::Dupes,
    pass: Pass::Dupes,
    thresholds: &[ThresholdKey::DupesMinTokens, ThresholdKey::DupesMinLines],
    confidence: ConfidenceModel::Scored(
        "Estimated token similarity. Names and literals are normalised for matching. The score \
compares short token hashes, so even 100 cannot establish equal source or behaviour.",
    ),
}];
